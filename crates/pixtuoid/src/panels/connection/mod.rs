//! The Sources panel: a modal listing every agent CLI with its connection
//! state (bound / unbound) and its live activity. This module is the PURE model
//! — no ratatui. The painter lives in `panels::widgets::connection`.
//!
//! Rows are the UNION of install targets and registry sources, keyed on the
//! source id (`SourceDescriptor.name`, joined to an install target via
//! `Target.core_source` — NOT `Target.name`, which differs for Claude). A row's
//! `state` is driven by the live connected-set (the persisted per-source intent),
//! NOT by whether hooks happen to be installed.

use std::time::{Duration, SystemTime};

use pixtuoid_core::source::manager::SourceDeath;
use pixtuoid_core::state::SceneState;

// Re-exported so this module, the painter and the harness keep their
// `connection::…` paths; the model itself lives in `crate::sources`.
pub(crate) use crate::sources::{ConnState, ConnectionRow, Health, build_rows, placeholder_rows};

/// WHAT is live for one row — a TYPED split, because the two source classes have
/// nothing to count in common. An `Agent` source's liveness is its `AgentSlot`s; a
/// `Daemon`'s is its entries in `SceneState::daemons`, and it never creates a slot
/// at all — so the absent capability is typed here rather than stubbed with a zero.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveFacet {
    Agents {
        agents: usize,
        last_event_age: Option<Duration>,
    },
    /// A `Daemon` source: its running instances, or `None` when none is present
    /// (the panel's `no gateway seen` cell).
    ///
    /// ATOMIC on purpose: a separate `instances: usize` + `state: Option<_>` pair
    /// admitted `{0, Some(_)}` and `{N, None}`, neither of which `live_for` can
    /// produce, and forced the painter to invent a state (`state.unwrap_or(Idle)`).
    Daemon(Option<DaemonRollup>),
}

/// N ≥ 1 running instances of a daemon source and the state they roll up to.
///
/// `NonZeroUsize` is what makes "present" and "how many" the same fact: the
/// `no gateway seen` case is `Daemon(None)`, so a zero count is unrepresentable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DaemonRollup {
    pub instances: std::num::NonZeroUsize,
    /// Their worst-of state via the shared `tally::gateway_rollup` — the same
    /// worst-of the footer's `⬢gw` chip and the wall board read.
    pub state: pixtuoid_core::state::DaemonState,
}

impl Default for LiveFacet {
    fn default() -> Self {
        LiveFacet::Agents {
            agents: 0,
            last_event_age: None,
        }
    }
}

/// Live-connection facet, derived per frame from the scene snapshot and the
/// change in flight.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveInfo {
    pub facet: LiveFacet,
    /// The source's transport exited. The `HookRouter`'s shared-socket death is
    /// attributed in the FOOTER under `hook-router`, deliberately not on any row:
    /// one router death would otherwise falsely mark every healthy transcript
    /// watcher dead.
    pub dead: bool,
    /// The change of the source a panel job runs off the loop.
    pub in_flight: Option<SourceOp>,
}

/// The Sources panel's per-tick render frame, `RenderFrames::connection`: one
/// snapshot the painter reads.
#[derive(Debug, Clone, Default)]
pub struct ConnectionFrame {
    pub open: bool,
    pub rows: Vec<(ConnectionRow, LiveInfo)>,
    pub selected: usize,
    pub confirm: Option<usize>,
    pub result: Option<String>,
    pub socket_line: String,
}

/// Only `open` flips on close, so the cached rows + selection survive
/// close/reopen.
#[derive(Debug, Default)]
pub(crate) struct ConnectionUi {
    pub open: bool,
    /// Index into the registry-stable `rows` — a plain `usize` is sound precisely
    /// because the row set doesn't churn frame-to-frame (unlike the dashboard,
    /// which is AgentId-keyed).
    pub selected: usize,
    /// Cached CONNECTION facet — rebuilt off the loop on open and after each
    /// change, NEVER per frame. The LIVE facet is recomputed per frame instead.
    pub rows: Vec<ConnectionRow>,
    /// `Some(row_idx)` ⇒ a disconnect is armed on that row, awaiting
    /// [`keys::CONFIRM`](crate::panels::keys::CONFIRM) or
    /// [`keys::DECLINE`](crate::panels::keys::DECLINE).
    pub confirm: Option<usize>,
    pub last_result: Option<String>,
}

/// `now` is the frame's clock (not `SystemTime::now()`) so the age is
/// deterministic and honors the paused-clock path.
pub(crate) fn live_for(
    now: SystemTime,
    source_id: &str,
    scene: &SceneState,
    deaths: &[SourceDeath],
) -> LiveInfo {
    let dead = crate::sources::died(source_id, deaths);
    // Registry-driven, so a second daemon source inherits this the day its row
    // lands — no name match here.
    let is_daemon =
        pixtuoid_core::source::registry::descriptor_for(source_id).is_some_and(|d| d.is_daemon());
    if is_daemon {
        // ONE walk, so the count and the rollup cannot disagree.
        let mine: Vec<_> = scene
            .daemons()
            .filter(|(s, _, _)| *s == source_id)
            .map(|(_, _, p)| p)
            .collect();
        let rollup = std::num::NonZeroUsize::new(mine.len())
            .zip(pixtuoid_scene::tally::gateway_rollup(mine.into_iter()))
            .map(|(instances, state)| DaemonRollup { instances, state });
        return LiveInfo {
            facet: LiveFacet::Daemon(rollup),
            dead,
            in_flight: None,
        };
    }
    let mut agents = 0usize;
    let mut max_evt: Option<SystemTime> = None;
    for slot in scene.agents.values() {
        if slot.source.as_ref() == source_id {
            agents += 1;
            max_evt = Some(max_evt.map_or(slot.last_event_at, |m: SystemTime| {
                m.max(slot.last_event_at)
            }));
        }
    }
    LiveInfo {
        facet: LiveFacet::Agents {
            agents,
            last_event_age: max_evt.map(|t| now.duration_since(t).unwrap_or_default()),
        },
        dead,
        in_flight: None,
    }
}

/// Each row's [`live_for`], marked where `job` changes its source.
pub(crate) fn live_view(
    now: SystemTime,
    rows: &[ConnectionRow],
    scene: &SceneState,
    deaths: &[SourceDeath],
    job: Option<&super::PanelJob>,
) -> Vec<(ConnectionRow, LiveInfo)> {
    rows.iter()
        .map(|r| {
            let live = LiveInfo {
                in_flight: job.and_then(|j| j.op_for(r.source_id)),
                ..live_for(now, r.source_id, scene, deaths)
            };
            (r.clone(), live)
        })
        .collect()
}

pub(crate) fn move_selection(rows: &[ConnectionRow], sel: usize, delta: i32) -> usize {
    (sel as i32 + delta).clamp(0, rows.len() as i32 - 1) as usize
}

pub(crate) fn no_action_hint(row: &ConnectionRow) -> String {
    match row.state {
        ConnState::NoCli { .. } => pixtuoid_core::remote::not_detected(row.display_name),
        _ => pixtuoid_core::remote::nothing_to_do(row.display_name),
    }
}

/// A source's connect or disconnect: the one a panel line reports, and the
/// one a row shows in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceOp {
    Connect,
    Disconnect,
}

impl SourceOp {
    /// The operation a change to `on` is.
    pub(crate) fn of(on: bool) -> Self {
        if on { Self::Connect } else { Self::Disconnect }
    }

    /// How the panel words it while it runs.
    pub(crate) fn progress_word(self) -> &'static str {
        match self {
            Self::Connect => "connecting",
            Self::Disconnect => "disconnecting",
        }
    }
}

/// THE Sources-panel failure line, `{display_name}: {what failed} — {reason}`.
///
/// Every site that words a failed bind/unbind rides this — the panel's own
/// [`PanelJob::Change`](crate::panels::PanelJob::Change), whichever key started
/// it, and the onboarding apply's surfacing, which routes its failures onto this
/// very panel — so a retry on the row reads the sentence the failure first gave.
pub(crate) fn format_failure(op: SourceOp, display_name: &str, reason: &str) -> String {
    let what = match op {
        SourceOp::Connect => "connect failed",
        SourceOp::Disconnect => "disconnect failed",
    };
    format!("{display_name}: {what} \u{2014} {reason}")
}

#[cfg(test)]
mod tests;
