use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use pixtuoid_core::AgentId;
use pixtuoid_core::source::{AgentEvent, Resolution, ToolDetail, Transport};
use pixtuoid_core::state::reducer::Reducer;
use pixtuoid_core::state::{ActivityState, CalledTool, SceneState, ToolUse};
use serde_json::json;

use crate::{
    HOOK_AND_TRANSCRIPT, apply_hook_payload, delegating_pair, start_as_at, start_at, tool_use_end,
    tool_use_start, turn_end, user_action_request, user_action_request_for,
};

#[track_caller]
fn assert_delegating(scene: &SceneState, id: AgentId, msg: &str) {
    match &scene.agents.get(&id).unwrap().state {
        ActivityState::Running {
            item: Some(ToolUse { tool, .. }),
        } => {
            assert_eq!(tool.detail(), Some(&ToolDetail::Task), "{msg}");
        }
        other => panic!("expected Running(Delegating), got {other:?} — {msg}"),
    }
}

#[test]
fn a_transcript_echo_of_an_ended_call_never_reopens_it() {
    use pixtuoid_core::source::CopyId;
    for lag in [
        Duration::ZERO,
        Duration::from_secs(1),
        Duration::from_secs(10 * 60),
    ] {
        let mut scene = SceneState::uniform(2);
        let mut r = Reducer::new();
        let id = AgentId::from_transcript_path("/p/echo.jsonl");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        start_as_at(&mut r, &mut scene, id, HOOK_AND_TRANSCRIPT, t0);
        tool_use_start(
            &mut r,
            &mut scene,
            id,
            Some("t-1"),
            Some("Edit: a.rs"),
            t0,
            Transport::Hook,
        );
        let ended = t0 + Duration::from_millis(100);
        tool_use_end(&mut r, &mut scene, id, Some("t-1"), ended, Transport::Hook);
        let settled = scene.agents[&id].clone();
        r.apply(
            &mut scene,
            AgentEvent::tool_use_start(id, Some("t-1".into()), Some("Edit: a.rs".into()))
                .with_copy_id(CopyId::new("t-1")),
            ended + lag,
            Transport::Jsonl,
        );
        let slot = &scene.agents[&id];
        assert_eq!(
            (&slot.state, slot.state_started_at, slot.tool_call_count),
            (&settled.state, settled.state_started_at, 1),
            "{lag:?} after its end"
        );
    }
}

/// A Task's end walks a child out only where its source infers that: a reasonix
/// dispatch's child fires no end of its own, while codex's `spawn_agent` returns
/// at launch and its child ends itself.
#[test]
fn only_a_task_end_walks_out_a_child_and_only_where_its_source_infers_it() {
    for (source, parent_tool, walks_out) in [
        ("reasonix", "Agent", true),
        ("codex", "Agent", false),
        ("reasonix", "Bash: ls", false),
        ("an-unregistered-cli", "Agent", false),
    ] {
        let mut scene = SceneState::uniform(8);
        let mut r = Reducer::new();
        let parent = AgentId::from_parts(source, "root");
        let child = AgentId::from_parts(source, "root:subagent:call_1");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let session_start = |agent_id, parent_id| AgentEvent::SessionStart {
            agent_id,
            source: source.into(),
            session_id: "s".into(),
            cwd: PathBuf::from("/repo"),
            parent_id,
        };
        let at = |s| t0 + Duration::from_secs(s);
        r.apply(
            &mut scene,
            session_start(parent, None),
            at(0),
            Transport::Hook,
        );
        tool_use_start(
            &mut r,
            &mut scene,
            parent,
            None,
            Some(parent_tool),
            at(1),
            Transport::Hook,
        );
        r.apply(
            &mut scene,
            session_start(child, Some(parent)),
            at(2),
            Transport::Hook,
        );
        tool_use_start(
            &mut r,
            &mut scene,
            child,
            None,
            Some("read_file"),
            at(2),
            Transport::Hook,
        );
        tool_use_end(&mut r, &mut scene, child, None, at(3), Transport::Hook);
        tool_use_end(&mut r, &mut scene, parent, None, at(4), Transport::Hook);
        assert_eq!(
            scene.agents[&child].exiting_at.is_some(),
            walks_out,
            "{source}: the child's walk-out on its parent's {parent_tool} end"
        );
        assert!(
            scene.agents[&parent].exiting_at.is_none(),
            "{source} {parent_tool}"
        );
    }
}

/// A reasonix skill call returns before its turn can end.
#[test]
fn a_turn_end_over_an_untracked_task_walks_out_its_child() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let (parent, child) = (
        AgentId::from_parts("reasonix", "root"),
        AgentId::from_parts("reasonix", "root:subagent:call_1"),
    );
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for (agent_id, parent_id) in [(parent, None), (child, Some(parent))] {
        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id,
                source: "reasonix".into(),
                session_id: "s".into(),
                cwd: PathBuf::from("/repo"),
                parent_id,
            },
            t0,
            Transport::Hook,
        );
    }
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        None,
        Some("Agent"),
        t0,
        Transport::Hook,
    );
    let end = t0 + Duration::from_secs(1);
    turn_end(&mut r, &mut scene, parent, end, Transport::Hook);
    assert!(scene.agents[&child].exiting_at.is_some());
    assert!(scene.agents[&parent].exiting_at.is_none());
}

fn feed_reasonix(
    r: &mut Reducer,
    scene: &mut SceneState,
    (event, session, tool): (&str, &str, &str),
    t: SystemTime,
) {
    let payload = json!({
        "event": event, "sessionId": session, "cwd": "/repo",
        "toolName": tool, "_pixtuoid_source": "reasonix",
    });
    apply_hook_payload(r, scene, payload, t);
}

/// Two reasonix skill calls overlap. The first return walks out the other's
/// live child too; that child turns round on its next hook, and the other
/// call's return must still walk it out, though the parent went Idle between.
#[test]
fn overlapping_skill_calls_each_walk_their_child_out_on_return() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let [first, late] = ["root:subagent:call_a", "root:subagent:call_b"];
    let late_child = AgentId::from_parts("reasonix", late);
    for (at, event, exiting) in [
        (0, ("SessionStart", "root", ""), None),
        (100, ("PreToolUse", "root", "read_only_skill"), None),
        (200, ("PreToolUse", "root", "read_only_skill"), None),
        (300, ("PreToolUse", first, "read_file"), None),
        (400, ("PreToolUse", late, "read_file"), Some(false)),
        (
            1_000,
            ("PostToolUse", "root", "read_only_skill"),
            Some(true),
        ),
        (1_200, ("PostToolUse", late, "read_file"), Some(false)),
        (
            2_000,
            ("PostToolUse", "root", "read_only_skill"),
            Some(true),
        ),
    ] {
        feed_reasonix(&mut r, &mut scene, event, t0 + Duration::from_millis(at));
        let slot = scene.agents.get(&late_child);
        assert_eq!(slot.map(|s| s.exiting_at.is_some()), exiting, "{at} ms");
    }
}

/// These two calls don't overlap: either return would walk an overlapping
/// call's child out too.
#[test]
fn a_dispatchs_return_walks_its_child_out_at_once_and_not_the_next_ones() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let at = |ms| t0 + Duration::from_millis(ms);
    let [first, second] = ["root:subagent:call_a", "root:subagent:call_b"];
    let [first_child, second_child] = [first, second].map(|s| AgentId::from_parts("reasonix", s));
    let mut feed = |event, ms| feed_reasonix(&mut r, &mut scene, event, at(ms));
    feed(("SessionStart", "root", ""), 0);
    feed(("PreToolUse", "root", "explore"), 100);
    feed(("PreToolUse", first, "read_file"), 200);
    feed(("PostToolUse", first, "read_file"), 300);
    feed(("PostToolUse", "root", "explore"), 1_000);
    feed(("PreToolUse", "root", "explore"), 1_100);
    feed(("PreToolUse", second, "read_file"), 1_200);
    let exits =
        |scene: &SceneState| [first_child, second_child].map(|c| scene.agents[&c].exiting_at);
    assert_eq!(exits(&scene), [Some(at(1_000)), None]);
    let back = ("PostToolUse", "root", "explore");
    feed_reasonix(&mut r, &mut scene, back, at(2_000));
    assert_eq!(exits(&scene), [Some(at(1_000)), Some(at(2_000))]);
}

/// Two shims a few ms apart can be decoded in either order (#242): a Task's
/// hook End landing first must not leave its Start opening a call that already
/// returned, which would put the parent back to Delegating after each own tool.
#[test]
fn a_task_end_decoded_before_its_start_does_not_reopen_the_call() {
    for after_end in [Duration::from_millis(50), Duration::from_secs(10 * 60)] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        let id = AgentId::from_parts("reasonix", "root");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id: id,
                source: "reasonix".into(),
                session_id: "root".into(),
                cwd: PathBuf::from("/repo"),
                parent_id: None,
            },
            t0,
            Transport::Hook,
        );
        let end = t0 + Duration::from_secs(1);
        tool_use_end(&mut r, &mut scene, id, Some("call_1"), end, Transport::Hook);
        let start = end + after_end;
        tool_use_start(
            &mut r,
            &mut scene,
            id,
            Some("call_1"),
            Some("Agent"),
            start,
            Transport::Hook,
        );
        let own = start + Duration::from_secs(1);
        tool_use_start(
            &mut r,
            &mut scene,
            id,
            None,
            Some("Bash: ls"),
            own,
            Transport::Hook,
        );
        let own_end = own + Duration::from_secs(1);
        tool_use_end(&mut r, &mut scene, id, None, own_end, Transport::Hook);
        let shown = match &scene.agents[&id].state {
            ActivityState::Running {
                item: Some(ToolUse { tool, .. }),
            } => tool.detail(),
            ActivityState::Idle => None,
            other => panic!("expected Running or Idle, got {other:?}"),
        };
        assert_eq!(shown, None, "{after_end:?} after the End");
    }
}

#[test]
fn a_call_whose_start_lands_after_its_end_still_counts() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("reasonix", "root");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "reasonix".into(),
            session_id: "root".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    let end = t0 + Duration::from_secs(1);
    tool_use_end(&mut r, &mut scene, id, Some("call_1"), end, Transport::Hook);
    let start = end + Duration::from_secs(10 * 60);
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("call_1"),
        Some("Bash: ls"),
        start,
        Transport::Hook,
    );
    assert_eq!(scene.agents[&id].tool_call_count, 1);
}

/// A drained Task's END replayed however late answers no standing prompt.
#[test]
fn late_jsonl_replay_of_drained_task_end_does_not_false_resolve_requires_action() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let (parent, _child) = delegating_pair(&mut r, &mut scene, "orch-152", t0);
    let t1 = t0 + Duration::from_secs(1);

    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        Some("Agent"),
        t1,
        Transport::Hook,
    );
    user_action_request(
        &mut r,
        &mut scene,
        parent,
        "permission",
        t1 + Duration::from_millis(100),
        Transport::Hook,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        t1 + Duration::from_secs(1),
        Transport::Hook,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        t1 + Duration::from_secs(1) + Duration::from_secs(10 * 60),
        Transport::Jsonl,
    );
    assert!(
        matches!(
            scene.agents.get(&parent).unwrap().state,
            ActivityState::RequiresAction { .. }
        ),
        "a late JSONL replay of the drained Task END must not false-resolve a still-pending permission RequiresAction"
    );
}

/// #152: a subagent returning answers a prompt only when the prompt named its
/// Task on the wire, never one a deduction bound to it.
#[test]
fn a_drained_task_answers_only_a_request_naming_it() {
    for (what, names, answered) in [
        ("bound by deduction", None, false),
        ("naming the Task", Some("task-T"), true),
    ] {
        let mut scene = SceneState::uniform(8);
        let mut r = Reducer::new();
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let (parent, _child) = delegating_pair(&mut r, &mut scene, "orch-152-named", t0);
        let t1 = t0 + Duration::from_secs(1);
        tool_use_start(
            &mut r,
            &mut scene,
            parent,
            Some("task-T"),
            Some("Agent"),
            t1,
            Transport::Hook,
        );
        user_action_request_for(
            &mut r,
            &mut scene,
            parent,
            "permission",
            names,
            t1 + Duration::from_millis(100),
            Transport::Hook,
        );
        tool_use_end(
            &mut r,
            &mut scene,
            parent,
            Some("task-T"),
            t1 + Duration::from_secs(1),
            Transport::Hook,
        );
        let waits = matches!(
            scene.agents[&parent].state,
            ActivityState::RequiresAction { .. }
        );
        assert_eq!(waits, !answered, "{what}");
    }
}

/// A parent that dispatched one Task at `t1`, by hook.
fn dispatching(slug: &str) -> (Reducer, SceneState, AgentId, SystemTime) {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let parent = AgentId::from_parts("claude-code", slug);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: parent,
            source: "claude-code".into(),
            session_id: slug.into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    let t1 = t0 + Duration::from_secs(1);
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        Some("Agent"),
        t1,
        Transport::Hook,
    );
    (r, scene, parent, t1)
}

/// A drained Task's transcript replay, its start and its end however late,
/// leaves the parent as the drain and anything since left it.
#[test]
fn a_drained_tasks_replayed_pair_leaves_the_parent_as_it_was() {
    for raised in [false, true] {
        let (mut r, mut scene, parent, t1) = dispatching("replayed-pair");
        let drained = t1 + Duration::from_secs(1);
        tool_use_end(
            &mut r,
            &mut scene,
            parent,
            Some("task-T"),
            drained,
            Transport::Hook,
        );
        if raised {
            user_action_request(
                &mut r,
                &mut scene,
                parent,
                "permission",
                drained + Duration::from_secs(1),
                Transport::Hook,
            );
        }
        let was = scene.agents[&parent].clone();
        let late = drained + Duration::from_secs(10 * 60);
        tool_use_start(
            &mut r,
            &mut scene,
            parent,
            Some("task-T"),
            Some("Agent"),
            late,
            Transport::Jsonl,
        );
        tool_use_end(
            &mut r,
            &mut scene,
            parent,
            Some("task-T"),
            late,
            Transport::Jsonl,
        );
        let slot = &scene.agents[&parent];
        assert_eq!(
            (&slot.state, slot.state_started_at),
            (&was.state, was.state_started_at),
            "raised: {raised}"
        );
    }
}

/// A drained Task's refused late start leaves nothing in flight, so the
/// parent's next own call settles it Idle, not back to Delegating.
#[test]
fn a_refused_late_task_start_tracks_nothing_in_flight() {
    let (mut r, mut scene, parent, t1) = dispatching("refused-start");
    let drained = t1 + Duration::from_secs(1);
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        drained,
        Transport::Hook,
    );
    let late = drained + Duration::from_secs(10 * 60);
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        Some("Agent"),
        late,
        Transport::Jsonl,
    );
    let own = late + Duration::from_secs(1);
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("bash-1"),
        Some("Bash: ls"),
        own,
        Transport::Jsonl,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("bash-1"),
        own,
        Transport::Jsonl,
    );
    assert_eq!(scene.agents[&parent].state, ActivityState::Idle);
}

/// A Task's lagging duplicate start keeps the delegating clock its first set.
#[test]
fn a_tasks_duplicate_start_keeps_the_delegating_clock() {
    let (mut r, mut scene, parent, t1) = dispatching("duplicate-start");
    let late = t1 + Duration::from_secs(10 * 60);
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        Some("Agent"),
        late,
        Transport::Jsonl,
    );
    assert_delegating(&scene, parent, "the Task is still in flight");
    assert_eq!(scene.agents[&parent].state_started_at, t1);
}

#[test]
fn task_drain_keeps_parallel_ordinary_tool_member() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let (parent, _child) = delegating_pair(&mut r, &mut scene, "orch-keep", t0);
    let t1 = t0 + Duration::from_secs(1);

    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        Some("Agent"),
        t1,
        Transport::Hook,
    );
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("bash-1"),
        Some("Bash: ls"),
        t1 + Duration::from_millis(100),
        Transport::Jsonl,
    );
    // Its own call, as omp's and kimi's raises name it: a keyless raise
    // would bind the sole call pending on the hook, the Task.
    user_action_request_for(
        &mut r,
        &mut scene,
        parent,
        "permission",
        Some("bash-1"),
        t1 + Duration::from_millis(200),
        Transport::Hook,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        t1 + Duration::from_secs(1),
        Transport::Hook,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("bash-1"),
        t1 + Duration::from_secs(2),
        Transport::Jsonl,
    );
    assert_eq!(
        scene.agents.get(&parent).unwrap().state,
        ActivityState::Idle,
        "the kept member must let the ordinary tool's END resolve the RequiresAction"
    );
}

#[test]
fn own_parallel_tool_end_mid_delegation_returns_parent_to_delegating() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let (parent, _child) = delegating_pair(&mut r, &mut scene, "orch-own-end", t0);
    let t1 = t0 + Duration::from_secs(1);

    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        Some("Agent"),
        t1,
        Transport::Hook,
    );
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("bash-1"),
        Some("Bash: ls"),
        t1 + Duration::from_millis(100),
        Transport::Jsonl,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("bash-1"),
        t1 + Duration::from_millis(500),
        Transport::Jsonl,
    );
    assert_delegating(
        &scene,
        parent,
        "parent must stay Delegating while its Task is still in flight — not settle to Idle",
    );
}

/// The call that dispatched a subagent is over with its turn, as any other call
/// is: returned, or cancelled with no end of its own
/// (`codewhale/fixtures/child-cancel-hermetic`). The subagent goes by its own
/// events, unless an `AgentEvent::Dispatched` names that call.
#[test]
fn a_turn_end_ends_its_task_call_and_leaves_the_child() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let (parent, child) = delegating_pair(&mut r, &mut scene, "orch-turn-end", t0);
    let t1 = t0 + Duration::from_secs(1);

    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        Some("Agent"),
        t1,
        Transport::Hook,
    );
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("bash-1"),
        Some("Bash: ls"),
        t1 + Duration::from_millis(100),
        Transport::Jsonl,
    );
    let end = t1 + Duration::from_millis(500);
    turn_end(&mut r, &mut scene, parent, end, Transport::Hook);
    assert_eq!(scene.agents[&parent].state, ActivityState::Idle);
    assert!(scene.agents[&child].exiting_at.is_none());
    let next = end + Duration::from_secs(1);
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("bash-2"),
        Some("Bash: ls"),
        next,
        Transport::Hook,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("bash-2"),
        next + Duration::from_secs(1),
        Transport::Hook,
    );
    assert_eq!(
        scene.agents[&parent].state,
        ActivityState::Idle,
        "a later call settles on no Task of a turn already over"
    );
}

/// A Task's drain leaves the parent showing its own named call until that call
/// ends.
#[test]
fn a_task_drain_leaves_the_parents_own_call_shown() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let (parent, _child) = delegating_pair(&mut r, &mut scene, "orch-drain-own", t0);
    let t1 = t0 + Duration::from_secs(1);
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        Some("Agent"),
        t1,
        Transport::Hook,
    );
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("bash-1"),
        Some("Bash: ls"),
        t1 + Duration::from_millis(100),
        Transport::Jsonl,
    );
    let drained = t1 + Duration::from_secs(1);
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("task-T"),
        drained,
        Transport::Hook,
    );
    match &scene.agents[&parent].state {
        ActivityState::Running {
            item: Some(ToolUse { tool, .. }),
        } => assert_eq!(tool.detail(), Some(&"Bash: ls".into())),
        other => panic!("expected the parent's own call, got {other:?}"),
    }
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("bash-1"),
        drained + Duration::from_secs(3),
        Transport::Jsonl,
    );
    assert_eq!(scene.agents[&parent].state, ActivityState::Idle);
}

/// The shown Task's drain re-points the slot at a Task still in flight, on the
/// same Delegating clock.
#[test]
fn a_drain_of_the_shown_task_shows_one_still_in_flight() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
    let parent = AgentId::from_transcript_path("/p/shown.jsonl");
    start_at(&mut r, &mut scene, parent, t0);
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("task-a"),
        Some("Agent"),
        t0,
        Transport::Hook,
    );
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("task-b"),
        Some("Agent"),
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    let since = scene.agents[&parent].state_started_at;
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("task-b"),
        t0 + Duration::from_secs(30),
        Transport::Hook,
    );
    let slot = &scene.agents[&parent];
    match &slot.state {
        ActivityState::Running {
            item: Some(ToolUse { tool_use_id, .. }),
        } => {
            assert_eq!(tool_use_id.as_deref(), Some("task-a"));
        }
        other => panic!("expected Delegating on task-a, got {other:?}"),
    }
    assert_eq!(slot.state_started_at, since);
}

/// A Task dispatched while a prompt holds another call only counts: the slot
/// keeps RequiresAction with the Task tracked, and the prompt's answer lands on
/// Delegating.
#[test]
fn a_task_dispatch_over_a_prompt_holding_another_call_keeps_requires_action() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_transcript_path("/p/dispatch-held.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_at(&mut r, &mut scene, id, t0);
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("bash-1"),
        Some("Bash: rm"),
        t0,
        Transport::Hook,
    );
    user_action_request(
        &mut r,
        &mut scene,
        id,
        "permission",
        t0 + Duration::from_millis(100),
        Transport::Hook,
    );
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("task-T"),
        Some("Agent"),
        t0 + Duration::from_millis(200),
        Transport::Hook,
    );
    assert!(
        matches!(
            scene.agents[&id].state,
            ActivityState::RequiresAction { .. }
        ),
        "got {:?}",
        scene.agents[&id].state
    );
    tool_use_end(
        &mut r,
        &mut scene,
        id,
        Some("bash-1"),
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    assert_delegating(&scene, id, "the answered prompt lands on the tracked Task");
}

/// A Task dispatched while a prompt holds no call answers it.
#[test]
fn a_task_dispatch_answers_a_prompt_holding_no_call() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_transcript_path("/p/dispatch-bare.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_at(&mut r, &mut scene, id, t0);
    user_action_request(&mut r, &mut scene, id, "permission", t0, Transport::Hook);
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("task-T"),
        Some("Agent"),
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    assert_delegating(&scene, id, "the dispatch is the agent working again");
}

#[test]
fn late_batched_jsonl_pair_after_delivered_hook_end_is_fully_dropped() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_transcript_path("/p/batched.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_as_at(&mut r, &mut scene, id, HOOK_AND_TRANSCRIPT, t0);

    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("t-fast"),
        Some("Read: /x"),
        t0,
        Transport::Hook,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        id,
        Some("t-fast"),
        t0 + Duration::from_millis(50),
        Transport::Hook,
    );
    let settled = scene.agents[&id].clone();
    assert_eq!(
        settled.state,
        ActivityState::Idle,
        "the hook END settles it"
    );

    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("t-fast"),
        Some("Read: /x"),
        t0 + Duration::from_secs(10 * 60),
        Transport::Jsonl,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        id,
        Some("t-fast"),
        t0 + Duration::from_secs(10 * 60),
        Transport::Jsonl,
    );

    let slot = &scene.agents[&id];
    assert_eq!(
        (&slot.state, slot.state_started_at),
        (&settled.state, settled.state_started_at),
        "stale JSONL replay must not re-run the ended call"
    );
    assert_eq!(
        slot.tool_call_count, settled.tool_call_count,
        "stale JSONL replay must not double-count the tool"
    );
}

/// A transcript replay of a dispatch already in flight, however late, leaves
/// the parent's pending permission RequiresAction, though the prompt named no
/// call and so takes the agent's next start.
#[test]
fn jsonl_task_start_replay_does_not_clobber_requires_action_parent() {
    for lag in [Duration::from_millis(100), Duration::from_secs(10 * 60)] {
        let mut scene = SceneState::uniform(8);
        let mut r = Reducer::new();
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let (parent, _child) = delegating_pair(&mut r, &mut scene, "orch-wait", t0);
        let t1 = t0 + Duration::from_secs(1);
        // A second call in flight, so the prompt binds neither by deduction.
        for (call, detail) in [("task-T", "Agent"), ("x", "Bash: ls")] {
            tool_use_start(
                &mut r,
                &mut scene,
                parent,
                Some(call),
                Some(detail),
                t1,
                Transport::Hook,
            );
        }
        user_action_request(
            &mut r,
            &mut scene,
            parent,
            "permission",
            t1 + Duration::from_millis(10),
            Transport::Hook,
        );
        tool_use_start(
            &mut r,
            &mut scene,
            parent,
            Some("task-T"),
            Some("Agent"),
            t1 + lag,
            Transport::Jsonl,
        );
        assert!(
            matches!(
                scene.agents.get(&parent).unwrap().state,
                ActivityState::RequiresAction { .. }
            ),
            "{lag:?}: a replayed dispatch clobbered the parent's pending permission"
        );
    }
}

#[test]
fn jsonl_ordinary_tool_end_drains_when_hook_end_drops() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_transcript_path("/p/fastdrop.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_as_at(&mut r, &mut scene, id, HOOK_AND_TRANSCRIPT, t0);

    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("t-1"),
        Some("Read: /x"),
        t0,
        Transport::Hook,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        id,
        Some("t-1"),
        t0 + Duration::from_millis(100),
        Transport::Jsonl,
    );
    assert_eq!(
        scene.agents[&id].state,
        ActivityState::Idle,
        "the JSONL END is the fallback for the dropped hook END — it must settle the slot"
    );
}

#[test]
fn task_drain_while_parent_requires_action_keeps_requires_action() {
    use pixtuoid_core::source::ToolDetail;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_transcript_path("/p/wait.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_at(&mut r, &mut scene, id, t0);

    r.apply(
        &mut scene,
        AgentEvent::tool_use_start(id, Some("task-T".into()), Some(ToolDetail::Task)),
        t0,
        Transport::Hook,
    );
    user_action_request(
        &mut r,
        &mut scene,
        id,
        "permission",
        t0 + Duration::from_millis(500),
        Transport::Hook,
    );
    assert!(matches!(
        scene.agents[&id].state,
        ActivityState::RequiresAction { .. }
    ));

    tool_use_end(
        &mut r,
        &mut scene,
        id,
        Some("task-T"),
        t0 + Duration::from_millis(1000),
        Transport::Hook,
    );
    assert!(
        matches!(
            scene.agents[&id].state,
            ActivityState::RequiresAction { .. }
        ),
        "parent's permission must stay RequiresAction through a Task drain, got {:?}",
        scene.agents[&id].state
    );
}

/// A child its parent's background word names before the child registers,
/// whose first hook names no parent, registers linked under that parent.
#[test]
fn a_child_a_background_word_named_registers_linked_under_its_parent() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let [parent, child] = ["parent", "child"].map(|s| AgentId::from_parts("claude-code", s));
    let session_start = |agent_id, session_id: &str| AgentEvent::SessionStart {
        agent_id,
        source: "claude-code".into(),
        session_id: session_id.into(),
        cwd: PathBuf::from("/repo"),
        parent_id: None,
    };
    r.apply(&mut scene, session_start(parent, "p"), t, Transport::Hook);
    let link = AgentEvent::ParentLink {
        agent_id: child,
        parent_id: parent,
    };
    r.apply(&mut scene, link, t, Transport::Hook);
    r.apply(
        &mut scene,
        session_start(child, "c"),
        t + Duration::from_secs(1),
        Transport::Hook,
    );
    assert_eq!(scene.agents[&child].parent_id, Some(parent));
}

/// A gated Task, raised in the order the `approve-hermetic` recording writes a
/// gated call: its block, then its approval request, then its outcome, all in
/// one transcript. The outcome so meets a Task already in flight.
fn a_raised_task_wait() -> (Reducer, SceneState, AgentId, SystemTime) {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts(HOOK_AND_TRANSCRIPT, "gated-task");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_as_at(&mut r, &mut scene, id, HOOK_AND_TRANSCRIPT, t0);
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("T"),
        Some("Agent"),
        t0,
        Transport::Jsonl,
    );
    user_action_request_for(
        &mut r,
        &mut scene,
        id,
        "task",
        Some("T"),
        t0,
        Transport::Jsonl,
    );
    (r, scene, id, t0 + Duration::from_secs(2))
}

/// Though a call of its parent's started after it.
#[test]
fn an_approved_task_call_delegates_again() {
    let (mut r, mut scene, id, answered) = a_raised_task_wait();
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("y"),
        Some("Bash: ls"),
        answered,
        Transport::Jsonl,
    );
    r.apply(
        &mut scene,
        AgentEvent::UserActionResolved {
            agent_id: id,
            by: Resolution::Approved("T".into()),
        },
        answered,
        Transport::Jsonl,
    );
    assert_delegating(&scene, id, "the approval's resume lifts the wait");
}

#[test]
fn a_denied_task_call_lifts_its_wait() {
    let (mut r, mut scene, id, answered) = a_raised_task_wait();
    tool_use_end(
        &mut r,
        &mut scene,
        id,
        Some("T"),
        answered,
        Transport::Jsonl,
    );
    assert!(
        !matches!(
            scene.agents[&id].state,
            ActivityState::RequiresAction { .. }
        ),
        "the denial left the wait standing"
    );
}

/// The same transport's replay of a dispatch already in flight, under a prompt
/// that named no call and so takes the agent's next start: it answers nothing.
#[test]
fn a_replayed_task_start_answers_no_prompt_that_did_not_name_it() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts(HOOK_AND_TRANSCRIPT, "keyless-wait");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_as_at(&mut r, &mut scene, id, HOOK_AND_TRANSCRIPT, t0);
    let task = |r: &mut Reducer, scene: &mut SceneState, at| {
        tool_use_start(r, scene, id, Some("T"), Some("Agent"), at, Transport::Jsonl);
    };
    task(&mut r, &mut scene, t0);
    // A second call in flight, so the prompt binds neither by deduction.
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("x"),
        Some("bash: ls"),
        t0,
        Transport::Jsonl,
    );
    user_action_request(&mut r, &mut scene, id, "permission", t0, Transport::Jsonl);
    task(&mut r, &mut scene, t0 + Duration::from_secs(2));
    assert!(matches!(
        scene.agents[&id].state,
        ActivityState::RequiresAction { .. }
    ));
}

/// `payloads` decoded by the real hook decoder and folded in order, a second
/// apart: the parent's activity, and how many calls it counted.
fn fold_hooks(payloads: &[serde_json::Value]) -> (ActivityState, u32) {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for (n, v) in (0u64..).zip(payloads) {
        let at = t0 + Duration::from_secs(n);
        apply_hook_payload(&mut r, &mut scene, v.clone(), at);
    }
    assert_eq!(scene.agents.len(), 1, "one session's hooks");
    let slot = scene.agents.values().next().expect("the parent");
    (slot.state.clone(), slot.tool_call_count)
}

/// A gated dispatch whose gate is decoded before its start (#242) ends as the
/// start-then-gate order does, on kimi (`PermissionRequest`, then the approval)
/// and on dsh (`approval_asked`, then the approval).
#[test]
fn a_gated_dispatch_decoded_before_its_start_ends_as_in_order() {
    let kimi = |event: &str, call: &str, tool: &str| {
        json!({"hook_event_name": event, "session_id": "s-kimi", "cwd": "/repo",
               "_pixtuoid_source": "kimi", "tool_name": tool, "tool_input": {},
               "tool_call_id": call, "decision": "approved"})
    };
    let dsh = |ty: &str, extra: serde_json::Value| {
        let mut v = json!({"type": ty, "sessionId": "s-dsh", "cwd": "/repo",
                           "_pixtuoid_source": "dsh"});
        v.as_object_mut()
            .expect("an object")
            .extend(extra.as_object().expect("an object").clone());
        v
    };
    let dsh_call = json!({"callId": "T", "toolName": "subagent"});
    let dsh_ask = json!({"id": "a1", "callId": "T", "toolName": "subagent"});
    let (mut want, mut got) = (Vec::new(), Vec::new());
    for (what, start, dispatch, gate, after) in [
        (
            "kimi",
            kimi("SessionStart", "", ""),
            kimi("PreToolUse", "T", "Agent"),
            kimi("PermissionRequest", "T", "Agent"),
            kimi("PermissionResult", "T", "Agent"),
        ),
        (
            "dsh",
            dsh("session_start", json!({})),
            dsh("tool_call", dsh_call.clone()),
            dsh("approval_asked", dsh_ask),
            dsh("approval_decided", json!({"id": "a1"})),
        ),
    ] {
        let in_order = fold_hooks(&[start.clone(), dispatch.clone(), gate.clone(), after.clone()]);
        assert_eq!(
            in_order.0.clone(),
            ActivityState::Running {
                item: Some(ToolUse {
                    tool_use_id: Some("T".into()),
                    tool: CalledTool::Detail(ToolDetail::Task),
                }),
            },
            "{what}: premise"
        );
        want.push((what, in_order));
        got.push((what, fold_hooks(&[start, gate, dispatch, after])));
    }
    assert_eq!(got, want);
}

/// One call can ask twice (the opencode and dsh decoders have the sources), and
/// each question is answered by the reply that names it, or by the end of the
/// call it asks about.
#[test]
fn each_question_of_a_call_is_answered_by_its_own_reply_or_the_calls_end() {
    type Payload = Box<dyn Fn(&str) -> serde_json::Value>;
    let opencode = |ty: &'static str, data: fn(&str) -> serde_json::Value| -> Payload {
        Box::new(move |id| {
            let mut data = data(id);
            data["sessionID"] = json!("ses_1");
            json!({"type": ty, "turn": 1, "data": data, "_pixtuoid_source": "opencode"})
        })
    };
    let dsh = |ty: &'static str, data: fn(&str) -> serde_json::Value| -> Payload {
        Box::new(move |id| {
            let mut v = data(id);
            v["type"] = json!(ty);
            v["sessionId"] = json!("s-dsh");
            v["_pixtuoid_source"] = json!("dsh");
            v
        })
    };
    for (what, open, start, ask, reply, end) in [
        (
            "opencode",
            opencode("session.execution.started", |_| json!({})),
            opencode(
                "session.tool.input.started",
                |c| json!({"assistantMessageID": "msg_1", "id": c, "name": "shell"}),
            ),
            opencode(
                "permission.asked",
                |q| json!({"id": q, "action": "shell", "source": {"messageID": "msg_1", "id": "T"}}),
            ),
            opencode("permission.replied", |q| json!({"requestID": q})),
            opencode(
                "session.tool.failed",
                |c| json!({"assistantMessageID": "msg_1", "id": c}),
            ),
        ),
        (
            "dsh",
            dsh("session_start", |_| json!({"cwd": "/repo"})),
            dsh("tool_call", |c| json!({"callId": c, "toolName": "bash"})),
            dsh(
                "approval_asked",
                |q| json!({"id": q, "callId": "T", "toolName": "bash"}),
            ),
            dsh("approval_decided", |q| json!({"id": q})),
            dsh("tool_result", |c| json!({"callId": c})),
        ),
    ] {
        let after = |rest: &[serde_json::Value]| {
            let mut payloads = vec![open(""), start("T")];
            payloads.extend_from_slice(rest);
            fold_hooks(&payloads).0
        };
        let waits = |s: &ActivityState| matches!(s, ActivityState::RequiresAction { .. });
        let runs_t = |s: &ActivityState| {
            matches!(s, ActivityState::Running { item: Some(item) }
                if item.tool_use_id.as_deref().is_some_and(|id| id.ends_with('T')))
        };
        for (rest, asks) in [
            (vec![ask("q1")], true),
            (vec![ask("q1"), reply("q1")], false),
            (vec![ask("q1"), reply("q1"), ask("q2")], true),
            (vec![ask("q1"), reply("q1"), ask("q2"), reply("q2")], false),
            (vec![ask("q1"), ask("q2"), reply("q1")], true),
            (vec![ask("q1"), ask("q2"), reply("q1"), reply("q2")], false),
        ] {
            let got = after(&rest);
            let want = if asks { waits(&got) } else { runs_t(&got) };
            assert!(want, "{what}, asks: {asks}: {got:?} after {rest:?}");
        }
        // The listener serves hooks concurrently, so the ask can come last.
        for over in [[ask("q1"), end("T")], [end("T"), ask("q1")]] {
            let got = after(&over);
            assert!(!waits(&got) && !runs_t(&got), "{what}: {got:?}");
        }
    }
}

/// CodeWhale's word that a wait is over names no call, and nor does the wait,
/// so it answers however many calls are open, and starts nothing where none
/// waited: it opens each turn too (`codewhale/fixtures/tool-run-hermetic`).
#[test]
fn an_answer_naming_no_call_answers_whatever_waits() {
    let hook = |event: &str, call: &str| {
        json!({"event": event, "session_id": "sess_1", "cwd": "/repo", "tool": "bash",
               "tool_args": "{}", "tool_call_id": call, "_pixtuoid_source": "codewhale"})
    };
    let before = |call| hook("tool_call_before", call);
    let after = |rest: &[serde_json::Value]| fold_hooks(rest).0;
    let waits = |s: &ActivityState| matches!(s, ActivityState::RequiresAction { .. });
    let (wait, busy) = (hook("waiting_for_user", ""), hook("session_busy", ""));
    for calls in [vec!["T"], vec!["S", "T"]] {
        let mut payloads: Vec<_> = calls.iter().map(|c| before(c)).collect();
        payloads.push(wait.clone());
        assert!(waits(&after(&payloads)), "{calls:?} wait");
        payloads.push(busy.clone());
        let resumed = after(&payloads);
        assert!(
            matches!(&resumed, ActivityState::Running { item: Some(item) }
                if item.tool_use_id.as_deref() == Some("T")),
            "{calls:?} resume: {resumed:?}"
        );
    }
    let opened = after(&[hook("session_start", ""), busy]);
    assert!(matches!(opened, ActivityState::Idle), "{opened:?}");
}
