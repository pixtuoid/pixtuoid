//! grok's DELEGATING runs, recorded from `spawn_subagent`, blocking and in the
//! background. Conformance skips them (`OUTSIDE_CONFORMANCE`): a child is its own
//! grok session with its own transcript — two sprites, which the conformance
//! harness's one-AgentId rule cannot hold (the same reason `cursor.rs` exists).
//!
//! Both halves are here: `subagent-hermetic`'s parent transcript, whose
//! `subagent_spawned` line registers the child, and `subagent-stop-hook-hermetic`'s
//! hook wire, where the parent's `subagent_start` names the child and the CHILD's
//! own `session_end` ends it. `background-subagent-hermetic` holds both lanes to
//! a child's own end past a spawn that returns while the child works.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use pixtuoid_core::AgentId;
use pixtuoid_core::harness::HOOK_PAYLOADS;
use pixtuoid_core::harness::{Drive, Driven, Fold, WireLine};
use pixtuoid_core::source::{AgentEvent, ToolDetail};
use pixtuoid_core::state::ActivityState;

use super::captures::{fixture_lines, sorted_dirs, sources_root};

fn capture() -> PathBuf {
    sources_root().join("grok/fixtures/subagent-hermetic")
}

/// The run's parent and child sessions, as the parent's `subagent_spawned`
/// line names them: grok keys a transcript on its dir.
fn sessions() -> (String, String) {
    sorted_dirs(&capture())
        .into_iter()
        .find_map(|dir| {
            fixture_lines(&dir.join("updates.jsonl"))
                .iter()
                .map(|l| serde_json::from_str::<serde_json::Value>(l.as_str()).expect("valid json"))
                .find(|v| v["params"]["update"]["sessionUpdate"] == "subagent_spawned")
                .map(|v| {
                    let parent = dir.file_name().expect("named").to_string_lossy();
                    let child = v["params"]["update"]["child_session_id"]
                        .as_str()
                        .expect("the spawn names its child");
                    (parent.into_owned(), child.to_owned())
                })
        })
        .expect("the parent's transcript spawns the child")
}

/// SEEDED, and via the harness rather than a hand-built `SessionStart`: the
/// parent registers from the watcher's first-sight seed keyed by grok's own
/// registry row, so this cannot drift from what production does. The logical
/// path reproduces grok's real layout because the id comes from the PARENT dir.
fn transcript() -> Driven {
    let (parent, _) = sessions();
    let d = Drive::transcript("grok", &format!("{parent}/updates.jsonl"))
        .expect("grok has a line decoder")
        .seeded()
        .lines(fixture_lines(
            &capture().join(&parent).join("updates.jsonl"),
        ));
    d.assert_clean("grok delegation transcript");
    d
}

#[test]
fn a_blocking_spawn_is_a_task_and_the_parent_goes_delegating() {
    // Whose Task it is, asserted on the EVENT rather than on `reached` or on the
    // final slot: `reached` is a union over every live slot (`Driven::reached`)
    // and this run drives two, while the parent's final state is Idle because the
    // turn completed. The event carries the agent_id, so it answers the half this
    // name promises — that the PARENT delegated.
    let parent = AgentId::from_parts("grok", &sessions().0);
    let delegator = transcript().events.into_iter().find_map(|e| match e {
        AgentEvent::ToolUseStart {
            agent_id,
            detail: Some(ToolDetail::Task),
            ..
        } => Some(agent_id),
        _ => None,
    });
    assert_eq!(
        delegator,
        Some(parent),
        "the blocking spawn's Task must belong to the parent, not the child"
    );
}

#[test]
fn the_transcripts_spawn_line_registers_the_child_under_its_parent() {
    let (parent, child) = sessions();
    let d = transcript();
    let child = d
        .scene
        .agents
        .get(&AgentId::from_parts("grok", &child))
        .expect("subagent_spawned registers the child");
    assert_eq!(
        child.parent_id,
        Some(AgentId::from_parts("grok", &parent)),
        "child links to its parent"
    );
}

#[test]
fn a_child_outlives_its_first_stop_gate_and_leaves_on_its_own_session_end() {
    let lines = fixture_lines(
        &sources_root()
            .join("grok/fixtures/subagent-stop-hook-hermetic")
            .join(HOOK_PAYLOADS),
    );
    let wire: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l.as_str()).expect("valid json"))
        .collect();
    let child_key = wire
        .iter()
        .find(|v| v["hookEventName"] == "subagent_start")
        .and_then(|v| v["subagentId"].as_str())
        .expect("the parent spawns the child");
    let child_sends = |event: &'static str| {
        wire.iter()
            .enumerate()
            .filter(move |(_, v)| v["hookEventName"] == event && v["sessionId"] == child_key)
            .map(|(at, _)| at)
    };
    let second_round = child_sends("pre_tool_use")
        .nth(1)
        .expect("the seed's blocked stop sends the child into a second round");
    let end = child_sends("session_end")
        .next()
        .expect("the child's session ends");
    let (hooks, mut fold) = (Drive::hooks(), Fold::default());
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    fold.feed(&hooks, &lines[..=second_round], t0);
    let working = fold.driven();
    working.assert_clean("grok stop-hook hooks");
    let child = AgentId::from_parts("grok", child_key);
    let slot = working
        .scene
        .agents
        .get(&child)
        .expect("subagent_start registers the child");
    assert!(
        slot.exiting_at.is_none() && matches!(slot.state, ActivityState::Running { item: Some(_) }),
        "the child must still be Running, not exiting, at its second round's read_file"
    );

    fold.feed(&hooks, &lines[second_round + 1..=end], t0);
    let d = fold.finish();
    assert!(
        d.scene.agents[&child].exiting_at.is_some(),
        "the child's own session_end must end it"
    );
    let parent = d.root().expect("the parent registers");
    assert!(
        d.scene.agents[&parent].exiting_at.is_none(),
        "the parent's turn goes on past its child's end"
    );
}

/// One lane of `background-subagent-hermetic`, read line by line: the spawn
/// call each line starts, the call it ends, and the child whose own end it is.
struct Lane {
    lines: Vec<WireLine>,
    starts: Vec<Option<String>>,
    ends: Vec<Option<String>>,
    child_ends: Vec<Option<String>>,
}

impl Lane {
    fn read(file: &str, roles: impl Fn(&serde_json::Value) -> [Option<String>; 3]) -> Self {
        let lines = fixture_lines(
            &sources_root()
                .join("grok/fixtures/background-subagent-hermetic")
                .join(file),
        );
        let (mut starts, mut ends, mut child_ends) = (Vec::new(), Vec::new(), Vec::new());
        for line in &lines {
            let [start, end, child_end] =
                roles(&serde_json::from_str(line.as_str()).expect("valid json"));
            starts.push(start);
            ends.push(end);
            child_ends.push(child_end);
        }
        Self {
            lines,
            starts,
            ends,
            child_ends,
        }
    }

    /// Folds the lane through its last spawn's end, past the b1 grace, where
    /// the one child whose own end lands later must still be live under
    /// `parent`; then through that end, which must end it. Returns the child.
    fn outlives_the_last_spawn(&self, drive: &Drive, parent: AgentId, lane: &str) -> String {
        let returned = (0..self.lines.len())
            .rev()
            .find(|&at| {
                self.ends[at]
                    .as_ref()
                    .is_some_and(|call| self.starts.contains(&Some(call.clone())))
            })
            .unwrap_or_else(|| panic!("{lane}: a spawn returns"));
        let past: Vec<(usize, &str)> = (returned..self.lines.len())
            .filter_map(|at| self.child_ends[at].as_deref().map(|child| (at, child)))
            .collect();
        let [(end, child)] = past[..] else {
            panic!("{lane}: one child works past the last spawn's return: {past:?}");
        };
        let child_id = AgentId::from_parts("grok", child);
        let (mut fold, t0) = (
            Fold::default(),
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
        );
        fold.feed(drive, &self.lines[..=returned], t0);
        let at_return = fold.driven();
        at_return.assert_clean(lane);
        let slot = at_return
            .scene
            .agents
            .get(&child_id)
            .unwrap_or_else(|| panic!("{lane}: the working child registers"));
        assert_eq!(slot.parent_id, Some(parent), "{lane}: under its parent");
        assert!(
            slot.exiting_at.is_none(),
            "{lane}: a spawn's return walked out a child still working"
        );
        fold.feed(drive, &self.lines[returned + 1..=end], t0);
        assert!(
            fold.driven().scene.agents[&child_id].exiting_at.is_some(),
            "{lane}: the child's own end ends it"
        );
        child.to_owned()
    }
}

/// A background spawn, then a blocking one that returns, failing, while the
/// background child still works: neither return is that child's, on either
/// transport, and its own end is.
#[test]
fn no_spawns_return_ends_a_child_still_working_on_either_transport() {
    let parent = fixture_lines(
        &sources_root()
            .join("grok/fixtures/background-subagent-hermetic")
            .join(HOOK_PAYLOADS),
    )
    .iter()
    .map(|l| serde_json::from_str::<serde_json::Value>(l.as_str()).expect("valid json"))
    .find(|v| v["hookEventName"] == "session_start")
    .and_then(|v| v["sessionId"].as_str().map(str::to_owned))
    .expect("the parent starts");
    let text = |v: &serde_json::Value| v.as_str().map(str::to_owned);
    let hooks = Lane::read(HOOK_PAYLOADS, |v| {
        let parents = v["sessionId"] == parent.as_str();
        let event = &v["hookEventName"];
        [
            (parents && *event == "pre_tool_use" && v["toolName"] == "spawn_subagent")
                .then(|| text(&v["toolUseId"]))
                .flatten(),
            (parents && (*event == "post_tool_use" || *event == "post_tool_use_failure"))
                .then(|| text(&v["toolUseId"]))
                .flatten(),
            (!parents && *event == "session_end")
                .then(|| text(&v["sessionId"]))
                .flatten(),
        ]
    });
    let transcript = format!("{parent}/updates.jsonl");
    let lines = Lane::read(&transcript, |v| {
        let update = &v["params"]["update"];
        let tag = &update["sessionUpdate"];
        [
            (*tag == "tool_call" && update["title"] == "spawn_subagent")
                .then(|| text(&update["toolCallId"]))
                .flatten(),
            (*tag == "tool_call_update"
                && (update["status"] == "completed" || update["status"] == "failed"))
                .then(|| text(&update["toolCallId"]))
                .flatten(),
            (*tag == "subagent_finished")
                .then(|| text(&update["child_session_id"]))
                .flatten(),
        ]
    });
    let parent = AgentId::from_parts("grok", &parent);
    let child = hooks.outlives_the_last_spawn(&Drive::hooks(), parent, "the hook lane");
    let seeded = Drive::transcript("grok", &transcript)
        .expect("grok has a line decoder")
        .seeded();
    assert_eq!(
        lines.outlives_the_last_spawn(&seeded, parent, "the transcript lane"),
        child,
        "both lanes name one working child"
    );
}
