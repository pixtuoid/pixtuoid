//! opencode's recorded runs whose behavior is its own: a DELEGATING one from a
//! `subagent` call, and one whose model repeats a call's id. Conformance skips the
//! first (`OUTSIDE_CONFORMANCE`): the child is its own session, two sprites, which
//! the conformance harness's one-AgentId rule cannot hold (the same reason
//! `grok.rs` exists).

use pixtuoid_core::harness::{Drive, Driven, HOOK_PAYLOADS};
use pixtuoid_core::source::AgentEvent;

fn hooks(scenario: &str) -> Driven {
    let d = Drive::hooks().lines(super::captures::fixture_lines(
        &super::captures::scenario_dir("opencode", scenario).join(HOOK_PAYLOADS),
    ));
    d.assert_clean(scenario);
    d
}

#[test]
fn the_child_registers_under_its_parent() {
    let d = hooks("subagent-hermetic");
    let root = d.root().expect("the root's first start registers it");
    let (child, linked) = d.linked_child().expect("the recording's child session");
    assert_eq!(linked, root, "the child names the root as its parent");
    assert_eq!(
        d.scene
            .agents
            .get(&child)
            .expect("the child's first start registers it")
            .parent_id,
        Some(root)
    );
}

/// `just hermetic-bump` accepts re-recorded snapshots as they come, so this test
/// alone stops a bump whose message ids no longer tell the two calls apart.
#[test]
fn a_call_id_repeated_in_a_later_message_is_a_call_of_its_own() {
    let d = hooks("repeated-id-hermetic");
    let started: Vec<_> = (d.events.iter())
        .filter_map(|e| match e {
            AgentEvent::ToolUseStart { tool_use_id, .. } => tool_use_id.as_deref(),
            _ => None,
        })
        .collect();
    assert_eq!(started, ["read:0", "read:0"]);
    let root = d.root().expect("the first start registers it");
    assert_eq!(d.scene.agents[&root].tool_call_count, 2);
}
