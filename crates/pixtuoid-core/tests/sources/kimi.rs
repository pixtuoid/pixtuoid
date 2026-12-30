//! kimi's delegating runs, blocking and in the background, and its turn ends,
//! each of which registers its session. Conformance skips the delegating ones
//! (`OUTSIDE_CONFORMANCE`): a child is a sprite of its own beside its session's,
//! which the conformance harness's one-AgentId rule cannot hold.

use std::time::{Duration, SystemTime};

use pixtuoid_core::AgentId;
use pixtuoid_core::harness::{Drive, Fold, HOOK_PAYLOADS, WireLine};
use pixtuoid_core::source::kimi::SOURCE_NAME;
use pixtuoid_core::state::{ActivityState, AgentSlot};
use serde_json::Value;

use super::captures::{fixture_lines, scenario_dir};

/// What the strip leaves of the main agent's `agent_id`, which decodes as none.
const MAIN: &str = "";

/// A recorded run, a delegating one's child being `agent-0`.
struct Run {
    lines: Vec<WireLine>,
    wire: Vec<Value>,
}

impl Run {
    fn recorded(scenario: &str) -> Self {
        let lines = fixture_lines(&scenario_dir(SOURCE_NAME, scenario).join(HOOK_PAYLOADS));
        let wire = (lines.iter())
            .map(|l| serde_json::from_str(l.as_str()).expect("valid json"))
            .collect();
        Self { lines, wire }
    }

    /// Where `agent` first sends `event`.
    fn at(&self, agent: &str, event: &str) -> usize {
        (self.wire.iter())
            .position(|v| v["hook_event_name"] == event && v["agent_id"] == agent)
            .unwrap_or_else(|| panic!("{agent:?} records no {event}"))
    }

    fn session(&self) -> &str {
        self.wire[0]["session_id"].as_str().expect("a session")
    }

    fn root(&self) -> AgentId {
        AgentId::from_parts(SOURCE_NAME, self.session())
    }

    fn child(&self) -> AgentId {
        AgentId::from_parts(SOURCE_NAME, &format!("{}/agent-0", self.session()))
    }
}

fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)
}

/// `agent`'s slot once `fold` has read `lines`.
fn fed<'f>(fold: &'f mut Fold, lines: &[WireLine], agent: AgentId) -> Option<&'f AgentSlot> {
    fold.feed(&Drive::hooks(), lines, t0());
    fold.driven().assert_clean("kimi hooks");
    fold.driven().scene.agents.get(&agent)
}

#[test]
fn a_subagent_works_and_leaves_as_a_sprite_of_its_own() {
    let run = Run::recorded("subagent-hermetic");
    let (read, stop) = (run.at("agent-0", "PreToolUse"), run.at("agent-0", "Stop"));
    let returned = run.at(MAIN, "PostToolUse");
    assert!(stop < returned, "premise: the dispatch is still in flight");
    let mut fold = Fold::default();
    let child = fed(&mut fold, &run.lines[..=read], run.child()).expect("it registers");
    assert_eq!(child.parent_id, Some(run.root()));
    assert!(matches!(
        child.state,
        ActivityState::Running { item: Some(_) }
    ));
    let child = fed(&mut fold, &run.lines[read + 1..=stop], run.child()).expect("it walks out");
    assert!(child.exiting_at.is_some(), "its own turn's end ends it");
    assert_eq!(fold.driven().scene.agents[&run.root()].exiting_at, None);
}

#[test]
fn a_background_subagent_outlives_the_turn_that_dispatched_it() {
    let run = Run::recorded("background-subagent-hermetic");
    let stop = run.at("agent-0", "Stop");
    assert!(run.at(MAIN, "Stop") < stop, "premise");
    let mut fold = Fold::default();
    let child = fed(&mut fold, &run.lines[..stop], run.child()).expect("it registers");
    assert_eq!(child.exiting_at, None, "the child still works");
    let child = fed(&mut fold, &run.lines[stop..=stop], run.child()).expect("it walks out");
    assert!(child.exiting_at.is_some());
}

/// An office opened while a subagent works hears of it on a tool call, which
/// starts no session.
#[test]
fn a_subagent_first_heard_mid_turn_joins_its_session() {
    let run = Run::recorded("subagent-hermetic");
    let read = run.at("agent-0", "PreToolUse");
    let mut fold = Fold::default();
    let child = fed(&mut fold, &run.lines[read..=read], run.child()).expect("it registers");
    assert_eq!(child.parent_id, Some(run.root()));
}

/// `Agent`'s `resume` takes the "ID of an existing Agent to resume"
/// (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.12.0/docs/en/reference/tools.md?plain=1#L105>).
/// No recording holds one, so the subagent's first start stands in for its next.
#[test]
fn a_resumed_subagent_comes_back() {
    let run = Run::recorded("subagent-hermetic");
    let (start, stop) = (run.at("agent-0", "TurnStarted"), run.at("agent-0", "Stop"));
    let mut fold = Fold::default();
    let child = fed(&mut fold, &run.lines[..=stop], run.child()).expect("it walks out");
    assert!(child.exiting_at.is_some(), "premise");
    let child = fed(&mut fold, &run.lines[start..=start], run.child()).expect("it returns");
    assert_eq!(child.exiting_at, None);
}

/// Kimi fires `TurnStarted` and goes on
/// (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.12.0/packages/agent-core-v2/src/features/externalHooks/agent/agentExternalHooksService.ts#L437-L446>),
/// so its turn's end can land first (#242).
#[test]
fn a_subagent_whose_end_lands_before_its_start_stays_away() {
    let run = Run::recorded("subagent-hermetic");
    let (start, stop) = (run.at("agent-0", "TurnStarted"), run.at("agent-0", "Stop"));
    let mut fold = Fold::default();
    fed(&mut fold, &run.lines[..start], run.root()).expect("premise: its root lives");
    assert!(fed(&mut fold, &run.lines[stop..=stop], run.child()).is_none());
    assert!(fed(&mut fold, &run.lines[start..=start], run.child()).is_none());
}

/// An office opened during a turn that calls no more tools.
#[test]
fn a_turn_end_alone_registers_its_session() {
    for (scenario, event) in [
        ("permission-hermetic", "Stop"),
        ("model-error-hermetic", "StopFailure"),
        ("cancel-hermetic", "Interrupt"),
    ] {
        let run = Run::recorded(scenario);
        let end = run.at(MAIN, event);
        let mut fold = Fold::default();
        let session = fed(&mut fold, &run.lines[end..=end], run.root());
        assert!(session.is_some(), "{event}");
    }
}
