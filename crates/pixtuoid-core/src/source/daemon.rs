//! The shared, daemon-AGNOSTIC presence layer. A "daemon" source (the OpenClaw
//! gateway is instance #1) produces NO agent activity — it has no desk, no
//! `AgentSlot`. Instead each running daemon INSTANCE earns one presence-gated
//! wandering mascot whose motion encodes that instance's liveness. This module
//! owns the state machine + lifecycle identical for EVERY daemon; the per-daemon
//! WIRE decode stays in the daemon's own module, exactly like an agent source
//! owns its own line/hook decoder.
//!
//! Presence rides a SIBLING channel (invariant #2: NOT the one `AgentEvent`
//! channel), carrying `PresenceMsg { key: DaemonInstanceKey, delta }` so N daemons
//! AND N instances of one daemon land in DISTINCT `SceneState::daemons` entries.
//! The reducer task merges them via
//! [`apply_presence`], NEVER through
//! `Reducer::apply` (which is `AgentId`-pure).
//!
//! **The two identity concepts are deliberately separate.** The
//! [`DaemonInstanceId`] is STABLE — a gateway
//! restarting on the same port keeps its mascot — while
//! `DaemonPresence::current_pid` is the PROCESS incarnation, re-adopted by each
//! `GatewayUp`, so a late exit receipt for a replaced process is a no-op instead
//! of a kill of its replacement.

use std::time::SystemTime;

use crate::state::{DaemonInstanceId, DaemonLiveness, DaemonPresence, SceneState, TurnKey};

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use crate::source::cc_probe::pid_alive;
#[cfg(feature = "native")]
pub use native::{PresenceExitWatch, PresenceSender, spawn_presence_exit_watch};

/// One presence delta for a daemon mascot — the SHARED vocabulary every daemon
/// emits, all consumed by [`apply_presence`]. Identity-agnostic ON PURPOSE: a
/// 2nd daemon — or a 2nd instance of one — needs ZERO new variants, because the
/// routing [`DaemonInstanceKey`] rides the channel message, not the enum.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonPresenceUpdate {
    /// `gateway_start` — the daemon is up. UP-winning + idempotent; resets the
    /// session count and adopts its pid as `current_pid`.
    GatewayUp {
        /// The gateway's `process.pid`, armed for the abrupt-down exit watch (`None` if unknown).
        pid: Option<i32>,
    },
    /// `gateway_stop` — clean shutdown.
    GatewayDown,
    /// `session_start` — a multiplexed session began (bumps the bubble count).
    SessionStarted,
    /// `session_end` — a session ended.
    SessionEnded,
    /// A turn entered flight, or renewed its lease on a retry; keyed so its Running
    /// state self-heals.
    TurnStarted {
        /// Correlates this turn with its later `TurnEnded`/`TurnFailed`.
        turn: TurnKey,
    },
    /// A turn ended without a backend failure — completed, or aborted.
    TurnEnded {
        /// The completed turn's correlation key (matches its `TurnStarted`).
        turn: TurnKey,
    },
    /// A turn failed on the daemon's model backend (auth revoked, provider down).
    /// Drives `Degraded`.
    TurnFailed {
        /// The failed turn's correlation key (matches its `TurnStarted`).
        turn: TurnKey,
    },
    /// A live gateway pid OBSERVED on any mapped event carrying `_pid`. The driver arms the
    /// abrupt-down exit watch on it either way; adoption into `current_pid`, which
    /// lets that watch's exit act, happens ONLY when it was `None` on a daemon that
    /// is not Down: a MID-ATTACH or a reconnect-while-alive gets an acting watch
    /// without `gateway_start`, while a stopped gateway's trailing events can't
    /// adopt its dying pid. No `DaemonState` change; `GatewayUp` re-adopts on restart.
    PidSeen {
        /// The live gateway pid observed on the event.
        pid: i32,
    },
    /// An armed gateway pid died (from the `ExitWatch` drain, not a decoder).
    PidExited {
        /// The gateway pid that exited.
        pid: i32,
    },
}

/// WHICH daemon mascot a presence delta belongs to: the registry source name
/// plus the source-owned [`DaemonInstanceId`]. A named struct, not a tuple, so
/// it can't be read positionally at any of the four seams it crosses (hook demux
/// → side channel → state machine → exit watch).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DaemonInstanceKey {
    source: String,
    instance: DaemonInstanceId,
}

impl DaemonInstanceKey {
    /// Bind a source name to one of its instance ids.
    pub fn new(source: impl Into<String>, instance: DaemonInstanceId) -> Self {
        Self {
            source: source.into(),
            instance,
        }
    }

    /// The registry source name (the mascot definition + the connection gate).
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The instance within that source.
    pub fn instance(&self) -> &DaemonInstanceId {
        &self.instance
    }
}

/// A presence delta tagged with the exact mascot it belongs to. A named struct
/// (not a `(Key, Update)` tuple) so the routing key can't be read positionally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresenceMsg {
    /// The exact daemon instance this delta routes to.
    pub key: DaemonInstanceKey,
    /// The presence delta to apply to that instance.
    pub delta: DaemonPresenceUpdate,
}

/// One decoded daemon payload: WHICH instance sent it plus the presence deltas
/// it implies. The return type of every `presence_decoder`; the instance id is
/// mandatory at the wire boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedPresence {
    /// The sending instance, as the source's own decoder resolved it.
    pub instance: DaemonInstanceId,
    /// The presence deltas the payload implies (empty for a benign skip).
    pub updates: Vec<DaemonPresenceUpdate>,
    /// The live gateway pid the payload was stamped with, observed after its
    /// updates as a [`DaemonPresenceUpdate::PidSeen`].
    pub(crate) pid: Option<i32>,
}

#[cfg(any(feature = "native", feature = "harness"))]
impl DecodedPresence {
    /// Its deltas, each tagged with `source`'s instance they route to, then a
    /// `PidSeen` for its pid: after them, so a resurrecting update brings the
    /// daemon up first, since a Down daemon adopts no pid; never alone: an unmapped
    /// event would restamp a Down one's removal clock.
    pub(crate) fn into_msgs(self, source: &str) -> impl Iterator<Item = PresenceMsg> {
        let key = DaemonInstanceKey::new(source, self.instance);
        let seen = self.pid.filter(|_| !self.updates.is_empty());
        let seen = seen.map(|pid| DaemonPresenceUpdate::PidSeen { pid });
        self.updates
            .into_iter()
            .chain(seen)
            .map(move |delta| PresenceMsg {
                key: key.clone(),
                delta,
            })
    }
}

/// Per-daemon decay/stale knobs: how long each state lingers without fresh deltas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PresenceTtl {
    /// How long a turn with no end shows Running. A turn reports only its attempts'
    /// starts until it ends, so a shorter lease cuts off one still working, and a longer
    /// one strands Running after a lost end.
    pub(crate) running_decay_ms: u64,
    /// With no activity for this long the sweep asks after the daemon's process,
    /// and one that is gone, or was never known, is DOWN (covers a killed gateway
    /// where no exit watch stands).
    pub(crate) silence_ms: u64,
    /// How long a `Down` presence stays before it is REMOVED, so the gateway
    /// chip, the Sources panel and the remote snapshot show it Down; the sim
    /// walks the mascot out on its own clock, past the removal too.
    pub(crate) down_remove_ms: u64,
}

impl PresenceTtl {
    /// The default decay profile (OpenClaw's).
    pub(crate) const DEFAULT: PresenceTtl = PresenceTtl {
        running_decay_ms: 10 * 60 * 1_000,
        silence_ms: 5 * 60 * 1_000,
        down_remove_ms: 5_000,
    };
}

impl DaemonPresenceUpdate {
    /// The gateway pid this update arms the abrupt-down `ExitWatch` on, if any.
    /// `apply_presence` adopts a `PidSeen` pid only onto a live daemon with no `current_pid`;
    /// the watch is armed regardless, and its exit acts only if that pid is the
    /// `current_pid` when the exit lands.
    pub fn armable_pid(&self) -> Option<i32> {
        match self {
            DaemonPresenceUpdate::GatewayUp { pid } => *pid,
            DaemonPresenceUpdate::PidSeen { pid } => Some(*pid),
            _ => None,
        }
    }
}

impl DaemonPresence {
    /// Zero the "live work" pair — one concept, always reset together on every
    /// restart-or-down path. (The running-decay arm deliberately keeps the session
    /// count, so it does NOT use this.)
    fn clear_concurrency(&mut self) {
        self.active_sessions = 0;
        self.in_flight_turns.clear();
    }

    /// Transition to `Down` + clear the live-work pair AND `current_pid`, so a
    /// must-clear-on-down field can't be forgotten at one of the four down sites.
    /// `current_pid` is cleared because a Down daemon has no live gateway pid:
    /// leaving it set strands the adoption on the dead pid, so a reconnect as a new
    /// pid whose `gateway_start` is missed can't re-adopt via `PidSeen` (None-only)
    /// and the new pid's exit stays a no-op until the presence sweep.
    ///
    /// `last_seen` is anchored to `now` HERE because the sweep removes a Down
    /// entry on that clock: on an abrupt death, where `last_seen` can be
    /// minutes stale, the entry would be swept before any reader showed the
    /// gateway Down. Taking `now` makes entering Down without anchoring the
    /// clock unrepresentable.
    fn enter_down(&mut self, now: SystemTime) {
        self.liveness = DaemonLiveness::Down;
        self.clear_concurrency();
        self.current_pid = None;
        self.last_seen = now;
    }
}

/// Merge one presence delta into `key`'s `(source, instance)` entry of
/// `scene.daemons` — never a source-wide one. Called by the reducer task off the
/// SIBLING channel — NEVER through `Reducer::apply` (which is `AgentId`-pure).
/// Every update but `PidExited` refreshes `last_seen`. Only a start shows an absent
/// daemon or brings a Down one back.
pub fn apply_presence(
    scene: &mut SceneState,
    key: &DaemonInstanceKey,
    update: DaemonPresenceUpdate,
    now: SystemTime,
) {
    use DaemonPresenceUpdate::*;
    let (source, instance) = (key.source(), key.instance());
    let starts = matches!(
        update,
        GatewayUp { .. } | SessionStarted | TurnStarted { .. }
    );
    // Any other update of a gateway the office never showed may be a stopped one's:
    // its stop, the ending OpenClaw sends behind that
    // (`openclaw/fixtures/tool-run-hermetic`), the `PidSeen` `into_msgs` sends
    // behind both, or its exit. A fresh entry is UP, a phantom live mascot.
    let p = if starts {
        scene
            .daemons
            .get_or_insert_with(source, instance, || DaemonPresence {
                liveness: DaemonLiveness::UP,
                active_sessions: 0,
                last_seen: now,
                entered_at: now,
                in_flight_turns: Default::default(),
                current_pid: None,
            })
    } else {
        let Some(p) = scene.daemons.get_mut(source, instance) else {
            return;
        };
        p
    };
    // Proof-of-life ONLY. A `PidExited` on the ordinary clean stop lands after
    // `GatewayDown` already cleared `current_pid`, so its arm is a no-op — yet
    // stamping the clock here would push out the sweep's removal of the Down
    // entry. This skips BOTH `PidExited` sub-cases, which is why the MATCHING one
    // (the abrupt death) anchors the clock in `enter_down`.
    if !matches!(update, PidExited { .. }) {
        p.last_seen = now;
    }
    if p.liveness == DaemonLiveness::Down {
        // An ending that lands after the stop is the stopped process's own.
        if !starts {
            return;
        }
        p.liveness = DaemonLiveness::UP;
        // The sim walks the mascot in from here; Idle↔Running leaves it, so a
        // mascot already in the room does not walk in again.
        p.entered_at = now;
    }
    match update {
        GatewayUp { pid } => {
            p.current_pid = pid;
            p.clear_concurrency();
            p.liveness = DaemonLiveness::UP;
        }
        GatewayDown => {
            p.enter_down(now);
        }
        SessionStarted => {
            p.active_sessions = p.active_sessions.saturating_add(1);
        }
        SessionEnded => {
            // Saturating: a pre-attach session_start we never saw must not underflow.
            p.active_sessions = p.active_sessions.saturating_sub(1);
        }
        TurnStarted { turn } => {
            // Stamped with THIS observation, so the turn ages on its own clock.
            p.in_flight_turns.insert(turn, now);
            // Running itself is DERIVED from the now-non-empty turn set by
            // `display_state()`, never stored.
            p.liveness = DaemonLiveness::UP;
        }
        TurnEnded { turn } => {
            p.in_flight_turns.remove(&turn);
            // Heals Degraded as a start does, whatever other turns still run.
            p.liveness = DaemonLiveness::UP;
        }
        // The gateway is alive but its model backend broke: Degraded persists until
        // the next TurnEnded / TurnStarted / GatewayUp.
        TurnFailed { turn } => {
            p.in_flight_turns.remove(&turn);
            // Degraded regardless of any OTHER turn still in flight — the projection
            // renders Degraded over Running (degraded checked first).
            p.liveness = DaemonLiveness::Up { degraded: true };
        }
        PidSeen { pid } => {
            if p.current_pid.is_none() {
                p.current_pid = Some(pid);
            }
        }
        // Only the adopted pid (`current_pid`) dying takes the daemon down: a stale receipt
        // for an old pid after a restart is a no-op, so the live daemon stays up.
        PidExited { pid } => {
            if p.current_pid == Some(pid) {
                p.enter_down(now);
            }
        }
    }
}

/// Decay one daemon source's stale presence on the reducer's sweep tick,
/// INSTANCE-LOCALLY: each instance decays on its OWN `last_seen`, so traffic from
/// gateway A can never renew gateway B. Per instance: each in-flight TURN expires
/// `ttl.running_decay_ms` after ITS OWN last observation (so a dropped end
/// self-heals even while the gateway keeps serving other turns — never a latch),
/// any live state → DOWN after `ttl.silence_ms` of total silence unless
/// `alive` finds its process running, since a quiet gateway sends nothing either,
/// and a `Down` entry is REMOVED after `ttl.down_remove_ms`. Expiring a turn lease
/// never clears `degraded` — a separate axis only a real
/// `TurnEnded`/`TurnStarted`/`GatewayUp` heals.
pub(crate) fn sweep_presence_ttl(
    scene: &mut SceneState,
    source: &str,
    ttl: PresenceTtl,
    now: SystemTime,
    alive: impl Fn(i32) -> bool,
) {
    let mut doomed: Vec<DaemonInstanceId> = Vec::new();
    for (instance, p) in scene.daemons.instances_of_mut(source) {
        let idle_ms = now
            .duration_since(p.last_seen)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if p.liveness == DaemonLiveness::Down {
            if idle_ms >= ttl.down_remove_ms {
                doomed.push(instance.clone());
            }
        } else if idle_ms >= ttl.silence_ms && !p.current_pid.is_some_and(&alive) {
            p.enter_down(now);
        } else {
            p.in_flight_turns.retain(|_, started| {
                now.duration_since(*started)
                    .map(|d| (d.as_millis() as u64) < ttl.running_decay_ms)
                    // A clock regression keeps the lease: a backwards step must not
                    // expire every turn at once.
                    .unwrap_or(true)
            });
        }
    }
    scene.daemons.remove_instances(source, &doomed);
}

/// Drive EVERY instance of a source to `Down` (the sim walks each mascot out),
/// skipping any already Down — idempotent, so the `down_remove_ms` removal timer
/// in [`sweep_presence_ttl`] isn't reset on every tick. [`sweep_registered`] calls
/// this for a source DISCONNECTED in the Sources panel: the presence side-channel
/// is separate from the `AgentEvent` connection gate, so a disconnect must
/// reconcile presence too. Source-WIDE by design.
pub(crate) fn mark_presence_down(scene: &mut SceneState, source: &str, now: SystemTime) {
    for (_, p) in scene.daemons.instances_of_mut(source) {
        if p.liveness != DaemonLiveness::Down {
            p.enter_down(now);
        }
    }
}

/// The reducer task's presence sweep over every registered daemon source: one
/// `connected` refuses goes Down first, then each decays on its own TTL, `alive`
/// answering for a silent one's process.
pub fn sweep_registered(
    scene: &mut SceneState,
    now: SystemTime,
    connected: impl Fn(&str) -> bool,
    alive: impl Fn(i32) -> bool,
) {
    for (source, ttl) in crate::source::registry::daemon_sources() {
        if !connected(source) {
            mark_presence_down(scene, source, now);
        }
        sweep_presence_ttl(scene, source, ttl, now, &alive);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DaemonState;

    // Every assertion runs against TWO synthetic sources, to prove the state
    // machine is daemon-AGNOSTIC: a 2nd daemon needs zero new code here.
    const SOURCES: [&str; 2] = ["openclaw", "daemon2"];

    /// Every timing test derives its offsets FROM the profile, so mutating a
    /// literal also mutates each test's expectation — this direct pin is the only
    /// guard on the literals themselves.
    #[test]
    fn default_presence_profile_has_its_intended_durations() {
        assert_eq!(PresenceTtl::DEFAULT.running_decay_ms, 600_000); // 10 min
        assert_eq!(PresenceTtl::DEFAULT.silence_ms, 300_000); // 5 min
        assert_eq!(PresenceTtl::DEFAULT.down_remove_ms, 5_000); // 5 s
    }

    /// What a sweep hears of any process it asks after.
    const RUNS: fn(i32) -> bool = |_| true;
    const GONE: fn(i32) -> bool = |_| false;

    fn ms(m: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(m)
    }

    /// The canonical SINGLE instance the state-machine tests run against; the
    /// multi-INSTANCE guarantees have their own suite (`inst`/`apply_at`).
    fn ikey(src: &str) -> DaemonInstanceKey {
        DaemonInstanceKey::new(src, inst("1"))
    }
    fn inst(id: &str) -> DaemonInstanceId {
        DaemonInstanceId::new(id).expect("non-empty test instance id")
    }
    fn apply(s: &mut SceneState, src: &str, u: DaemonPresenceUpdate, at: SystemTime) {
        apply_presence(s, &ikey(src), u, at);
    }
    fn apply_at(s: &mut SceneState, src: &str, id: &str, u: DaemonPresenceUpdate, at: u64) {
        apply_presence(s, &DaemonInstanceKey::new(src, inst(id)), u, ms(at));
    }
    fn p_opt<'a>(s: &'a SceneState, src: &str) -> Option<&'a DaemonPresence> {
        s.daemon(src, ikey(src).instance())
    }
    fn p<'a>(s: &'a SceneState, src: &str) -> &'a DaemonPresence {
        p_opt(s, src).expect("presence entry")
    }
    fn st_at(s: &SceneState, src: &str, id: &str) -> Option<DaemonState> {
        s.daemon(src, &inst(id)).map(|p| p.display_state())
    }
    fn st(s: &SceneState, src: &str) -> DaemonState {
        p(s, src).display_state()
    }
    fn sessions(s: &SceneState, src: &str) -> u32 {
        p(s, src).active_sessions
    }
    fn entered_at(s: &SceneState, src: &str) -> SystemTime {
        p(s, src).entered_at
    }
    fn last_seen(s: &SceneState, src: &str) -> SystemTime {
        p(s, src).last_seen
    }
    fn up(s: &mut SceneState, src: &str, pid: i32, at: u64) {
        apply(
            s,
            src,
            DaemonPresenceUpdate::GatewayUp { pid: Some(pid) },
            ms(at),
        );
    }

    #[test]
    fn gateway_up_sets_idle_and_records_pid() {
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 4242, 0);
            assert_eq!(st(&s, src), DaemonState::Idle);
            assert_eq!(p(&s, src).current_pid, Some(4242));
        }
    }

    #[test]
    fn gateway_up_resets_sessions_and_in_flight_turns() {
        for src in SOURCES {
            let mut s = SceneState::default();
            apply(&mut s, src, DaemonPresenceUpdate::SessionStarted, ms(0));
            apply(&mut s, src, DaemonPresenceUpdate::SessionStarted, ms(1));
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnStarted {
                    turn: TurnKey::Id("r".into()),
                },
                ms(2),
            );
            assert_eq!(st(&s, src), DaemonState::Running);
            up(&mut s, src, 1, 3);
            assert_eq!(st(&s, src), DaemonState::Idle);
            assert_eq!(sessions(&s, src), 0);
            assert!(p(&s, src).in_flight_turns.is_empty());
        }
    }

    #[test]
    fn gateway_down_sets_down() {
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 1, 0);
            apply(&mut s, src, DaemonPresenceUpdate::GatewayDown, ms(1));
            assert_eq!(st(&s, src), DaemonState::Down);
        }
    }

    #[test]
    fn pid_exited_never_materializes_a_daemon() {
        for src in SOURCES {
            let mut s = SceneState::default();
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::PidExited { pid: 100 },
                ms(1),
            );
            assert!(
                p_opt(&s, src).is_none(),
                "PidExited on an absent daemon must not create an entry"
            );
        }
    }

    #[test]
    fn session_count_increments_and_saturates_at_zero() {
        for src in SOURCES {
            let mut s = SceneState::default();
            apply(&mut s, src, DaemonPresenceUpdate::SessionStarted, ms(0));
            apply(&mut s, src, DaemonPresenceUpdate::SessionStarted, ms(1));
            assert_eq!(sessions(&s, src), 2);
            for i in 0..3 {
                apply(&mut s, src, DaemonPresenceUpdate::SessionEnded, ms(2 + i));
            }
            assert_eq!(
                sessions(&s, src),
                0,
                "saturating — a pre-attach miss never underflows"
            );
        }
    }

    #[test]
    fn running_holds_until_the_last_turn_ends() {
        for src in SOURCES {
            let mut s = SceneState::default();
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnStarted {
                    turn: TurnKey::Id("a".into()),
                },
                ms(0),
            );
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnStarted {
                    turn: TurnKey::Id("b".into()),
                },
                ms(1),
            );
            assert_eq!(st(&s, src), DaemonState::Running);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnEnded {
                    turn: TurnKey::Id("a".into()),
                },
                ms(2),
            );
            assert_eq!(st(&s, src), DaemonState::Running, "b still in flight");
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnEnded {
                    turn: TurnKey::Id("b".into()),
                },
                ms(3),
            );
            assert_eq!(st(&s, src), DaemonState::Idle);
        }
    }

    #[test]
    fn failed_turn_degrades_the_daemon() {
        for src in SOURCES {
            let mut s = SceneState::default();
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnStarted {
                    turn: TurnKey::Id("r".into()),
                },
                ms(0),
            );
            assert_eq!(st(&s, src), DaemonState::Running);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnFailed {
                    turn: TurnKey::Id("r".into()),
                },
                ms(1),
            );
            assert_eq!(
                st(&s, src),
                DaemonState::Degraded,
                "a failed turn ⇒ degraded"
            );
            assert!(
                p(&s, src).in_flight_turns.is_empty(),
                "the failed turn leaves the in-flight set"
            );
        }
    }

    #[test]
    fn a_new_turn_clears_degraded_back_to_running() {
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnFailed {
                    turn: TurnKey::Id("a".into()),
                },
                ms(0),
            );
            assert_eq!(st(&s, src), DaemonState::Degraded);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnStarted {
                    turn: TurnKey::Id("b".into()),
                },
                ms(1),
            );
            assert_eq!(
                st(&s, src),
                DaemonState::Running,
                "a fresh attempt re-enters Running (the gateway is trying again)"
            );
        }
    }

    #[test]
    fn a_successful_turn_heals_degraded_to_idle() {
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnFailed {
                    turn: TurnKey::Id("a".into()),
                },
                ms(0),
            );
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnStarted {
                    turn: TurnKey::Id("b".into()),
                },
                ms(1),
            );
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnEnded {
                    turn: TurnKey::Id("b".into()),
                },
                ms(2),
            );
            assert_eq!(
                st(&s, src),
                DaemonState::Idle,
                "a clean turn drains the in-flight set ⇒ heals to idle"
            );
        }
    }

    #[test]
    fn a_clean_end_heals_degraded_beside_a_turn_in_flight() {
        use DaemonPresenceUpdate::*;
        let turn = |id: &str| TurnKey::Id(id.into());
        for src in SOURCES {
            let mut s = SceneState::default();
            for id in ["a", "b", "c"] {
                apply(&mut s, src, TurnStarted { turn: turn(id) }, ms(0));
            }
            apply(&mut s, src, TurnFailed { turn: turn("a") }, ms(1));
            assert_eq!(st(&s, src), DaemonState::Degraded);
            apply(&mut s, src, TurnEnded { turn: turn("b") }, ms(2));
            assert_eq!(st(&s, src), DaemonState::Running, "c is still in flight");
        }
    }

    #[test]
    fn gateway_restart_clears_degraded() {
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnFailed {
                    turn: TurnKey::Id("a".into()),
                },
                ms(0),
            );
            assert_eq!(st(&s, src), DaemonState::Degraded);
            up(&mut s, src, 9, 1);
            assert_eq!(
                st(&s, src),
                DaemonState::Idle,
                "a restart (re-auth, provider back) clears the degraded latch"
            );
        }
    }

    #[test]
    fn pid_seen_adopts_when_current_pid_is_none() {
        for src in SOURCES {
            // Mid-attach: pixtuoid never saw `gateway_start`, so the entry is first
            // created by a plain activity event carrying `_pid`, its update first.
            let mut s = SceneState::default();
            apply(&mut s, src, DaemonPresenceUpdate::SessionStarted, ms(0));
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::PidSeen { pid: 555 },
                ms(0),
            );
            assert_eq!(
                p(&s, src).current_pid,
                Some(555),
                "the live pid is adopted, so its watch's exit can take the daemon down"
            );
            assert_eq!(st(&s, src), DaemonState::Idle);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::PidExited { pid: 555 },
                ms(1),
            );
            assert_eq!(st(&s, src), DaemonState::Down);
        }
    }

    #[test]
    fn pid_seen_never_clobbers_a_known_pid() {
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 100, 0);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::PidSeen { pid: 999 },
                ms(1),
            );
            assert_eq!(
                p(&s, src).current_pid,
                Some(100),
                "PidSeen is adopt-only-when-None; GatewayUp owns re-adoption"
            );
        }
    }

    #[test]
    fn pid_seen_neither_resurrects_nor_adopts_onto_a_down_daemon() {
        // `into_msgs` appends PidSeen to a state-bearing update, so resurrection
        // rides on that sibling, never on PidSeen alone.
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            apply(&mut s, src, DaemonPresenceUpdate::GatewayDown, ms(0));
            assert_eq!(st(&s, src), DaemonState::Down);
            apply(&mut s, src, DaemonPresenceUpdate::PidSeen { pid: 7 }, ms(1));
            assert_eq!(
                (st(&s, src), p(&s, src).current_pid),
                (DaemonState::Down, None),
                "a Down daemon has no live pid to adopt"
            );
        }
    }

    #[test]
    fn the_stop_of_a_gateway_the_office_never_showed_shows_none() {
        use DaemonPresenceUpdate::*;
        let turn = || TurnKey::Id("a".into());
        for src in SOURCES {
            for ending in [
                SessionEnded,
                TurnEnded { turn: turn() },
                TurnFailed { turn: turn() },
            ] {
                let mut s = SceneState::default();
                let behind = format!("{src}: {ending:?}");
                for update in [GatewayDown, PidSeen { pid: 7 }, ending, PidSeen { pid: 7 }] {
                    apply(&mut s, src, update, ms(0));
                    assert!(p_opt(&s, src).is_none(), "{behind}");
                }
            }
        }
    }

    #[test]
    fn armable_pid_is_only_gateway_up_some_and_pid_seen() {
        use DaemonPresenceUpdate::*;
        assert_eq!(GatewayUp { pid: Some(7) }.armable_pid(), Some(7));
        assert_eq!(GatewayUp { pid: None }.armable_pid(), None);
        assert_eq!(PidSeen { pid: 9 }.armable_pid(), Some(9));
        assert_eq!(GatewayDown.armable_pid(), None);
        assert_eq!(SessionStarted.armable_pid(), None);
        assert_eq!(
            TurnStarted {
                turn: TurnKey::Id("r".into())
            }
            .armable_pid(),
            None
        );
        assert_eq!(PidExited { pid: 3 }.armable_pid(), None);
    }

    #[test]
    fn pid_seen_re_adopts_after_an_abrupt_down_so_the_second_cycle_acts() {
        use DaemonPresenceUpdate::*;
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 100, 0); // P1 live
            apply(&mut s, src, PidExited { pid: 100 }, ms(1)); // P1 dies → Down
            assert_eq!(st(&s, src), DaemonState::Down);
            // Reconnect as P2; gateway_start missed → only a normal event + PidSeen.
            apply(&mut s, src, SessionStarted, ms(2));
            apply(&mut s, src, PidSeen { pid: 200 }, ms(2));
            assert_eq!(
                p(&s, src).current_pid,
                Some(200),
                "PidSeen must re-adopt the live pid after a Down"
            );
            apply(&mut s, src, PidExited { pid: 200 }, ms(4));
            assert_eq!(
                st(&s, src),
                DaemonState::Down,
                "the second-cycle PidExited took the re-adopted daemon down"
            );
        }
    }

    #[test]
    fn a_decoded_pid_follows_its_updates_and_never_rides_alone() {
        use DaemonPresenceUpdate::*;
        let deltas = |updates, pid| {
            let decoded = DecodedPresence {
                instance: inst("1"),
                updates,
                pid,
            };
            decoded
                .into_msgs("openclaw")
                .map(|m| m.delta)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            deltas(vec![SessionStarted], Some(7)),
            vec![SessionStarted, PidSeen { pid: 7 }]
        );
        assert_eq!(deltas(vec![], Some(7)), vec![]);
    }

    /// A restart inside the Down window whose `gateway_start` was lost, each
    /// update followed by the `PidSeen` `into_msgs` adds for its `_pid`.
    #[test]
    fn a_restart_after_a_clean_stop_outlives_the_old_gateways_exit() {
        use DaemonPresenceUpdate::*;
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 100, 0);
            for (i, update) in [GatewayDown, SessionEnded, SessionStarted]
                .into_iter()
                .enumerate()
            {
                let pid = if matches!(update, SessionStarted) {
                    200
                } else {
                    100
                };
                let at = ms(1 + i as u64);
                apply(&mut s, src, update, at);
                apply(&mut s, src, PidSeen { pid }, at);
            }
            apply(&mut s, src, PidExited { pid: 100 }, ms(10));
            assert_eq!(
                (st(&s, src), p(&s, src).current_pid),
                (DaemonState::Idle, Some(200)),
                "the old gateway's exit must not take its live replacement down"
            );
            apply(&mut s, src, PidExited { pid: 200 }, ms(11));
            assert_eq!(st(&s, src), DaemonState::Down);
        }
    }

    #[test]
    fn pid_exit_matching_current_takes_the_daemon_down() {
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::PidExited { pid: 7 },
                ms(1),
            );
            assert_eq!(st(&s, src), DaemonState::Down);
        }
    }

    #[test]
    fn stale_pid_exit_after_restart_leaves_the_daemon_up() {
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 1, 0);
            up(&mut s, src, 2, 1);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::PidExited { pid: 1 },
                ms(2),
            );
            assert_eq!(
                st(&s, src),
                DaemonState::Idle,
                "P2 stays up; stale P1 exit ignored"
            );
            assert_eq!(p(&s, src).current_pid, Some(2));
        }
    }

    #[test]
    fn an_ending_after_a_gateway_stop_leaves_it_down() {
        use DaemonPresenceUpdate::*;
        let turn = || TurnKey::Id("r".into());
        for src in SOURCES {
            for ending in [
                SessionEnded,
                TurnEnded { turn: turn() },
                TurnFailed { turn: turn() },
            ] {
                let mut s = SceneState::default();
                up(&mut s, src, 7, 0);
                apply(&mut s, src, TurnStarted { turn: turn() }, ms(1));
                apply(&mut s, src, GatewayDown, ms(2));
                apply(&mut s, src, ending.clone(), ms(3));
                apply(&mut s, src, PidSeen { pid: 7 }, ms(3));
                assert_eq!(
                    (st(&s, src), p(&s, src).current_pid, sessions(&s, src)),
                    (DaemonState::Down, None, 0),
                    "{ending:?}"
                );
            }
        }
    }

    #[test]
    fn a_start_resurrects_a_down_gateway() {
        use DaemonPresenceUpdate::*;
        let turn = TurnKey::Id("r1".into());
        for src in SOURCES {
            for down in [GatewayDown, PidExited { pid: 1 }] {
                for (start, state, pid) in [
                    (GatewayUp { pid: Some(2) }, DaemonState::Idle, Some(2)),
                    // A gateway back from a disconnect, or restarted with its
                    // `gateway_start` lost, says so with one of these.
                    (SessionStarted, DaemonState::Idle, None),
                    (
                        TurnStarted { turn: turn.clone() },
                        DaemonState::Running,
                        None,
                    ),
                ] {
                    let mut s = SceneState::default();
                    up(&mut s, src, 1, 0);
                    apply(&mut s, src, down.clone(), ms(1));
                    assert_eq!(st(&s, src), DaemonState::Down);
                    apply(&mut s, src, start.clone(), ms(2));
                    assert_eq!(
                        (st(&s, src), p(&s, src).current_pid, entered_at(&s, src)),
                        (state, pid, ms(2)),
                        "{start:?} after {down:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn entered_at_reanchors_on_resurrection_but_not_on_idle_running() {
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 1, 0);
            assert_eq!(entered_at(&s, src), ms(0));
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnStarted {
                    turn: TurnKey::Id("r".into()),
                },
                ms(2000),
            );
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnEnded {
                    turn: TurnKey::Id("r".into()),
                },
                ms(3000),
            );
            assert_eq!(
                entered_at(&s, src),
                ms(0),
                "idle↔running must not move entered_at"
            );
            apply(&mut s, src, DaemonPresenceUpdate::GatewayDown, ms(4000));
            apply(&mut s, src, DaemonPresenceUpdate::SessionStarted, ms(9000));
            assert_eq!(st(&s, src), DaemonState::Idle);
            assert_eq!(
                entered_at(&s, src),
                ms(9000),
                "resurrection re-anchors the walk-in"
            );
        }
    }

    #[test]
    fn mark_presence_down_anchors_the_removal_clock_idempotently() {
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 1, 0);
            mark_presence_down(&mut s, src, ms(1000));
            assert_eq!(st(&s, src), DaemonState::Down);
            assert_eq!(
                last_seen(&s, src),
                ms(1000),
                "Down re-anchors the removal clock"
            );
            mark_presence_down(&mut s, src, ms(5000));
            assert_eq!(
                last_seen(&s, src),
                ms(1000),
                "idempotent: already-Down is untouched"
            );
        }
        let mut s = SceneState::default();
        up(&mut s, "openclaw", 1, 0);
        mark_presence_down(&mut s, "not-a-source", ms(6000));
        assert_eq!(s.daemons().count(), 1);
    }

    #[test]
    fn a_silent_gateway_goes_down_only_once_its_process_is_gone() {
        let ttl = PresenceTtl::DEFAULT;
        let silent = ms(ttl.silence_ms);
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            apply(&mut s, src, DaemonPresenceUpdate::SessionStarted, ms(0));
            sweep_presence_ttl(&mut s, src, ttl, silent, |pid| pid == 7);
            assert_eq!(st(&s, src), DaemonState::Idle, "quiet, not dead");
            sweep_presence_ttl(&mut s, src, ttl, ms(ttl.silence_ms - 1), GONE);
            assert_eq!(st(&s, src), DaemonState::Idle, "not yet silent for long");
            sweep_presence_ttl(&mut s, src, ttl, silent, GONE);
            assert_eq!(
                (st(&s, src), sessions(&s, src), last_seen(&s, src)),
                (DaemonState::Down, 0, silent),
                "its removal clock starts as it goes down"
            );
        }
    }

    #[test]
    fn a_turn_of_minutes_reads_running_to_its_end() {
        const FOUR_MINUTES: u64 = 4 * 60 * 1_000;
        let turn = || TurnKey::Id("r".into());
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnStarted { turn: turn() },
                ms(0),
            );
            sweep_presence_ttl(&mut s, src, PresenceTtl::DEFAULT, ms(FOUR_MINUTES), RUNS);
            assert_eq!(st(&s, src), DaemonState::Running);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnEnded { turn: turn() },
                ms(FOUR_MINUTES),
            );
            assert_eq!(st(&s, src), DaemonState::Idle);
        }
    }

    #[test]
    fn a_retrys_start_renews_its_turns_lease_and_one_end_ends_it() {
        let ttl = PresenceTtl::DEFAULT;
        let turn = || TurnKey::Id("r".into());
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            for at in [0, ttl.running_decay_ms - 1] {
                apply(
                    &mut s,
                    src,
                    DaemonPresenceUpdate::TurnStarted { turn: turn() },
                    ms(at),
                );
            }
            sweep_presence_ttl(&mut s, src, ttl, ms(ttl.running_decay_ms + 1), RUNS);
            assert_eq!(st(&s, src), DaemonState::Running);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnEnded { turn: turn() },
                ms(ttl.running_decay_ms + 1),
            );
            assert_eq!(st(&s, src), DaemonState::Idle);
        }
    }

    #[test]
    fn sweep_removes_a_down_entry_after_down_remove_ms() {
        let ttl = PresenceTtl::DEFAULT;
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            apply(&mut s, src, DaemonPresenceUpdate::GatewayDown, ms(0));
            sweep_presence_ttl(&mut s, src, ttl, ms(ttl.down_remove_ms - 1), GONE);
            assert!(
                p_opt(&s, src).is_some(),
                "still present inside the Down window"
            );
            sweep_presence_ttl(&mut s, src, ttl, ms(ttl.down_remove_ms + 1), GONE);
            assert!(
                p_opt(&s, src).is_none(),
                "removed once the Down window elapsed"
            );
        }
    }

    #[test]
    fn sweep_self_heals_a_stranded_running_after_the_grace_window() {
        let ttl = PresenceTtl::DEFAULT;
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnStarted {
                    turn: TurnKey::Id("stranded".into()),
                },
                ms(0),
            );
            assert_eq!(st(&s, src), DaemonState::Running);
            sweep_presence_ttl(&mut s, src, ttl, ms(ttl.running_decay_ms + 1), RUNS);
            assert_eq!(
                st(&s, src),
                DaemonState::Idle,
                "stranded running self-heals to idle"
            );
            assert!(p(&s, src).in_flight_turns.is_empty());
        }
    }

    #[test]
    fn a_clock_regression_keeps_an_in_flight_lease() {
        let ttl = PresenceTtl::DEFAULT;
        for src in SOURCES {
            let mut s = SceneState::default();
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnStarted {
                    turn: TurnKey::Id("r".into()),
                },
                ms(10_000),
            );
            assert_eq!(st(&s, src), DaemonState::Running);
            // Sweep with `now` BEFORE the turn's own stamp.
            sweep_presence_ttl(&mut s, src, ttl, ms(0), RUNS);
            assert_eq!(
                st(&s, src),
                DaemonState::Running,
                "a backwards clock must not expire a live turn"
            );
        }
    }

    #[test]
    fn a_degraded_daemon_outlasts_the_turn_lease_but_not_its_process() {
        let ttl = PresenceTtl::DEFAULT;
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnFailed {
                    turn: TurnKey::Id("r".into()),
                },
                ms(0),
            );
            assert_eq!(st(&s, src), DaemonState::Degraded);
            sweep_presence_ttl(&mut s, src, ttl, ms(ttl.running_decay_ms + 1), RUNS);
            assert_eq!(
                st(&s, src),
                DaemonState::Degraded,
                "Degraded must NOT running-decay to Idle (only Running does)"
            );
            let past_both = ttl.silence_ms.max(ttl.running_decay_ms + 1);
            sweep_presence_ttl(&mut s, src, ttl, ms(past_both), GONE);
            assert_eq!(
                st(&s, src),
                DaemonState::Down,
                "a silent daemon whose process is gone goes down, Degraded or not"
            );
        }
    }

    #[test]
    fn sweep_on_an_unknown_source_is_a_noop() {
        let ttl = PresenceTtl::DEFAULT;
        let mut s = SceneState::default();
        assert_eq!(s.daemons().count(), 0);
        sweep_presence_ttl(&mut s, "never-seen", ttl, ms(ttl.silence_ms + 1), GONE);
        assert_eq!(
            s.daemons().count(),
            0,
            "sweeping an unknown source mints no phantom entry"
        );
        assert!(p_opt(&s, "never-seen").is_none());
    }

    #[test]
    fn sweep_within_the_grace_window_keeps_running() {
        let ttl = PresenceTtl::DEFAULT;
        for src in SOURCES {
            let mut s = SceneState::default();
            up(&mut s, src, 7, 0);
            apply(
                &mut s,
                src,
                DaemonPresenceUpdate::TurnStarted {
                    turn: TurnKey::Id("r".into()),
                },
                ms(0),
            );
            sweep_presence_ttl(&mut s, src, ttl, ms(ttl.running_decay_ms - 1), RUNS);
            assert_eq!(
                st(&s, src),
                DaemonState::Running,
                "still within the decay grace"
            );
        }
    }

    #[test]
    fn two_daemons_coexist_with_independent_presence() {
        let mut s = SceneState::default();
        up(&mut s, "openclaw", 1, 0);
        apply(
            &mut s,
            "daemon2",
            DaemonPresenceUpdate::TurnStarted {
                turn: TurnKey::Id("r".into()),
            },
            ms(1),
        );
        assert_eq!(st(&s, "openclaw"), DaemonState::Idle);
        assert_eq!(st(&s, "daemon2"), DaemonState::Running);
        apply(&mut s, "openclaw", DaemonPresenceUpdate::GatewayDown, ms(2));
        assert_eq!(st(&s, "openclaw"), DaemonState::Down);
        assert_eq!(
            st(&s, "daemon2"),
            DaemonState::Running,
            "daemon2 unaffected by openclaw down"
        );
        assert_eq!(s.daemons().count(), 2);
    }

    // OpenClaw officially supports several isolated gateways on one host, which is
    // why `daemons` keys on (source, instance): every assertion in the suite below
    // fails against a source-only key.
    const A: &str = "18789";
    const B: &str = "19789";

    #[test]
    fn two_gateway_instances_of_one_source_hold_independent_state() {
        let src = "openclaw";
        let mut s = SceneState::default();
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::GatewayUp { pid: None },
            0,
        );
        apply_at(
            &mut s,
            src,
            B,
            DaemonPresenceUpdate::GatewayUp { pid: None },
            0,
        );
        assert_eq!(s.daemons().count(), 2, "two ports ⇒ two mascots");
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::TurnStarted {
                turn: TurnKey::Id("r1".into()),
            },
            1,
        );
        assert_eq!(st_at(&s, src, A), Some(DaemonState::Running));
        assert_eq!(
            st_at(&s, src, B),
            Some(DaemonState::Idle),
            "gateway A's turn must not make gateway B running"
        );
        apply_at(&mut s, src, A, DaemonPresenceUpdate::GatewayDown, 2);
        assert_eq!(st_at(&s, src, A), Some(DaemonState::Down));
        assert_eq!(
            st_at(&s, src, B),
            Some(DaemonState::Idle),
            "gateway A's stop must not take gateway B down"
        );
    }

    #[test]
    fn restart_on_the_same_port_reuses_the_mascot_and_re_adopts_its_process() {
        let src = "openclaw";
        let mut s = SceneState::default();
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::GatewayUp { pid: Some(100) },
            0,
        );
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::GatewayUp { pid: Some(200) },
            10,
        );
        assert_eq!(s.daemons().count(), 1, "a restart is the SAME instance");
        assert_eq!(
            s.daemon(src, &inst(A)).and_then(|p| p.current_pid),
            Some(200)
        );
    }

    #[test]
    fn an_abrupt_matching_exit_anchors_the_removal_clock_at_the_death_instant() {
        // An abrupt death (SIGKILL/OOM) lands no `GatewayDown`, so the synthesized
        // receipt's pid STILL MATCHES and this arm really transitions to Down — with
        // a `last_seen` that an idle gateway leaves minutes stale.
        let src = "openclaw";
        let mut s = SceneState::default();
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::GatewayUp { pid: Some(7) },
            0,
        );
        // 60s of idle silence, then the kill.
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::PidExited { pid: 7 },
            60_000,
        );
        let p = s.daemon(src, &inst(A)).expect("present");
        assert_eq!(
            p.liveness,
            DaemonLiveness::Down,
            "the matching pid downs it"
        );
        assert_eq!(
            p.last_seen,
            ms(60_000),
            "entering Down must anchor the removal clock at the DEATH instant, not \
             leave it at the last proof-of-life 60s earlier"
        );
    }

    #[test]
    fn a_non_matching_exit_receipt_does_not_restart_the_removal_clock() {
        // The ORDINARY clean stop: `GatewayDown` clears `current_pid`, so the armed
        // pid's receipt arrives NON-matching. Upstream awaits its stop hook before
        // closing, so this ordering is the norm, not a race.
        let src = "openclaw";
        let mut s = SceneState::default();
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::GatewayUp { pid: Some(7) },
            0,
        );
        apply_at(&mut s, src, A, DaemonPresenceUpdate::GatewayDown, 1_000);
        let at_down = s.daemon(src, &inst(A)).expect("present").last_seen;
        // The receipt for pid 7, no longer adopted, lands 3s later.
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::PidExited { pid: 7 },
            4_000,
        );
        assert_eq!(
            s.daemon(src, &inst(A)).expect("present").last_seen,
            at_down,
            "a death receipt must not refresh the presence clock — the sweep's removal \
             is timed off it"
        );
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::PidSeen { pid: 9 },
            5_000,
        );
        assert!(
            s.daemon(src, &inst(A)).expect("present").last_seen > at_down,
            "proof of life must still refresh it"
        );
    }

    #[test]
    fn a_stale_exit_receipt_for_the_replaced_process_is_a_no_op() {
        let src = "openclaw";
        let mut s = SceneState::default();
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::GatewayUp { pid: Some(100) },
            0,
        );
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::GatewayUp { pid: Some(200) },
            10,
        );
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::PidExited { pid: 100 },
            11,
        );
        assert_eq!(
            st_at(&s, src, A),
            Some(DaemonState::Idle),
            "the old generation's exit must not down the replacement"
        );
        apply_at(
            &mut s,
            src,
            B,
            DaemonPresenceUpdate::GatewayUp { pid: None },
            11,
        );
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::PidExited { pid: 200 },
            12,
        );
        assert_eq!(st_at(&s, src, A), Some(DaemonState::Down));
        assert_eq!(
            st_at(&s, src, B),
            Some(DaemonState::Idle),
            "one gateway's process exit is instance-local"
        );
    }

    #[test]
    fn exit_receipt_for_an_unseen_instance_creates_nothing() {
        let mut s = SceneState::default();
        apply_at(
            &mut s,
            "openclaw",
            A,
            DaemonPresenceUpdate::PidExited { pid: 7 },
            0,
        );
        assert_eq!(s.daemons().count(), 0);
    }

    #[test]
    fn ttl_decay_is_instance_local() {
        let src = "openclaw";
        let ttl = PresenceTtl::DEFAULT;
        let mut s = SceneState::default();
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::GatewayUp { pid: None },
            0,
        );
        let late = ttl.silence_ms + 1;
        apply_at(
            &mut s,
            src,
            B,
            DaemonPresenceUpdate::GatewayUp { pid: None },
            late,
        );
        sweep_presence_ttl(&mut s, src, ttl, ms(late), RUNS);
        assert_eq!(
            st_at(&s, src, A),
            Some(DaemonState::Down),
            "the silent gateway expires on its own clock"
        );
        assert_eq!(
            st_at(&s, src, B),
            Some(DaemonState::Idle),
            "the fresh sibling is untouched by its neighbour's expiry"
        );
        sweep_presence_ttl(&mut s, src, ttl, ms(late + ttl.down_remove_ms), RUNS);
        assert!(st_at(&s, src, A).is_none(), "the Down instance is pruned");
        assert_eq!(st_at(&s, src, B), Some(DaemonState::Idle));
    }

    #[test]
    fn running_decay_is_instance_local() {
        let src = "openclaw";
        let ttl = PresenceTtl::DEFAULT;
        let mut s = SceneState::default();
        for id in [A, B] {
            apply_at(
                &mut s,
                src,
                id,
                DaemonPresenceUpdate::GatewayUp { pid: Some(7) },
                0,
            );
            apply_at(
                &mut s,
                src,
                id,
                DaemonPresenceUpdate::TurnStarted {
                    turn: TurnKey::Id("r".into()),
                },
                0,
            );
        }
        // B keeps working; A's end was dropped.
        let t = ttl.running_decay_ms;
        apply_at(
            &mut s,
            src,
            B,
            DaemonPresenceUpdate::TurnStarted {
                turn: TurnKey::Id("r2".into()),
            },
            t,
        );
        sweep_presence_ttl(&mut s, src, ttl, ms(t), RUNS);
        assert_eq!(
            st_at(&s, src, A),
            Some(DaemonState::Idle),
            "A's stranded turn decays on A's own clock"
        );
        assert_eq!(
            st_at(&s, src, B),
            Some(DaemonState::Running),
            "B is still genuinely running"
        );
    }

    #[test]
    fn removing_the_last_instance_leaves_no_husk_source_entry() {
        // A source level with ZERO instances would be a third state no consumer
        // models: `daemons()` flattens, `gateway_rollup`'s `None` means ABSENT, and
        // the floating tick gate's `.all()` is vacuously true on an empty set.
        let src = "openclaw";
        let ttl = PresenceTtl::DEFAULT;
        let mut s = SceneState::default();
        apply_at(&mut s, src, A, DaemonPresenceUpdate::SessionStarted, 0);
        apply_at(&mut s, src, A, DaemonPresenceUpdate::GatewayDown, 0);
        assert_eq!(s.daemons().count(), 1);
        sweep_presence_ttl(&mut s, src, ttl, ms(ttl.down_remove_ms), GONE);
        assert_eq!(s.daemons().count(), 0, "the instance is gone");
        assert!(
            s.daemon(src, &inst(A)).is_none() && st_at(&s, src, A).is_none(),
            "no husk source entry survives its last instance"
        );
        // Every accessor FLATTENS, so the serialized shape is the only place the
        // prune is observable — without this assertion, disabling it passes.
        assert_eq!(
            serde_json::to_string(&s.daemons).expect("the roster serializes"),
            "{}",
            "the emptied source level must be GONE, not an empty husk map"
        );
        apply_at(
            &mut s,
            src,
            B,
            DaemonPresenceUpdate::GatewayUp { pid: None },
            1,
        );
        assert_eq!(s.daemons().count(), 1, "a later gateway re-creates cleanly");
    }

    #[test]
    fn a_stranded_turn_expires_while_the_gateway_keeps_serving() {
        let src = "openclaw";
        let ttl = PresenceTtl::DEFAULT;
        let mut s = SceneState::default();
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::GatewayUp { pid: Some(7) },
            0,
        );
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::TurnStarted {
                turn: TurnKey::Id("stranded".into()),
            },
            0,
        );
        // The gateway stays chatty right up to the decay boundary, so the daemon-wide
        // `last_seen` is always fresh — only a per-TURN clock can expire the lease.
        let mut t = 0;
        while t < ttl.running_decay_ms {
            t += ttl.running_decay_ms / 4;
            apply_at(&mut s, src, A, DaemonPresenceUpdate::SessionStarted, t);
            sweep_presence_ttl(&mut s, src, ttl, ms(t), RUNS);
        }
        assert_eq!(
            st_at(&s, src, A),
            Some(DaemonState::Idle),
            "the stranded turn must expire on its own clock, not the daemon's"
        );
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::TurnStarted {
                turn: TurnKey::Id("live".into()),
            },
            t,
        );
        sweep_presence_ttl(&mut s, src, ttl, ms(t + ttl.running_decay_ms - 1), RUNS);
        assert_eq!(st_at(&s, src, A), Some(DaemonState::Running));
    }

    #[test]
    fn expiring_a_stranded_turn_never_heals_a_degraded_gateway() {
        let src = "openclaw";
        let ttl = PresenceTtl::DEFAULT;
        let mut s = SceneState::default();
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::GatewayUp { pid: Some(7) },
            0,
        );
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::TurnStarted {
                turn: TurnKey::Id("stranded".into()),
            },
            0,
        );
        apply_at(
            &mut s,
            src,
            A,
            DaemonPresenceUpdate::TurnFailed {
                turn: TurnKey::Id("other".into()),
            },
            1,
        );
        assert_eq!(st_at(&s, src, A), Some(DaemonState::Degraded));
        sweep_presence_ttl(&mut s, src, ttl, ms(ttl.running_decay_ms + 1), RUNS);
        assert_eq!(
            st_at(&s, src, A),
            Some(DaemonState::Degraded),
            "a lapsed turn lease must not silently heal a broken backend"
        );
    }

    #[test]
    fn source_wide_disconnect_walks_out_every_instance() {
        let src = "openclaw";
        let mut s = SceneState::default();
        for id in [A, B] {
            apply_at(
                &mut s,
                src,
                id,
                DaemonPresenceUpdate::GatewayUp { pid: None },
                0,
            );
        }
        apply_at(
            &mut s,
            "daemon2",
            A,
            DaemonPresenceUpdate::GatewayUp { pid: None },
            0,
        );
        mark_presence_down(&mut s, src, ms(5));
        assert_eq!(st_at(&s, src, A), Some(DaemonState::Down));
        assert_eq!(st_at(&s, src, B), Some(DaemonState::Down));
        assert_eq!(
            st_at(&s, "daemon2", A),
            Some(DaemonState::Idle),
            "a different source's daemon keeps running"
        );
    }
}
