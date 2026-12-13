//! grok's DELEGATING runs, recorded from its spawn tool, blocking and in the
//! background. Conformance skips them (`OUTSIDE_CONFORMANCE`): a child is its own
//! grok session — two sprites, which the conformance harness's one-AgentId rule
//! cannot hold (the same reason `cursor.rs` exists).
//!
//! The hook wire carries them whole: the parent's `subagent_start` names the
//! child, and the child's own `session_end` ends it. A transcript decodes to
//! nothing, so it is no lane of its own.

use std::time::{Duration, SystemTime};

use pixtuoid_core::AgentId;
use pixtuoid_core::harness::HOOK_PAYLOADS;
use pixtuoid_core::harness::{Drive, Fold, WireLine};
use pixtuoid_core::source::{AgentEvent, ToolDetail};
use pixtuoid_core::state::ActivityState;
use serde_json::Value;

use super::captures::{fixture_lines, sources_root};

/// `scenario`'s recorded hook payloads, raw and parsed.
fn hooks(scenario: &str) -> (Vec<WireLine>, Vec<Value>) {
    let lines = fixture_lines(
        &sources_root()
            .join("grok/fixtures")
            .join(scenario)
            .join(HOOK_PAYLOADS),
    );
    let wire = (lines.iter())
        .map(|l| serde_json::from_str(l.as_str()).expect("valid json"))
        .collect();
    (lines, wire)
}

fn grok(id: &Value) -> AgentId {
    AgentId::from_parts("grok", id.as_str().expect("an id"))
}

/// The parent's session and the child its `subagent_start` names.
fn sessions(wire: &[Value]) -> (AgentId, AgentId) {
    let start = (wire.iter())
        .find(|v| v["hookEventName"] == "subagent_start")
        .expect("the parent spawns the child");
    (grok(&start["sessionId"]), grok(&start["subagentId"]))
}

/// Where `by` first sends `event`.
fn sent(wire: &[Value], event: &str, by: AgentId) -> Option<usize> {
    (wire.iter()).position(|v| v["hookEventName"] == event && grok(&v["sessionId"]) == by)
}

fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)
}

#[test]
fn a_blocking_spawn_is_the_parents_task_and_registers_the_child_under_it() {
    let (lines, wire) = hooks("subagent-hermetic");
    let (parent, child) = sessions(&wire);
    let d = Drive::hooks().lines(&lines);
    d.assert_clean("grok delegation hooks");
    // Asserted on the EVENT rather than on the final slot: the parent's final
    // state is Idle because the turn completed.
    let delegator = d.events.iter().find_map(|e| match e {
        AgentEvent::ToolUseStart {
            agent_id,
            detail: Some(ToolDetail::Task),
            ..
        } => Some(*agent_id),
        _ => None,
    });
    assert_eq!(
        delegator,
        Some(parent),
        "the spawn's Task must belong to the parent, not the child"
    );
    let slot = (d.scene.agents.get(&child)).expect("subagent_start registers the child");
    assert_eq!(slot.parent_id, Some(parent), "child links to its parent");
}

#[test]
fn a_child_outlives_its_first_stop_gate_and_leaves_on_its_own_session_end() {
    let (lines, wire) = hooks("subagent-stop-hook-hermetic");
    let (parent, child) = sessions(&wire);
    let child_sends = |event: &'static str| {
        (wire.iter().enumerate())
            .filter(move |(_, v)| v["hookEventName"] == event && grok(&v["sessionId"]) == child)
            .map(|(at, _)| at)
    };
    let second_round = child_sends("pre_tool_use")
        .nth(1)
        .expect("the seed's blocked stop sends the child into a second round");
    let end = (child_sends("session_end").next()).expect("the child's session ends");
    let (hooks, mut fold) = (Drive::hooks(), Fold::default());
    fold.feed(&hooks, &lines[..=second_round], t0());
    let working = fold.driven();
    working.assert_clean("grok stop-hook hooks");
    let slot = (working.scene.agents.get(&child)).expect("subagent_start registers the child");
    assert!(
        slot.exiting_at.is_none() && matches!(slot.state, ActivityState::Running { item: Some(_) }),
        "the child must still be Running, not exiting, at its second round's read_file"
    );

    fold.feed(&hooks, &lines[second_round + 1..=end], t0());
    let d = fold.finish();
    assert!(
        d.scene.agents[&child].exiting_at.is_some(),
        "the child's own session_end must end it"
    );
    assert!(
        d.scene.agents[&parent].exiting_at.is_none(),
        "the parent's turn goes on past its child's end"
    );
}

/// The parent's spawn returns and its turn ends while its background child
/// works: neither is the child's end, and its own `session_end` is.
#[test]
fn a_background_child_outlives_its_parents_turn_and_leaves_on_its_own_end() {
    let (lines, wire) = hooks("background-subagent-hermetic");
    let (parent, child) = sessions(&wire);
    let parent_stop = sent(&wire, "stop", parent).expect("the parent's turn ends");
    let child_end = sent(&wire, "session_end", child).expect("the child's session ends");
    assert!(
        parent_stop < child_end,
        "the recording must end the parent's turn while the child works"
    );
    let (drive, mut fold) = (Drive::hooks(), Fold::default());
    fold.feed(&drive, &lines[..=parent_stop], t0());
    let at_stop = fold.driven();
    at_stop.assert_clean("grok background hooks");
    let slot = (at_stop.scene.agents.get(&child)).expect("the working child registers");
    assert_eq!(slot.parent_id, Some(parent), "under its parent");
    assert!(
        slot.exiting_at.is_none(),
        "the parent's turn end walked out a child still working"
    );
    let idle = (wire.iter())
        .position(|v| v["notificationType"] == "idle_prompt")
        .expect("the parent idles past the minute its child's reply is held");
    assert!(parent_stop < idle && idle < child_end);
    fold.feed(&drive, &lines[parent_stop + 1..=idle], t0());
    assert!(
        fold.driven().scene.agents[&child].exiting_at.is_none(),
        "the parent's idle settle walked out a child still working"
    );
    fold.feed(&drive, &lines[idle + 1..=child_end], t0());
    assert!(
        fold.driven().scene.agents[&child].exiting_at.is_some(),
        "the child's own end ends it"
    );
}
