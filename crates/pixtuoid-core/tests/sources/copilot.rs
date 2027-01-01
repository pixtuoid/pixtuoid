//! copilot's recorded runs: two refusals, the `-p` auto-deny, whose call then
//! ends, and Esc at an interactive prompt, which aborts the turn with no end for
//! the call, each one call that resolves its wait; a child whose request errs,
//! which its own failure ends, a background one, which outlives its dispatch,
//! and one whose first stop a hook blocks; the meter of a resume, a re-read and
//! a child; and a session's reasoning effort.

use std::collections::BTreeMap;
use std::path::PathBuf;

use pixtuoid_core::harness::{Drive, Driven, Reach, WireLine};
use pixtuoid_core::state::{ActivityState, CalledTool, ToolUse};

const SRC: &str = "copilot";

fn transcript(scenario: &str) -> PathBuf {
    pixtuoid_core::harness::transcript_in(SRC, &super::captures::scenario_dir(SRC, scenario))
        .unwrap_or_else(|found| panic!("one {SRC} transcript, found {found:?}"))
}

fn assert_the_refusal_resolves_its_wait(what: &str, d: &Driven) {
    d.assert_clean(what);
    assert!(
        d.reached().contains(&Reach::RequiresAction),
        "{what}: never waited"
    );
    let slots: Vec<_> = d.scene.agents.values().collect();
    let [slot] = slots[..] else {
        panic!("{what}: {} slots", slots.len());
    };
    assert!(
        matches!(slot.state, ActivityState::Idle),
        "{what}: the wait never resolved (the sprite hangs until the stale-wait timeout)"
    );
    assert_eq!(
        slot.tool_call_count, 1,
        "{what}: a refused call is one call"
    );
}

#[test]
fn the_recorded_auto_deny_resolves_its_wait() {
    let t = transcript("permission-hermetic");
    // Its shutdown would end the slot this reads.
    let lines = super::captures::fixture_lines(&t)
        .into_iter()
        .filter(|l| !l.as_str().contains(r#""type":"session.shutdown""#));
    let d = Drive::transcript_at("copilot", &t)
        .expect("copilot has a line decoder")
        .lines(lines);
    assert_the_refusal_resolves_its_wait("auto-deny", &d);
}

/// Esc at the TUI's prompt, recorded: the turn aborts and its call never
/// completes, and the wait still resolves.
#[test]
fn an_esc_at_the_prompt_resolves_its_wait() {
    let t = transcript("esc-refusal-hermetic");
    // Its shutdown would end the slot this reads.
    let lines: Vec<_> = super::captures::fixture_lines(&t)
        .into_iter()
        .filter(|l| !l.as_str().contains(r#""type":"session.shutdown""#))
        .collect();
    assert!(
        !lines
            .iter()
            .any(|l| l.as_str().contains(r#""type":"tool.execution_complete""#)),
        "the call completes here, so this recording proves nothing"
    );
    let d = Drive::transcript_at("copilot", &t)
        .expect("copilot has a line decoder")
        .registering()
        .lines(lines);
    assert_the_refusal_resolves_its_wait("Esc cancel", &d);
}

/// A child whose request errs, recorded: its own `subagent.failed` ends it, and
/// its parent stops delegating.
#[test]
fn a_failed_child_leaves_and_its_parent_stops_delegating() {
    let t = transcript("child-error-hermetic");
    // Its shutdown would end the parent this reads.
    let lines = super::captures::fixture_lines(&t)
        .into_iter()
        .filter(|l| !l.as_str().contains(r#""type":"session.shutdown""#));
    let d = Drive::transcript_at("copilot", &t)
        .expect("copilot has a line decoder")
        .registering()
        .lines(lines);
    d.assert_clean("child error");
    let child = d.linked_child().expect("the recording's child");
    assert!(d.reaches.contains(&(child.1, Reach::Delegating)));
    assert!(
        d.scene
            .agents
            .get(&child.0)
            .is_none_or(|s| s.exiting_at.is_some()),
        "the failed child stayed"
    );
    let parent = d.scene.agents.get(&child.1).expect("the parent's slot");
    assert!(
        !matches!(&parent.state, ActivityState::Running { item: Some(ToolUse { tool: CalledTool::Detail(d), .. }) } if d.is_task()),
        "the parent still delegates: {:?}",
        parent.state
    );
}

/// A background dispatch returns as its child starts, recorded: the child stays
/// until its own `subagent.completed`, and the child it runs sits under it.
#[test]
fn a_background_child_outlives_its_dispatch_and_parents_its_own_child() {
    let t = transcript("background-subagent-hermetic");
    let lines = super::captures::fixture_lines(&t);
    let nth = |kind: &str, n: usize| {
        let kind = format!(r#""type":"{kind}""#);
        (lines.iter().enumerate())
            .filter(|(_, l)| l.as_str().contains(&kind))
            .nth(n)
            .unwrap_or_else(|| panic!("no {kind} number {n}"))
            .0
    };
    let (nested, ends) = (nth("subagent.started", 1), nth("subagent.completed", 1));
    assert!(
        nth("tool.execution_complete", 0) < nested,
        "the dispatch blocks here, so this recording proves nothing"
    );
    let drive = |n: usize| {
        let d = Drive::transcript_at("copilot", &t)
            .expect("copilot has a line decoder")
            .registering()
            .lines(&lines[..n]);
        d.assert_clean("background subagent");
        d
    };
    let d = drive(nested + 1);
    let (child, _) = d.linked_child().expect("the recording's child");
    let stays = |d: &Driven| d.scene.agents[&child].exiting_at.is_none();
    assert!(stays(&d), "the child left while its own child started");
    assert!(
        d.scene.agents.values().any(|a| a.parent_id == Some(child)),
        "the child's own child is not under it"
    );
    assert!(stays(&drive(ends)), "the child left before its own end");
    assert!(
        !stays(&drive(ends + 1)),
        "its own end never ended the child"
    );
}

/// The child's second call is the one the seed's blocked stop brings. A
/// re-record whose block missed would hold one call, and the scenario would
/// test nothing.
#[test]
fn the_blocked_stop_is_recorded_as_a_second_call_of_the_child() {
    let lines = super::captures::fixture_lines(&transcript("subagent-stop-hook-hermetic"));
    let calls = (lines.iter())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l.as_str()).ok())
        .filter(|v| v["type"] == "tool.execution_start" && v["agentId"].is_string())
        .count();
    assert_eq!(calls, 2);
}

/// A recording's lines, and the fresh tokens of its `session.usage_record`s by
/// the child each names in its top-level `agentId`, `None` for the root.
fn usage_records(scenario: &str) -> (PathBuf, Vec<WireLine>, BTreeMap<Option<String>, u64>) {
    let t = transcript(scenario);
    let lines = super::captures::fixture_lines(&t);
    let mut by_agent = BTreeMap::new();
    for line in &lines {
        let v: serde_json::Value = serde_json::from_str(line.as_str()).expect("recorded JSON");
        if v["type"] != "session.usage_record" {
            continue;
        }
        let usage = &v["data"]["usage"];
        let count = |k: &str| usage[k].as_u64().expect("a recorded count");
        // 1.0.129 leaves it out of a call whose response reports no cached tokens.
        let cached = usage["cacheReadTokens"].as_u64().unwrap_or(0);
        let agent = v["agentId"].as_str().map(str::to_owned);
        *by_agent.entry(agent).or_default() +=
            count("inputTokens") - cached + count("outputTokens");
    }
    (t, lines, by_agent)
}

/// A resumed session's second `session.shutdown` totals both lifetimes, so the
/// meter is each call's own usage record.
#[test]
fn a_resumed_run_counts_each_call_once() {
    let (t, lines, records) = usage_records("resume-hermetic");
    let shutdowns = (lines.iter())
        .filter(|l| l.as_str().contains(r#""type":"session.shutdown""#))
        .count();
    let expected: u64 = records.values().sum();
    assert!(
        shutdowns > 1 && expected > 0,
        "no resumed lifetime or no usage record here, so this recording proves nothing"
    );
    let d = Drive::transcript_at("copilot", &t)
        .expect("copilot has a line decoder")
        .registering()
        .lines(lines);
    d.assert_clean("resume");
    let meter: u64 = d.scene.agents.values().map(|a| a.tokens_used).sum();
    assert_eq!(meter, expected);
}

/// A re-read from the top (`walk_jsonl`'s truncation reset) of a live, resumed
/// session counts no usage record twice, its earlier lifetime's included.
#[test]
fn a_rewinds_re_read_counts_no_call_twice() {
    let (t, lines, records) = usage_records("resume-hermetic");
    let last_end = (lines.iter())
        .rposition(|l| l.as_str().contains(r#""type":"session.shutdown""#))
        .expect("a recorded shutdown");
    let live = &lines[..last_end];
    let d = Drive::transcript_at("copilot", &t)
        .expect("copilot has a line decoder")
        .registering()
        .lines(live.iter().chain(live));
    let meter: u64 = d.scene.agents.values().map(|a| a.tokens_used).sum();
    assert_eq!(meter, records.values().sum::<u64>());
}

/// A child's usage records name it, so its spend, its model and its effort land
/// on its own slot.
#[test]
fn a_childs_usage_is_its_own() {
    let (t, lines, records) = usage_records("subagent-hermetic");
    assert!(
        records.len() > 1,
        "no child usage record here, so this recording proves nothing"
    );
    let d = Drive::transcript_at("copilot", &t)
        .expect("copilot has a line decoder")
        .registering()
        .lines(lines);
    d.assert_clean("subagent");
    let meters: BTreeMap<Option<String>, u64> = (d.scene.agents.values())
        .map(|a| (a.parent_id.map(|_| a.session_id.to_string()), a.tokens_used))
        .collect();
    assert_eq!(meters, records);
    let child = (d.scene.agents.values())
        .find(|a| a.parent_id.is_some())
        .expect("the recording's child");
    assert_eq!(child.model.as_deref(), Some("gpt-4.1"));
    assert_eq!(child.effort.as_ref().map(|e| &*e.value), Some("low"));
}

/// A session run at a reasoning effort shows the level its turn asked for.
#[test]
fn a_sessions_effort_reaches_its_slot() {
    let asked = (pixtuoid_core::harness::hermetic::profile(SRC))
        .and_then(|p| p.scenario("effort"))
        .expect("copilot's effort scenario")
        .turn
        .args
        .windows(2)
        .find_map(|w| (w[0] == "--reasoning-effort").then_some(w[1]))
        .expect("the level its turn asks for");
    let t = transcript("effort-hermetic");
    let d = Drive::transcript_at("copilot", &t)
        .expect("copilot has a line decoder")
        .lines(super::captures::fixture_lines(&t));
    d.assert_clean("effort");
    let slots: Vec<_> = d.scene.agents.values().collect();
    let [slot] = slots[..] else {
        panic!("{} slots", slots.len());
    };
    assert_eq!(slot.effort.as_ref().map(|e| &*e.value), Some(asked));
}
