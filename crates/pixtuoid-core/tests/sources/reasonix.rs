//! reasonix's DELEGATING runs, recorded by the hermetic tier: a dispatch
//! (`spawn_agents`, or a skill tool such as `explore`) fires no event at its
//! child's start or end, and its child's hooks carry a session id of its own,
//! so each run is two sprites and cannot sit under the conformance one-AgentId
//! rule.

use std::time::{Duration, SystemTime};

use pixtuoid_core::AgentId;
use pixtuoid_core::harness::{Drive, Fold, HOOK_PAYLOADS};
use pixtuoid_core::state::reducer::STALE_TOOL_TIMEOUT;
use serde_json::Value;

/// Each recorded delegating scenario, by fixture dir, and its dispatch tool.
const DELEGATIONS: &[(&str, &str)] = &[
    ("subagent-hermetic", "spawn_agents"),
    ("explore-hermetic", "explore"),
    ("run-skill-hermetic", "run_skill"),
    ("read-only-skill-hermetic", "read_only_skill"),
];

#[test]
fn a_dispatchs_child_registers_under_it_and_its_return_walks_the_child_out() {
    for (scenario, tool) in DELEGATIONS {
        let mut lines = super::captures::fixture_lines(
            &super::captures::scenario_dir("reasonix", scenario).join(HOOK_PAYLOADS),
        );
        let payloads: Vec<Value> = lines
            .iter()
            .map(|l| serde_json::from_str(l.as_str()).expect("a captured payload is JSON"))
            .collect();
        let dispatcher = payloads
            .iter()
            .find(|v| v["event"] == "PreToolUse" && v["toolName"] == *tool)
            .and_then(|v| v["sessionId"].as_str())
            .map(|s| AgentId::from_parts("reasonix", s))
            .unwrap_or_else(|| panic!("{scenario}: no {tool} dispatch"));
        // Up to the call's return, before the turn's own end could end the
        // child instead.
        lines.truncate(
            payloads
                .iter()
                .position(|v| v["event"] == "Stop")
                .expect("the turn ends"),
        );
        let d = Drive::hooks().lines(lines);
        d.assert_clean(scenario);
        let (child, parent) = d.linked_child().expect("the recording's child session");
        assert_eq!(parent, dispatcher, "{scenario}: the child's parent");
        assert!(
            d.scene
                .agents
                .get(&child)
                .is_none_or(|s| s.exiting_at.is_some()),
            "{scenario}: the call returned and its child stayed"
        );
    }
}

/// A subagent's calls keep its dispatch fresh, so one never heard buys it no
/// longer than any other call.
#[test]
fn only_a_subagents_calls_hold_its_dispatch_past_the_tool_timeout() {
    let lines = super::captures::fixture_lines(
        &super::captures::scenario_dir("reasonix", "subagent-hermetic").join(HOOK_PAYLOADS),
    );
    let pre_use = |of_child: bool| {
        lines
            .iter()
            .position(|l| {
                let v: Value = serde_json::from_str(l.as_str()).expect("JSON");
                let session = v["sessionId"].as_str().expect("a session");
                v["event"] == "PreToolUse" && session.contains(":subagent:") == of_child
            })
            .expect("the recording holds the call")
    };
    let (dispatch, childs) = (pre_use(false), pre_use(true));
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let second = Duration::from_secs(1);
    let stale = t0 + STALE_TOOL_TIMEOUT;
    for heard in [false, true] {
        let (hooks, mut fold) = (Drive::hooks(), Fold::default());
        fold.feed(&hooks, &lines[..=dispatch], t0);
        let root = fold.driven().root().expect("the session registers");
        let called = stale - Duration::from_secs(60);
        fold.sweep_through(t0, called);
        if heard {
            fold.feed(&hooks, &lines[childs..=childs], called);
        }
        fold.sweep_through(called, stale - second);
        assert!(fold.driven().scene.agents[&root].exiting_at.is_none());
        fold.sweep_through(stale - second, stale + second);
        assert_eq!(
            fold.driven().scene.agents[&root].exiting_at.is_none(),
            heard,
            "the subagent heard: {heard}"
        );
    }
}
