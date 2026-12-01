//! The Codex subagent lifecycle, recorded hermetically (the codex profile's
//! Subagent scenarios): the root's `spawn_agent` starts a child, the child's own
//! hooks name it in `agent_id`, and its own rollout's turn end ends it, a
//! `SubagentStop` a hook can veto ending nothing. Its rollout is flat, so the
//! hooks and the rollout head's `parent_thread_id` carry the parent link. The
//! hooks carry no item, only the calls each one has pending.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use pixtuoid_core::AgentId;
use pixtuoid_core::harness::{Drive, Driven, Fold, HOOK_PAYLOADS};
use pixtuoid_core::source::AgentEvent;
use serde_json::Value;

const SRC: &str = "codex";
const SUBAGENT: &str = "subagent-hermetic";
pub(super) const STOP_HOOK: &str = "subagent-stop-hook-hermetic";

pub(super) fn capture(scenario: &str) -> PathBuf {
    pixtuoid_core::harness::fixtures_dir(&super::captures::sources_root(), SRC).join(scenario)
}

fn hooks_of(scenario: &str) -> Vec<String> {
    super::captures::fixture_lines(&capture(scenario).join(HOOK_PAYLOADS))
}

fn hook_lines() -> Vec<String> {
    hooks_of(SUBAGENT)
}

/// The scenario's child rollout, the one whose head names a parent, and its
/// lines.
pub(super) fn child_rollout(scenario: &str) -> (PathBuf, Vec<String>) {
    pixtuoid_core::harness::transcripts_in(SRC, &capture(scenario))
        .into_iter()
        .map(|t| (super::captures::fixture_lines(&t), t))
        .find(|(lines, _)| parsed(&lines[0])["payload"]["parent_thread_id"].is_string())
        .map(|(lines, t)| (t, lines))
        .expect("the child's rollout")
}

fn rollout_drive(rollout: &std::path::Path) -> Drive {
    Drive::transcript_at(SRC, rollout)
        .expect("codex has a line decoder")
        .seeded()
}

fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)
}

fn parsed(line: &str) -> Value {
    serde_json::from_str(line).expect("valid json")
}

/// The root and the child the capture's SubagentStart names.
fn ids() -> (AgentId, AgentId) {
    let start = hook_lines()
        .iter()
        .map(|l| parsed(l))
        .find(|v| v["hook_event_name"] == "SubagentStart")
        .expect("a SubagentStart");
    let id = |key: &str| AgentId::from_parts(SRC, start[key].as_str().expect("an id"));
    (id("session_id"), id("agent_id"))
}

/// Whether the root (`by_child: false`) or the child fired `v`, a hook line.
fn fired(v: &Value, event: &str, by_child: bool) -> bool {
    v["hook_event_name"] == event
        && v["agent_id"].as_str().is_some_and(|a| !a.is_empty()) == by_child
}

/// The line of `event` the root (`by_child: false`) or the child fired.
fn line_of(lines: &[String], event: &str, by_child: bool) -> usize {
    lines
        .iter()
        .position(|l| fired(&parsed(l), event, by_child))
        .unwrap_or_else(|| panic!("a {event} line"))
}

fn drive(lines: &[String]) -> Driven {
    let d = Drive::hooks().lines(lines);
    d.assert_clean("codex subagent hooks");
    d
}

fn live(d: &Driven, id: AgentId) -> bool {
    d.scene
        .agents
        .get(&id)
        .is_some_and(|s| s.exiting_at.is_none())
}

#[test]
fn a_codex_child_works_under_its_root_and_its_turn_end_ends_it_alone() {
    let (parent, child) = ids();
    let lines = hook_lines();
    // Short of the root's own end, which the capture closes with.
    let hooks = &lines[..line_of(&lines, "SessionEnd", false)];
    let d = drive(hooks);

    let pending = |id: AgentId| -> Vec<&str> {
        d.events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ToolUsePending {
                    agent_id,
                    tool_name,
                    ..
                } if *agent_id == id => tool_name.as_deref(),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        pending(parent),
        ["spawn_agent"],
        "the root's one call is its spawn"
    );
    assert_eq!(pending(child).len(), 1, "the child's shell call is its own");
    assert!(
        !d.events
            .iter()
            .any(|e| matches!(e, AgentEvent::ToolUseStart { .. })),
        "the rollout owns the items"
    );
    assert!(
        d.events
            .iter()
            .any(|e| matches!(e, AgentEvent::SessionStart {
            agent_id, parent_id: Some(p), .. } if *agent_id == child && *p == parent)),
        "the child starts under its root"
    );
    assert!(live(&d, child), "its SubagentStop ended the child");

    let (rollout, child_lines) = child_rollout(SUBAGENT);
    let mut fold = Fold::default();
    fold.feed(&Drive::hooks(), hooks, t0());
    fold.feed(&rollout_drive(&rollout), &child_lines, t0());
    let d = fold.finish();
    d.assert_clean("codex subagent hooks and child rollout");
    assert!(
        d.scene.agents[&child].exiting_at.is_some(),
        "its rollout's turn end left the child working"
    );
    assert!(live(&d, parent), "the child's end took its root");
}

/// The seed's SubagentStop hook blocks the child's first stop: its turn goes
/// on with no new start, and its rollout writes the turn's end only once its
/// next stop goes through.
#[test]
fn a_child_outlives_its_blocked_subagent_stop_and_leaves_on_its_turn_end() {
    let lines = hooks_of(STOP_HOOK);
    let wire: Vec<Value> = lines.iter().map(|l| parsed(l)).collect();
    let by_child = |event: &'static str| {
        let at = wire.iter().enumerate();
        at.filter(move |(_, v)| fired(v, event, true))
            .map(|(at, _)| at)
    };
    let child = AgentId::from_parts(
        SRC,
        by_child("SubagentStart")
            .next()
            .and_then(|at| wire[at]["agent_id"].as_str())
            .expect("the root spawns the child"),
    );
    let blocked = by_child("SubagentStop").next().expect("the child stops");
    let second_round = by_child("PreToolUse")
        .find(|&at| at > blocked)
        .expect("the seed's blocked stop sends the child into a second round");
    let last_stop = by_child("SubagentStop")
        .next_back()
        .filter(|&at| at > second_round)
        .expect("its round ends in a stop that goes through");

    let (hooks, mut fold) = (Drive::hooks(), Fold::default());
    fold.feed(&hooks, &lines[..=second_round], t0());
    assert!(
        live(fold.driven(), child),
        "the blocked stop ended the child"
    );
    fold.feed(&hooks, &lines[second_round + 1..=last_stop], t0());
    assert!(
        live(fold.driven(), child),
        "its last stop ended it ahead of its turn's end"
    );

    let (rollout, child_lines) = child_rollout(STOP_HOOK);
    fold.feed(&rollout_drive(&rollout), &child_lines, t0());
    let d = fold.finish();
    d.assert_clean("codex subagent stop-hook run");
    assert!(
        d.scene.agents[&child].exiting_at.is_some(),
        "its rollout's turn end left the child working"
    );
    let root = d.root().expect("the root registers");
    assert!(live(&d, root), "the child's end took its root");
}

/// `spawn_agent` returns at launch, and a hook delivery rides its own shim
/// process, so the child's SubagentStart may land before that return: the
/// return must not walk the running child out. Cut at the return, so no later
/// hook of the child's revives it.
#[test]
fn a_spawn_returning_after_its_child_started_leaves_the_child_running() {
    let (_, child) = ids();
    let mut lines = hook_lines();
    let start = lines.remove(line_of(&lines, "SubagentStart", true));
    let returned = line_of(&lines, "PostToolUse", false);
    lines.insert(returned, start);
    let d = drive(&lines[..=returned + 1]);

    let slot = d.scene.agents.get(&child).expect("the child is registered");
    assert!(
        slot.exiting_at.is_none(),
        "the spawn's return walked the child out"
    );
}

/// The child's rollout names its parent and cwd only in its head, which the
/// watcher's first sight reads: the seed carries both.
#[test]
fn a_seeded_child_rollout_starts_under_the_parent_its_head_names() {
    let (parent, child) = ids();
    let (rollout, lines) = child_rollout(SUBAGENT);
    let head = parsed(&lines[0]);
    let d = rollout_drive(&rollout).lines(&lines);
    d.assert_clean("codex child rollout");
    let AgentEvent::SessionStart {
        agent_id,
        cwd,
        parent_id,
        ..
    } = &d.events[0]
    else {
        panic!("the seed leads: {:?}", d.events.first());
    };
    assert_eq!(*agent_id, child);
    assert_eq!(*parent_id, Some(parent), "the head's parent_thread_id");
    assert_eq!(
        cwd,
        std::path::Path::new(head["payload"]["cwd"].as_str().expect("a head cwd")),
        "the head's cwd"
    );
}
