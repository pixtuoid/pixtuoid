use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use pixtuoid_core::AgentId;
use pixtuoid_core::harness::sweep_through;
use pixtuoid_core::source::{AgentEvent, Transport};
use pixtuoid_core::state::SceneState;
use pixtuoid_core::state::reducer::{
    CHILD_END_GATE_TTL, CHILD_END_RELINK_TTL, Reducer, STRAGGLER_TTL,
};

use crate::{
    HOOK_AND_TRANSCRIPT, apply_hook_payload, cc_notice, delegating_pair, identity,
    keyed_turn_end_event, proof_of_life, sess_end, start_as_at, start_at, tool_use_end,
    tool_use_start, turn_end, turn_start_event,
};

#[test]
fn a_hook_session_ends_straggler_window_is_its_own_id_alone() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "exited-invisible");
    let other = AgentId::from_parts("claude-code", "still-alive");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let trailing = t0 + Duration::from_millis(50);

    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);
    identity(&mut r, &mut scene, other, "claude-code", trailing);
    assert!(
        scene.agents.contains_key(&other),
        "the straggler window must be per-id, not a global registration gate"
    );
}

/// For an ended root, the [`STRAGGLER_TTL`] window is the only guard on a hook's
/// `Identity`, and past it the id registers again: nothing short of the
/// gateway's death ends it, and hermes's short idle reap is off, so a turn
/// finishing after the user rotates
/// with `/new` leaves the outgoing id on the floor until the
/// [`STALE_IDLE_TIMEOUT`](pixtuoid_core::state::reducer::STALE_IDLE_TIMEOUT)
/// sweep. A bare turn end, carrying no identity, registers nothing.
#[test]
fn past_the_straggler_window_only_an_identity_re_registers() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let ended = AgentId::from_parts("hermes", "turn-after-finalize");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let past = t0 + STRAGGLER_TTL + Duration::from_secs(1);

    sess_end(&mut r, &mut scene, ended, false, t0, Transport::Hook);
    turn_end(&mut r, &mut scene, ended, past, Transport::Hook);
    assert!(
        !scene.agents.contains_key(&ended),
        "a bare TurnEnd registered"
    );
    identity(&mut r, &mut scene, ended, "hermes", past);
    assert!(
        scene.agents.contains_key(&ended),
        "an Identity past the TTL"
    );
}

#[test]
fn jsonl_child_session_start_within_the_straggler_window_is_gated_too() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let parent = AgentId::from_parts(HOOK_AND_TRANSCRIPT, "parent-sess");
    let child = AgentId::from_parts(HOOK_AND_TRANSCRIPT, "agent-late-file");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    start_as_at(&mut r, &mut scene, parent, HOOK_AND_TRANSCRIPT, t0);
    sess_end(&mut r, &mut scene, child, true, t0, Transport::Hook);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: child,
            source: HOOK_AND_TRANSCRIPT.into(),
            session_id: "agent-late-file".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(parent),
        },
        t0 + Duration::from_millis(200),
        Transport::Jsonl,
    );
    assert!(
        !scene.agents.contains_key(&child),
        "a JSONL child SessionStart racing its own hook Stop must not register"
    );
}

#[test]
fn non_child_session_end_alone_gates_a_parented_start() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let parent = AgentId::from_parts("claude-code", "parent-sess");
    let child = AgentId::from_parts("claude-code", "agent-nonchild-end");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    start_at(&mut r, &mut scene, parent, t0);
    sess_end(&mut r, &mut scene, child, false, t0, Transport::Hook);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: child,
            source: "claude-code".into(),
            session_id: "agent-nonchild-end".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(parent),
        },
        t0 + Duration::from_millis(200),
        Transport::Hook,
    );
    assert!(
        !scene.agents.contains_key(&child),
        "an as_child: false end arms ONLY the 5s #242 straggler window — that gate \
         alone must block the parented Start inside the TTL"
    );
}

#[test]
fn child_session_start_past_the_straggler_window_registers() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let parent = AgentId::from_parts("claude-code", "parent-sess");
    let child = AgentId::from_parts("claude-code", "agent-recycled");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    start_at(&mut r, &mut scene, parent, t0);
    sess_end(&mut r, &mut scene, child, true, t0, Transport::Hook);
    let past = t0 + CHILD_END_GATE_TTL + Duration::from_secs(1);
    sweep_through(&mut r, &mut scene, t0, past);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: child,
            source: "claude-code".into(),
            session_id: "agent-recycled".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(parent),
        },
        past,
        Transport::Hook,
    );
    assert!(
        scene.agents.contains_key(&child),
        "past the end gate a child SessionStart is a fresh registration"
    );
}

#[test]
fn a_parentless_session_start_inside_the_straggler_window_still_registers() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("reasonix", "/Users/dev/proj");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "reasonix".into(),
            session_id: "/Users/dev/proj".into(),
            cwd: PathBuf::from("/Users/dev/proj"),
            parent_id: None,
        },
        t0 + Duration::from_millis(20),
        Transport::Hook,
    );
    assert!(
        scene.agents.contains_key(&id),
        "a parentless SessionStart must register straight through a fresh \
         straggler window (the Reasonix resurrect)"
    );
}

const OMP_ROOT_FILE: &str = "/h/.omp/agent/sessions/-repo/2026-08-30T01-00-00-000Z_01a00000-0000-7000-8000-0000000000aa.jsonl";
const OMP_CHILD_FILE: &str = "/h/.omp/agent/sessions/-repo/2026-08-30T01-00-00-000Z_01a00000-0000-7000-8000-0000000000aa/Alpha.jsonl";

fn ended_omp_child(r: &mut Reducer, scene: &mut SceneState) -> (AgentId, AgentId, SystemTime) {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    use serde_json::json;
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let start = |sess: &str, file: &str| {
        json!({
            "type": "session_start", "sessionFile": file,
            "sessionId": sess, "cwd": "/repo", "_pixtuoid_source": "omp",
        })
    };
    apply_hook_payload(r, scene, start("x", OMP_ROOT_FILE), t0);
    let root = *scene.agents.keys().next().expect("the root registered");
    apply_hook_payload(
        r,
        scene,
        start("y", OMP_CHILD_FILE),
        t0 + Duration::from_secs(1),
    );
    let child = *scene
        .agents
        .keys()
        .find(|id| {
            scene.agents[id].session_id.contains("alpha")
                || scene.agents[id].session_id.contains("Alpha")
        })
        .expect("child registered");
    let stop = t0 + Duration::from_secs(2);
    apply_hook_payload(
        r,
        scene,
        json!({
            "type": "session_shutdown", "sessionFile": OMP_CHILD_FILE,
            "sessionId": "y", "cwd": "/repo", "_pixtuoid_source": "omp",
        }),
        stop,
    );
    r.tick(scene, stop + EXIT_GRACE_WINDOW + Duration::from_secs(1));
    assert!(!scene.agents.contains_key(&child), "child GC'd");
    (root, child, stop)
}

fn omp_transcript_start(
    r: &mut Reducer,
    scene: &mut SceneState,
    (root, child): (AgentId, AgentId),
    at: SystemTime,
) {
    r.apply(
        scene,
        AgentEvent::SessionStart {
            agent_id: child,
            source: "omp".into(),
            session_id: "y".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(root),
        },
        at,
        Transport::Jsonl,
    );
}

/// omp's bridge forwards each event live, with no buffer or replay
/// (install/omp_extension.ts), so a hook `session_start` 30 s after the child's
/// `session_shutdown` is omp starting it again; its transcript's first sight of
/// the same child inside the gate is the echo.
#[test]
fn an_omp_child_started_again_after_shutdown_is_readmitted_but_its_transcript_echo_is_not() {
    use serde_json::json;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let (root, child, stop) = ended_omp_child(&mut r, &mut scene);
    let late = stop + Duration::from_secs(30);
    omp_transcript_start(&mut r, &mut scene, (root, child), late);
    assert!(
        !scene.agents.contains_key(&child),
        "the transcript's late first sight of the ended child registered"
    );
    apply_hook_payload(
        &mut r,
        &mut scene,
        json!({
            "type": "session_start", "sessionFile": OMP_CHILD_FILE,
            "sessionId": "y", "cwd": "/repo", "_pixtuoid_source": "omp",
        }),
        late,
    );
    assert!(
        scene.agents.get(&child).and_then(|s| s.parent_id) == Some(root),
        "omp's live session_start was refused, or readmitted parentless"
    );
}

/// A claude-code child that started under its parent, ended on its notice and
/// was GC'd: its lifecycle remembers it. Returns the parent, the child and
/// when its notice landed.
fn ended_child(r: &mut Reducer, scene: &mut SceneState) -> (AgentId, AgentId, SystemTime) {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    use serde_json::json;
    let parent = AgentId::from_parts("claude-code", "01000000-0000-7000-8000-0000000000cc");
    let child = AgentId::from_parts("claude-code", "agent-a0000000000000001");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    apply_hook_payload(
        r,
        scene,
        json!({
            "hook_event_name": "SessionStart",
            "session_id": "01000000-0000-7000-8000-0000000000cc",
            "_pixtuoid_source": "claude-code",
            "cwd": "/repo",
        }),
        t0,
    );
    apply_hook_payload(
        r,
        scene,
        json!({
            "hook_event_name": "SubagentStart",
            "session_id": "01000000-0000-7000-8000-0000000000cc",
            "agent_id": "a0000000000000001",
            "cwd": "/repo",
            "_pixtuoid_source": "claude-code",
        }),
        t0 + Duration::from_secs(1),
    );
    assert!(scene.agents.contains_key(&child), "child registered");
    let noticed = t0 + Duration::from_secs(2);
    cc_notice(
        r,
        scene,
        "01000000-0000-7000-8000-0000000000cc",
        "a0000000000000001",
        noticed,
    );
    r.tick(scene, noticed + EXIT_GRACE_WINDOW + Duration::from_secs(1));
    assert!(!scene.agents.contains_key(&child), "child GC'd");
    (parent, child, noticed)
}

/// A transcript's late first sight of a child that already ended is its echo
/// (#244); a hook start is not (`a_resumed_subagent_past_its_exit_is_readmitted_under_its_parent`).
#[test]
fn a_late_transcript_restart_of_an_ended_child_is_gated_by_the_child_end_gate() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let (root, child, stop) = ended_omp_child(&mut r, &mut scene);
    let ids = (root, child);
    omp_transcript_start(&mut r, &mut scene, ids, stop + Duration::from_secs(30));
    assert!(
        !scene.agents.contains_key(&child),
        "a late transcript restart of an ENDED child inside the end gate must not re-register a phantom"
    );
    let past = stop + CHILD_END_GATE_TTL + Duration::from_secs(1);
    sweep_through(&mut r, &mut scene, stop, past);
    omp_transcript_start(&mut r, &mut scene, ids, past);
    assert!(
        scene.agents.contains_key(&child),
        "past CHILD_END_GATE_TTL the registration resumes"
    );
}

/// The watcher reads nothing while the machine sleeps, so its late first sight
/// of an ended child comes that much later, and so does the child's next turn.
#[test]
fn a_sleep_ages_no_childs_end() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let (root, child, stop) = ended_omp_child(&mut r, &mut scene);
    let shut = stop + Duration::from_secs(20);
    sweep_through(&mut r, &mut scene, stop, shut);
    let woke = shut + CHILD_END_RELINK_TTL;
    omp_transcript_start(&mut r, &mut scene, (root, child), woke);
    assert!(!scene.agents.contains_key(&child));
    let turn = woke + CHILD_END_GATE_TTL;
    sweep_through(&mut r, &mut scene, woke, turn);
    identity(&mut r, &mut scene, child, "omp", turn);
    let parent = scene.agents.get(&child).map(|slot| slot.parent_id);
    assert_eq!(parent, Some(Some(root)));
}

/// A reasonix child its parent's dispatch return walked out (b1) and the sweep
/// removed, so its end is only inferred. Returns the parent, the child
/// and the time it was gone.
fn walked_out_child(r: &mut Reducer, scene: &mut SceneState) -> (AgentId, AgentId, SystemTime) {
    use pixtuoid_core::state::reducer::{B1_CASCADE_GRACE, EXIT_GRACE_WINDOW};
    let parent = AgentId::from_parts("reasonix", "root");
    let child = AgentId::from_parts("reasonix", "root:subagent:call_1");
    let session_start = |agent_id, parent_id| AgentEvent::SessionStart {
        agent_id,
        source: "reasonix".into(),
        session_id: "s".into(),
        cwd: PathBuf::from("/repo"),
        parent_id,
    };
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let at = |s| t0 + Duration::from_secs(s);
    r.apply(scene, session_start(parent, None), at(0), Transport::Hook);
    tool_use_start(
        r,
        scene,
        parent,
        None,
        Some("Agent"),
        at(1),
        Transport::Hook,
    );
    r.apply(
        scene,
        session_start(child, Some(parent)),
        at(2),
        Transport::Hook,
    );
    tool_use_end(r, scene, parent, None, at(3), Transport::Hook);
    let gone = at(3) + B1_CASCADE_GRACE + EXIT_GRACE_WINDOW + Duration::from_secs(1);
    r.tick(scene, at(3) + B1_CASCADE_GRACE);
    r.tick(scene, gone);
    assert!(
        !scene.agents.contains_key(&child),
        "the return walked it out"
    );
    (parent, child, gone)
}

/// A claude-code child the stale sweep removed under a parent that lives, so its
/// end is only inferred, on a source with a transcript. Returns the time it was
/// gone.
fn idled_out_child(
    r: &mut Reducer,
    scene: &mut SceneState,
    [parent, child]: [AgentId; 2],
    since: SystemTime,
) -> SystemTime {
    use pixtuoid_core::state::reducer::{EXIT_GRACE_WINDOW, STALE_IDLE_TIMEOUT};
    turn_end(r, scene, parent, since, Transport::Hook);
    let stale = since + STALE_IDLE_TIMEOUT;
    sweep_through(r, scene, since, stale);
    proof_of_life(r, scene, parent, stale, Transport::Jsonl);
    let left = stale + Duration::from_secs(1);
    r.tick(scene, left);
    let gone = left + EXIT_GRACE_WINDOW + Duration::from_secs(1);
    r.tick(scene, gone);
    assert!(!scene.agents.contains_key(&child), "the sweep removed it");
    assert_eq!(scene.agents[&parent].exiting_at, None, "its parent lives");
    gone
}

/// An end pixtuoid only inferred (its slot removed with no end of its own)
/// is a guess a later hook from the child disproves: a child a sibling
/// dispatch's return walked out. A transcript first-sight can be a replay, and a
/// parent that is gone re-admits nothing.
#[test]
fn a_hook_start_re_admits_a_child_whose_end_was_only_inferred() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let session_start = |agent_id, parent_id| AgentEvent::SessionStart {
        agent_id,
        source: "reasonix".into(),
        session_id: "s".into(),
        cwd: PathBuf::from("/repo"),
        parent_id,
    };

    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let (parent, child, gone) = walked_out_child(&mut r, &mut scene);
    let back = gone + Duration::from_secs(1);
    r.apply(
        &mut scene,
        session_start(child, Some(parent)),
        back,
        Transport::Hook,
    );
    assert_eq!(
        scene.agents.get(&child).map(|s| s.parent_id),
        Some(Some(parent)),
        "a hook proves the walked-out child alive"
    );

    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let (parent, child) = delegating_pair(&mut r, &mut scene, "idled-out", t0);
    let gone = idled_out_child(&mut r, &mut scene, [parent, child], t0);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: child,
            source: "claude-code".into(),
            session_id: "c".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(parent),
        },
        gone + Duration::from_secs(1),
        Transport::Jsonl,
    );
    assert!(
        !scene.agents.contains_key(&child),
        "a first-sight can be a replay"
    );

    // Its parent exiting, then removed.
    for after in [
        Duration::from_secs(1),
        EXIT_GRACE_WINDOW + Duration::from_secs(1),
    ] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        let (parent, child, gone) = walked_out_child(&mut r, &mut scene);
        sess_end(&mut r, &mut scene, parent, false, gone, Transport::Hook);
        let back = gone + after;
        r.tick(&mut scene, back);
        r.apply(
            &mut scene,
            session_start(child, Some(parent)),
            back,
            Transport::Hook,
        );
        assert!(
            !scene.agents.contains_key(&child),
            "its parent is gone ({after:?})"
        );
    }
}

/// A hook that leads with Identity brings back a child whose end was only
/// inferred as a start does, under the parent it remembers.
#[test]
fn an_identity_re_admits_an_inferred_child_under_its_parent() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let (parent, child, gone) = walked_out_child(&mut r, &mut scene);
    identity(
        &mut r,
        &mut scene,
        child,
        "reasonix",
        gone + Duration::from_secs(1),
    );
    assert_eq!(
        scene.agents.get(&child).map(|s| s.parent_id),
        Some(Some(parent))
    );
}

/// A re-admission takes its parent through the #240 cycle refusal: under
/// a parent since re-parented onto it, the child comes back parentless.
#[test]
fn a_readmission_under_a_parent_that_would_close_a_cycle_comes_back_parentless() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let (parent, child, gone) = walked_out_child(&mut r, &mut scene);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: parent,
            source: "reasonix".into(),
            session_id: "s".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(child),
        },
        gone,
        Transport::Hook,
    );
    assert_eq!(scene.agents[&parent].parent_id, Some(child), "precondition");
    identity(
        &mut r,
        &mut scene,
        child,
        "reasonix",
        gone + Duration::from_secs(1),
    );
    assert_eq!(scene.agents.get(&child).map(|s| s.parent_id), Some(None));
}

/// A re-admission records its link, so its next end restarts the gate's clock: a
/// late transcript echo of that end is refused like any child's.
#[test]
fn a_readmitted_childs_next_end_gates_from_that_end() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let (parent, child) = delegating_pair(&mut r, &mut scene, "readmitted", t0);
    let gone = idled_out_child(&mut r, &mut scene, [parent, child], t0);
    let back = gone + Duration::from_secs(1);
    identity(&mut r, &mut scene, child, "claude-code", back);
    assert!(scene.agents.contains_key(&child), "re-admitted");

    let swept = idled_out_child(&mut r, &mut scene, [parent, child], back);
    assert!(
        swept > gone + CHILD_END_GATE_TTL,
        "premise: the first end's gate is over"
    );
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: child,
            source: "claude-code".into(),
            session_id: "c".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(parent),
        },
        swept + CHILD_END_GATE_TTL - Duration::from_secs(1),
        Transport::Jsonl,
    );
    assert!(
        !scene.agents.contains_key(&child),
        "the second end's echo registered"
    );
}

/// A child's own SessionEnd is its CLI's word whether or not the decoder can
/// say `as_child` (opencode's `session.deleted`): a hook payload (its
/// `Identity` and call) inside its straggler window stays refused; one past it
/// readmits under its parent.
#[test]
fn a_known_childs_own_end_is_reported_without_as_child() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let parent = AgentId::from_parts("opencode", "parent");
    let child = AgentId::from_parts("opencode", "child");
    let session_start = |agent_id, parent_id| AgentEvent::SessionStart {
        agent_id,
        source: "opencode".into(),
        session_id: "s".into(),
        cwd: PathBuf::from("/repo"),
        parent_id,
    };
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    r.apply(&mut scene, session_start(parent, None), t0, Transport::Hook);
    let born = t0 + Duration::from_secs(1);
    r.apply(
        &mut scene,
        session_start(child, Some(parent)),
        born,
        Transport::Hook,
    );
    let end = t0 + Duration::from_secs(2);
    sess_end(&mut r, &mut scene, child, false, end, Transport::Hook);
    let gone = end + EXIT_GRACE_WINDOW + Duration::from_millis(10);
    r.tick(&mut scene, gone);
    assert!(gone < end + STRAGGLER_TTL);
    let straggle = |r: &mut Reducer, scene: &mut SceneState, at| {
        identity(r, scene, child, "opencode", at);
        tool_use_start(r, scene, child, None, Some("read"), at, Transport::Hook);
    };
    straggle(&mut r, &mut scene, gone);
    assert!(
        !scene.agents.contains_key(&child),
        "a straggler of the reported end registered"
    );
    straggle(
        &mut r,
        &mut scene,
        end + STRAGGLER_TTL + Duration::from_millis(1),
    );
    assert_eq!(
        scene.agents.get(&child).and_then(|s| s.parent_id),
        Some(parent)
    );
}

/// Inside the end gate, a hook's `Identity` of an ended child readmits it under
/// its remembered parent; with that parent gone it registers nothing.
#[test]
fn inside_the_end_gate_an_identity_readmits_an_ended_child_only_under_its_parent() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    for parent_left in [false, true] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        let (parent, child, stop) = ended_child(&mut r, &mut scene);
        if parent_left {
            sess_end(&mut r, &mut scene, parent, false, stop, Transport::Hook);
            r.tick(
                &mut scene,
                stop + EXIT_GRACE_WINDOW + Duration::from_secs(1),
            );
        }
        identity(
            &mut r,
            &mut scene,
            child,
            "reasonix",
            stop + Duration::from_secs(30),
        );
        let readmitted = scene.agents.get(&child).map(|s| s.parent_id);
        let want = (!parent_left).then_some(Some(parent));
        assert_eq!(readmitted, want, "parent_left={parent_left}");
    }
}

/// A grok hook payload, the shape its recorded subagent run carries: a prompt
/// names its turn.
fn grok_hook(event: &str, session: &str) -> serde_json::Value {
    let mut v = serde_json::json!({
        "hookEventName": event, "sessionId": session, "workspaceRoot": "/repo",
        "_pixtuoid_source": "grok",
    });
    if event == "user_prompt_submit" {
        v["promptId"] = format!("{session}-prompt").into();
    }
    v
}

/// A grok child started under its parent, in the recorded run's hook order.
/// Returns the parent, the child's session id, the child and its start.
fn linked_grok_child(
    r: &mut Reducer,
    scene: &mut SceneState,
) -> (AgentId, &'static str, AgentId, SystemTime) {
    let parent = AgentId::from_parts("grok", "parent-sess");
    let child_sess = "02000000-0000-7000-8000-0000000000cd";
    let child = AgentId::from_parts("grok", child_sess);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    apply_hook_payload(r, scene, grok_hook("user_prompt_submit", "parent-sess"), t0);
    let mut start = grok_hook("subagent_start", "parent-sess");
    start["subagentId"] = child_sess.into();
    let started = t0 + Duration::from_secs(1);
    apply_hook_payload(r, scene, start, started);
    assert_eq!(
        scene.agents.get(&child).map(|s| s.parent_id),
        Some(Some(parent)),
        "first life: child registered with the parent link"
    );
    (parent, child_sess, child, started)
}

/// A [`linked_grok_child`] that then ended and was GC'd; returns its end in
/// place of its start.
fn ended_grok_child(
    r: &mut Reducer,
    scene: &mut SceneState,
) -> (AgentId, &'static str, AgentId, SystemTime) {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let (parent, child_sess, child, started) = linked_grok_child(r, scene);
    let end = started + Duration::from_secs(1);
    apply_hook_payload(r, scene, grok_hook("session_end", child_sess), end);
    r.tick(scene, end + EXIT_GRACE_WINDOW + Duration::from_secs(1));
    assert!(!scene.agents.contains_key(&child), "child GC'd");
    (parent, child_sess, child, end)
}

/// A grok child's next `user_prompt_submit` names no parent: inside the end
/// gate it is the CLI starting the child again, readmitted under its
/// remembered parent.
#[test]
fn a_grok_childs_parentless_next_start_is_readmitted_under_its_remembered_parent() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let (parent, child_sess, child, end) = ended_grok_child(&mut r, &mut scene);
    apply_hook_payload(
        &mut r,
        &mut scene,
        grok_hook("user_prompt_submit", child_sess),
        end + Duration::from_secs(20),
    );
    assert_eq!(
        scene.agents.get(&child).map(|s| s.parent_id),
        Some(Some(parent)),
        "the child's next turn was refused or orphaned"
    );
}

/// A linked grok child the stale sweep walks out, under a live parent, revives
/// in place on its next `user_prompt_submit`, though that names no parent.
#[test]
fn a_walking_out_grok_childs_parentless_next_start_revives_it_under_its_parent() {
    use pixtuoid_core::state::reducer::{EXIT_GRACE_WINDOW, STALE_SHORT_IDLE_TIMEOUT};
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let (parent, child_sess, child, started) = linked_grok_child(&mut r, &mut scene);
    let mut running = grok_hook("pre_tool_use", "parent-sess");
    running["toolName"] = "read_file".into();
    apply_hook_payload(&mut r, &mut scene, running, started);
    let sweep = started + STALE_SHORT_IDLE_TIMEOUT + Duration::from_secs(1);
    sweep_through(&mut r, &mut scene, started, sweep);
    assert!(scene.agents[&parent].exiting_at.is_none(), "parent swept");
    assert!(scene.agents[&child].exiting_at.is_some(), "child not swept");

    apply_hook_payload(
        &mut r,
        &mut scene,
        grok_hook("user_prompt_submit", child_sess),
        sweep + EXIT_GRACE_WINDOW / 2,
    );
    let slot = &scene.agents[&child];
    assert!(
        slot.exiting_at.is_none(),
        "the child's next turn left it walking out"
    );
    assert_eq!(slot.parent_id, Some(parent));
}

/// A watcher's first sight under a row that extracts no parent is parentless,
/// so its late one of an ended child, inside the end gate, is still the dead
/// child's echo (#244).
#[test]
fn an_ended_childs_late_parentless_first_sight_is_refused() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let (_, child_sess, child, end) = ended_grok_child(&mut r, &mut scene);
    let first_sight = end + STRAGGLER_TTL + Duration::from_secs(1);
    assert!(first_sight < end + CHILD_END_GATE_TTL);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: child,
            source: "grok".into(),
            session_id: child_sess.into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        first_sight,
        Transport::Jsonl,
    );
    assert!(
        !scene.agents.contains_key(&child),
        "the ended child's late first sight came back"
    );
}

/// Past the end gate, a grok child's tool hook decoded ahead of its turn's
/// `user_prompt_submit` registers the child under its remembered parent too.
#[test]
fn a_grok_childs_tool_hook_past_the_end_gate_registers_under_its_remembered_parent() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let (parent, child_sess, child, end) = ended_grok_child(&mut r, &mut scene);
    let mut tool = grok_hook("pre_tool_use", child_sess);
    tool["toolName"] = "read_file".into();
    let past = end + CHILD_END_GATE_TTL + Duration::from_secs(1);
    sweep_through(&mut r, &mut scene, end, past);
    apply_hook_payload(&mut r, &mut scene, tool, past);
    assert_eq!(
        scene.agents.get(&child).map(|s| s.parent_id),
        Some(Some(parent)),
        "the child's next turn came back an orphan"
    );
}

#[test]
fn a_multi_turn_child_idle_past_the_end_gate_still_revives_adopted_not_orphaned() {
    use pixtuoid_core::state::reducer::{CHILD_END_RELINK_TTL, EXIT_GRACE_WINDOW};
    use serde_json::json;
    for transport in [Transport::Jsonl, Transport::Hook] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        let parent = AgentId::from_parts("codex", "parent-sess");
        let child_uuid = "02000000-0000-7000-8000-0000000000ce";
        let child = AgentId::from_parts("codex", child_uuid);
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

        apply_hook_payload(
            &mut r,
            &mut scene,
            json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "parent-sess",
                "_pixtuoid_source": "codex",
                "cwd": "/repo",
            }),
            t0,
        );
        apply_hook_payload(
            &mut r,
            &mut scene,
            json!({
                "hook_event_name": "SubagentStart",
                "session_id": "parent-sess",
                "agent_id": child_uuid,
                "cwd": "/repo",
                "_pixtuoid_source": "codex",
            }),
            t0 + Duration::from_secs(1),
        );
        let end = t0 + Duration::from_secs(2);
        line(
            &mut r,
            &mut scene,
            keyed_turn_end_event(child, CodexTurns::T1),
            end,
        );
        r.tick(&mut scene, end + EXIT_GRACE_WINDOW + Duration::from_secs(1));
        assert!(
            !scene.agents.contains_key(&child),
            "child GC'd ({transport:?})"
        );

        let revival = end + CHILD_END_GATE_TTL + Duration::from_secs(1);
        sweep_through(&mut r, &mut scene, end, revival);
        let start = |agent_id| AgentEvent::SessionStart {
            agent_id,
            source: "codex".into(),
            session_id: child_uuid.into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        };
        r.apply(&mut scene, start(child), revival, transport);
        assert_eq!(
            scene.agents.get(&child).map(|s| s.parent_id),
            Some(Some(parent)),
            "a child idle past the END GATE must revive ADOPTED, not orphaned ({transport:?})"
        );

        let mut scene2 = SceneState::uniform(4);
        let mut r2 = Reducer::new();
        apply_hook_payload(
            &mut r2,
            &mut scene2,
            json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": "parent-sess",
                "_pixtuoid_source": "codex",
                "cwd": "/repo",
            }),
            t0,
        );
        apply_hook_payload(
            &mut r2,
            &mut scene2,
            json!({
                "hook_event_name": "SubagentStart",
                "session_id": "parent-sess",
                "agent_id": child_uuid,
                "cwd": "/repo",
                "_pixtuoid_source": "codex",
            }),
            t0 + Duration::from_secs(1),
        );
        line(
            &mut r2,
            &mut scene2,
            keyed_turn_end_event(child, CodexTurns::T1),
            end,
        );
        r2.tick(
            &mut scene2,
            end + EXIT_GRACE_WINDOW + Duration::from_secs(1),
        );
        let forgotten = end + CHILD_END_RELINK_TTL + Duration::from_secs(1);
        sweep_through(&mut r2, &mut scene2, end, forgotten);
        r2.apply(&mut scene2, start(child), forgotten, transport);
        assert_eq!(
            scene2.agents.get(&child).map(|s| s.parent_id),
            Some(None),
            "past the relink budget the memory is gone, so the revival is parentless \
             ({transport:?}) — the retention is bounded, not a leak"
        );
    }
}

#[test]
fn an_adopted_remembered_parent_still_runs_the_cycle_filter() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let p = AgentId::from_parts("codex", "p-root");
    let x = AgentId::from_parts("codex", "x-child");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let session_start = |agent_id, sid: &str, parent_id| AgentEvent::SessionStart {
        agent_id,
        source: "codex".into(),
        session_id: sid.into(),
        cwd: PathBuf::from("/repo"),
        parent_id,
    };

    r.apply(
        &mut scene,
        session_start(p, "p-root", None),
        t0,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        session_start(x, "x-child", Some(p)),
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    sess_end(
        &mut r,
        &mut scene,
        x,
        true,
        t0 + Duration::from_secs(2),
        Transport::Hook,
    );
    r.tick(
        &mut scene,
        t0 + Duration::from_secs(2) + EXIT_GRACE_WINDOW + Duration::from_secs(1),
    );
    assert!(!scene.agents.contains_key(&x), "X GC'd");

    r.apply(
        &mut scene,
        session_start(p, "p-root", Some(x)),
        t0 + Duration::from_secs(10),
        Transport::Hook,
    );
    assert_eq!(
        scene.agents.get(&p).map(|s| s.parent_id),
        Some(Some(x)),
        "precondition: P now dangles on the dead X"
    );

    let revival = t0 + Duration::from_secs(2) + CHILD_END_GATE_TTL + Duration::from_secs(1);
    sweep_through(&mut r, &mut scene, t0 + Duration::from_secs(10), revival);
    r.apply(
        &mut scene,
        session_start(x, "x-child", None),
        revival,
        Transport::Jsonl,
    );
    let slot = scene.agents.get(&x).expect("X re-registers");
    assert_eq!(
        slot.parent_id, None,
        "an adopted remembered parent that would close a cycle must degrade to \
         parentless (the #240 filter runs on adopted links too)"
    );
}

#[test]
fn reasonix_resurrect_is_unaffected_by_another_ids_lifecycle() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let codex_parent = AgentId::from_parts("codex", "parent-sess");
    let codex_child = AgentId::from_parts("codex", "04000000-0000-7000-8000-0000000000cf");
    let rx = AgentId::from_parts("reasonix", "/Users/dev/proj");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_at(&mut r, &mut scene, codex_parent, t0);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: codex_child,
            source: "codex".into(),
            session_id: "04000000-0000-7000-8000-0000000000cf".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(codex_parent),
        },
        t0,
        Transport::Hook,
    );
    sess_end(
        &mut r,
        &mut scene,
        codex_child,
        true,
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );

    sess_end(
        &mut r,
        &mut scene,
        rx,
        false,
        t0 + Duration::from_secs(2),
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: rx,
            source: "reasonix".into(),
            session_id: "/Users/dev/proj".into(),
            cwd: PathBuf::from("/Users/dev/proj"),
            parent_id: None,
        },
        t0 + Duration::from_secs(2) + Duration::from_millis(20),
        Transport::Hook,
    );
    let slot = scene
        .agents
        .get(&rx)
        .expect("the Reasonix resurrect registers");
    assert_eq!(
        slot.parent_id, None,
        "a lifecycle record for a DIFFERENT id must never re-parent a Reasonix \
         session (its ids never get a parent link by construction)"
    );
}

/// The hook shapes a claude-code subagent's turns arrive in
/// (`claude_code/fixtures/subagent-hermetic`), around one root session.
struct CcTurns {
    root: AgentId,
    child: AgentId,
    t0: SystemTime,
}

impl CcTurns {
    const SID: &'static str = "01000000-0000-7000-8000-0000000000cc";
    const AGENT: &'static str = "a0000000000000001";

    fn new(r: &mut Reducer, scene: &mut SceneState) -> Self {
        let t = Self {
            root: AgentId::from_parts("claude-code", Self::SID),
            child: AgentId::from_parts("claude-code", &format!("agent-{}", Self::AGENT)),
            t0: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
        };
        t.hook(
            r,
            scene,
            serde_json::json!({"hook_event_name": "SessionStart"}),
            t.t0,
        );
        t
    }

    fn hook(
        &self,
        r: &mut Reducer,
        scene: &mut SceneState,
        mut v: serde_json::Value,
        at: SystemTime,
    ) {
        v["session_id"] = serde_json::json!(Self::SID);
        v["cwd"] = serde_json::json!("/repo");
        v["_pixtuoid_source"] = serde_json::json!("claude-code");
        apply_hook_payload(r, scene, v, at);
    }

    fn start(&self, r: &mut Reducer, scene: &mut SceneState, at: SystemTime) {
        let v = serde_json::json!({"hook_event_name": "SubagentStart", "agent_id": Self::AGENT,
            "agent_type": "general-purpose"});
        self.hook(r, scene, v, at);
    }

    fn notice(&self, r: &mut Reducer, scene: &mut SceneState, at: SystemTime) {
        cc_notice(r, scene, Self::SID, Self::AGENT, at);
    }

    fn tool(&self, r: &mut Reducer, scene: &mut SceneState, at: SystemTime) {
        let v = serde_json::json!({"hook_event_name": "PreToolUse", "agent_id": Self::AGENT,
            "agent_type": "general-purpose", "tool_name": "Read", "tool_use_id": "toolu_r",
            "tool_input": {"file_path": "/repo/NOTE.txt"}});
        self.hook(r, scene, v, at);
    }

    fn live(&self, scene: &SceneState) -> bool {
        scene
            .agents
            .get(&self.child)
            .is_some_and(|s| s.exiting_at.is_none())
    }
}

/// #1701: CC resumes a subagent under the same `agent_id`, a SubagentStart per
/// turn. Inside `EXIT_GRACE_WINDOW`, its exit still animating, it revives in place.
#[test]
fn a_resumed_subagent_revives_in_place_while_its_exit_animates() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    cc.start(&mut r, &mut scene, cc.t0 + Duration::from_secs(1));
    let noticed = cc.t0 + Duration::from_secs(2);
    cc.notice(&mut r, &mut scene, noticed);
    assert!(!cc.live(&scene), "its notice ends its run");
    cc.start(&mut r, &mut scene, noticed + Duration::from_millis(37));
    assert!(cc.live(&scene), "the next turn's Start revives it");
    assert_eq!(scene.agents[&cc.child].parent_id, Some(cc.root));
}

/// A subagent first seen by its own tool hook registers parentless; its
/// SubagentStart reordered after its notice is that life's, not a new turn's.
#[test]
fn an_identity_first_subagent_is_not_revived_by_its_delayed_start() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    cc.tool(&mut r, &mut scene, cc.t0 + Duration::from_secs(1));
    assert_eq!(scene.agents[&cc.child].parent_id, None, "Identity-first");
    let noticed = cc.t0 + Duration::from_secs(2);
    cc.notice(&mut r, &mut scene, noticed);
    cc.start(&mut r, &mut scene, noticed + Duration::from_millis(40));
    assert!(
        !cc.live(&scene),
        "a reordered Start revived a finished life"
    );
}

/// The delayed Start links that finished life and keeps its end, so past its
/// walkout a straggler of it is refused, and past the straggler window its next
/// turn rejoins the parent, as a linked subagent's do.
#[test]
fn an_identity_first_subagents_delayed_start_keeps_its_end_for_the_straggler_window() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    cc.tool(&mut r, &mut scene, cc.t0 + Duration::from_secs(1));
    let noticed = cc.t0 + Duration::from_secs(2);
    cc.notice(&mut r, &mut scene, noticed);
    cc.start(&mut r, &mut scene, noticed + Duration::from_millis(40));
    assert_eq!(scene.agents[&cc.child].parent_id, Some(cc.root));
    r.tick(
        &mut scene,
        noticed + EXIT_GRACE_WINDOW + Duration::from_millis(1),
    );
    assert!(
        !scene.agents.contains_key(&cc.child),
        "gone after its walkout"
    );
    cc.tool(
        &mut r,
        &mut scene,
        noticed + EXIT_GRACE_WINDOW + (STRAGGLER_TTL - EXIT_GRACE_WINDOW) / 2,
    );
    assert!(
        !scene.agents.contains_key(&cc.child),
        "a straggler re-registered the finished life"
    );
    cc.tool(&mut r, &mut scene, noticed + STRAGGLER_TTL);
    assert_eq!(
        scene.agents.get(&cc.child).map(|s| s.parent_id),
        Some(Some(cc.root)),
        "the next turn past the straggler window lost its parent"
    );
}

/// #1701 for an Identity-first subagent: past its delayed Start, the next
/// turn's Start inside the walkout revives it in place.
#[test]
fn an_identity_first_subagent_resumed_inside_its_walkout_revives_in_place() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    cc.tool(&mut r, &mut scene, cc.t0 + Duration::from_secs(1));
    let noticed = cc.t0 + Duration::from_secs(2);
    cc.notice(&mut r, &mut scene, noticed);
    cc.start(&mut r, &mut scene, noticed + Duration::from_millis(40));
    cc.start(&mut r, &mut scene, noticed + Duration::from_secs(1));
    assert!(cc.live(&scene), "the next turn's Start was refused");
    assert_eq!(scene.agents[&cc.child].parent_id, Some(cc.root));
}

/// Past its exit window and the straggler window, inside the child-end gate, a
/// hook start is a new life under a live parent.
#[test]
fn a_resumed_subagent_past_its_exit_is_readmitted_under_its_parent() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    cc.start(&mut r, &mut scene, cc.t0 + Duration::from_secs(1));
    let noticed = cc.t0 + Duration::from_secs(2);
    cc.notice(&mut r, &mut scene, noticed);
    r.tick(
        &mut scene,
        noticed + EXIT_GRACE_WINDOW + Duration::from_millis(1),
    );
    assert!(
        !scene.agents.contains_key(&cc.child),
        "gone after its walkout"
    );
    let resume = noticed + Duration::from_millis(16_874);
    assert!(resume > noticed + STRAGGLER_TTL && resume < noticed + CHILD_END_GATE_TTL);
    cc.start(&mut r, &mut scene, resume);
    assert!(cc.live(&scene), "the resumed turn was refused");
    assert_eq!(scene.agents[&cc.child].parent_id, Some(cc.root));
}

/// The same resume with its parent session over proves nothing to readmit under.
#[test]
fn a_resumed_subagent_whose_parent_left_is_refused() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    cc.start(&mut r, &mut scene, cc.t0 + Duration::from_secs(1));
    let noticed = cc.t0 + Duration::from_secs(2);
    cc.notice(&mut r, &mut scene, noticed);
    cc.hook(
        &mut r,
        &mut scene,
        serde_json::json!({"hook_event_name": "SessionEnd"}),
        noticed,
    );
    r.tick(
        &mut scene,
        noticed + EXIT_GRACE_WINDOW + Duration::from_millis(1),
    );
    cc.start(&mut r, &mut scene, noticed + Duration::from_millis(16_874));
    assert!(
        !scene.agents.contains_key(&cc.child),
        "readmitted under a parent that left"
    );
}

/// A background subagent with no notice of its own leaves with its
/// session's end.
#[test]
fn a_background_subagent_leaves_with_its_session() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    cc.start(&mut r, &mut scene, cc.t0 + Duration::from_secs(1));
    cc.hook(
        &mut r,
        &mut scene,
        serde_json::json!({"hook_event_name": "SessionEnd", "reason": "prompt_input_exit"}),
        cc.t0 + Duration::from_secs(9),
    );
    assert!(!cc.live(&scene), "the killed subagent outlived its session");
}

/// A subagent its session's end cascaded out is not revived by a Start that
/// lands while both walk out.
#[test]
fn a_cascaded_subagent_is_not_revived_by_a_late_start() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    cc.start(&mut r, &mut scene, cc.t0 + Duration::from_secs(1));
    let end = cc.t0 + Duration::from_secs(2);
    cc.hook(
        &mut r,
        &mut scene,
        serde_json::json!({"hook_event_name": "SessionEnd"}),
        end,
    );
    cc.start(&mut r, &mut scene, end + Duration::from_millis(37));
    assert!(
        !cc.live(&scene),
        "a late Start un-exited a cascaded subagent"
    );
}

/// A revive is a live link again: the old end no longer ages its parent memory
/// out, so a hook after a much later end still finds the parent.
#[test]
fn a_revived_subagent_keeps_its_parent_memory_past_the_old_ends_ttl() {
    use pixtuoid_core::state::reducer::{CHILD_END_RELINK_TTL, EXIT_GRACE_WINDOW};
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    cc.start(&mut r, &mut scene, cc.t0 + Duration::from_secs(1));
    let noticed = cc.t0 + Duration::from_secs(2);
    cc.notice(&mut r, &mut scene, noticed);
    cc.start(&mut r, &mut scene, noticed + Duration::from_millis(37));
    let later = noticed + CHILD_END_RELINK_TTL + Duration::from_secs(1);
    sweep_through(&mut r, &mut scene, noticed, later);
    cc.notice(&mut r, &mut scene, later);
    r.tick(
        &mut scene,
        later + EXIT_GRACE_WINDOW + Duration::from_millis(1),
    );
    cc.tool(
        &mut r,
        &mut scene,
        later + STRAGGLER_TTL + Duration::from_secs(1),
    );
    assert_eq!(
        scene.agents.get(&cc.child).and_then(|s| s.parent_id),
        Some(cc.root),
        "the revived life's parent memory aged out with its old end"
    );
}

/// Between its walkout and the straggler window's end a resumed subagent is
/// readmitted too: a reordered event of its last life would have landed within
/// milliseconds of the notice, not after the walkout.
#[test]
fn a_resumed_subagent_between_its_walkout_and_the_straggler_ttl_is_readmitted() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    cc.start(&mut r, &mut scene, cc.t0 + Duration::from_secs(1));
    let noticed = cc.t0 + Duration::from_secs(2);
    cc.notice(&mut r, &mut scene, noticed);
    let resume = noticed + EXIT_GRACE_WINDOW + (STRAGGLER_TTL - EXIT_GRACE_WINDOW) / 2;
    r.tick(&mut scene, resume);
    assert!(
        !scene.agents.contains_key(&cc.child),
        "gone after its walkout"
    );
    cc.start(&mut r, &mut scene, resume);
    assert_eq!(
        scene.agents.get(&cc.child).map(|s| s.parent_id),
        Some(Some(cc.root)),
        "a resume after the walkout, inside STRAGGLER_TTL, was refused"
    );
}

/// #242: a short subagent's notice decoded ahead of its own Start, milliseconds
/// apart, registers nothing.
#[test]
fn a_subagents_start_decoded_after_its_own_notice_is_refused() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    let noticed = cc.t0 + Duration::from_secs(1);
    cc.notice(&mut r, &mut scene, noticed);
    cc.start(&mut r, &mut scene, noticed + Duration::from_millis(5));
    assert!(
        !scene.agents.contains_key(&cc.child),
        "a reordered Start minted a phantom"
    );
}

/// A notice that lands on a subagent still walking out ends a turn whose own
/// Start comes after it, reordered (#242): that Start is no next turn.
#[test]
fn a_turns_start_reordered_after_its_notice_onto_a_walking_out_subagent_is_no_revive() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    cc.start(&mut r, &mut scene, cc.t0 + Duration::from_secs(1));
    let noticed = cc.t0 + Duration::from_secs(2);
    cc.notice(&mut r, &mut scene, noticed);
    let next_notice = noticed + Duration::from_secs(1);
    cc.notice(&mut r, &mut scene, next_notice);
    cc.start(&mut r, &mut scene, next_notice + Duration::from_millis(5));
    assert!(!cc.live(&scene), "a turn's reordered Start revived it");
}

/// The walkout bound from below: a Start just inside it, its notice decoded
/// first and no slot ever, is still #242's reorder.
#[test]
fn a_subagents_start_just_inside_the_walkout_after_its_own_notice_is_refused() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    let noticed = cc.t0 + Duration::from_secs(1);
    cc.notice(&mut r, &mut scene, noticed);
    cc.start(
        &mut r,
        &mut scene,
        noticed + EXIT_GRACE_WINDOW - Duration::from_millis(1),
    );
    assert!(
        !scene.agents.contains_key(&cc.child),
        "the walkout bound let a reorder in"
    );
}

/// A subagent blocked on its own permission prompt keeps its delegating parent
/// alive with it: no probe vouches either (Windows), and the parent's own `STALE_TOOL_TIMEOUT`
/// window would otherwise sweep both mid-gate.
#[test]
fn a_parent_waits_with_its_subagent_on_a_permission_prompt() {
    use pixtuoid_core::state::reducer::STALE_TOOL_TIMEOUT;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cc = CcTurns::new(&mut r, &mut scene);
    let t1 = cc.t0 + Duration::from_secs(1);
    let dispatch = serde_json::json!({"hook_event_name": "PreToolUse", "tool_name": "Agent",
        "tool_use_id": "toolu_a", "tool_input": {"description": "d", "prompt": "p",
        "subagent_type": "general-purpose"}});
    cc.hook(&mut r, &mut scene, dispatch, t1);
    cc.start(&mut r, &mut scene, t1);
    let ask = serde_json::json!({"hook_event_name": "PermissionRequest", "agent_id": CcTurns::AGENT,
        "agent_type": "general-purpose", "tool_name": "Bash", "tool_input": {"command": "ls"}});
    let asked = t1 + Duration::from_secs(1);
    cc.hook(&mut r, &mut scene, ask, asked);
    let past = asked + STALE_TOOL_TIMEOUT + Duration::from_secs(1);
    sweep_through(&mut r, &mut scene, asked, past);
    assert!(cc.live(&scene), "the requires-action subagent was swept");
    assert!(
        scene.agents[&cc.root].exiting_at.is_none(),
        "the parent waiting with its subagent on the prompt was swept"
    );
}

/// `parent`, the claude-code root `s` or a subagent it dispatched, dispatching
/// `agent-a1` by call `toolu_a`, each child registered from its transcript,
/// applied in `order` at one instant.
fn dispatched_in(parent: AgentId, order: &[AgentEvent]) -> (SceneState, AgentId) {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let (root, child) = (
        AgentId::from_parts("claude-code", "s"),
        AgentId::from_parts("claude-code", "agent-a1"),
    );
    let start = |agent_id, parent_id| AgentEvent::SessionStart {
        agent_id,
        source: "claude-code".into(),
        session_id: "s".into(),
        cwd: PathBuf::from("/repo"),
        parent_id,
    };
    let dispatch =
        |by, call: &str| AgentEvent::tool_use_start(by, Some(call.into()), Some("Agent".into()));
    let mut lead = vec![start(root, None)];
    if parent != root {
        lead.extend([dispatch(root, "toolu_p"), start(parent, Some(root))]);
    }
    lead.extend([dispatch(parent, "toolu_a"), start(child, Some(parent))]);
    for event in lead.into_iter().chain(order.iter().cloned()) {
        r.apply(&mut scene, event, at, Transport::Jsonl);
    }
    (scene, child)
}

/// A foreground child's end is the end of the call that ran it
/// (`AgentEvent::Dispatched`), whichever lands first, as the transcript that
/// writes the call's end and the meta file that names it are read apart;
/// a subagent's own dispatch is paired the same way, and runs on. The end of
/// the turn that call ran in, an Esc's, ends the call and so the child. A
/// background word ahead of that end, a child the user moved to the
/// background, keeps it.
#[test]
fn a_dispatched_child_ends_with_the_call_that_ran_it() {
    let child = AgentId::from_parts("claude-code", "agent-a1");
    for parent in ["s", "agent-a0"].map(|key| AgentId::from_parts("claude-code", key)) {
        let dispatched = AgentEvent::Dispatched {
            agent_id: child,
            parent_id: parent,
            tool_use_id: "toolu_a".into(),
        };
        let returned = AgentEvent::ToolUseEnd {
            agent_id: parent,
            tool_use_id: Some("toolu_a".into()),
        };
        let ran_on = AgentEvent::ParentLink {
            agent_id: child,
            parent_id: parent,
        };
        let other_call = AgentEvent::ToolUseEnd {
            agent_id: parent,
            tool_use_id: Some("toolu_b".into()),
        };
        let turn_end = AgentEvent::TurnEnd {
            agent_id: parent,
            turn: None,
        };
        let exiting = |order: &[AgentEvent]| {
            let (scene, child) = dispatched_in(parent, order);
            assert!(scene.agents[&parent].exiting_at.is_none(), "{parent:?}");
            scene.agents[&child].exiting_at.is_some()
        };
        assert!(
            !exiting(std::slice::from_ref(&dispatched)),
            "{parent:?}: its call still runs"
        );
        assert!(
            exiting(&[dispatched.clone(), returned.clone()]),
            "{parent:?}"
        );
        assert!(
            exiting(&[returned.clone(), dispatched.clone()]),
            "{parent:?}: the word lands after the call ended"
        );
        assert!(
            exiting(&[dispatched.clone(), turn_end]),
            "{parent:?}: its turn ended"
        );
        assert!(
            !exiting(&[dispatched.clone(), other_call]),
            "{parent:?}: another call ended"
        );
        assert!(
            !exiting(&[dispatched.clone(), ran_on.clone(), returned.clone()]),
            "{parent:?}: the child runs on past its call"
        );
        assert!(
            exiting(&[dispatched.clone(), returned.clone(), ran_on.clone()]),
            "{parent:?}: a background word after the call's end spares nothing"
        );
        assert!(
            !exiting(&[ran_on, returned, dispatched]),
            "{parent:?}: the child runs on past its call, the word last"
        );
    }
}

/// The shapes a codex child's turns arrive in (`codex/fixtures/subagent-hermetic`):
/// its hooks name it in `agent_id` beside its root's `session_id`, and its own
/// rollout brackets each turn by the same `turn_id`. The ids are that
/// recording's, but for the later turns it never ran.
struct CodexTurns {
    root: AgentId,
    child: AgentId,
    t0: SystemTime,
}

impl CodexTurns {
    const ROOT: &'static str = "01a22fb4-9b3f-7331-89e3-2eaff53f5df9";
    const CHILD: &'static str = "01a22fb4-a7ac-7aa0-8759-8533364d683c";
    const T1: &'static str = "01a22fb4-a7e4-7e41-a4a2-2bc057e60685";
    const T2: &'static str = "01a22fb4-b2c6-7d18-9e3a-4f5b6c7d8e01";
    const T3: &'static str = "01a22fb4-c3d7-7e29-8f4b-5a6c7d8e9f02";

    fn ids() -> Self {
        Self {
            root: AgentId::from_parts("codex", Self::ROOT),
            child: AgentId::from_parts("codex", Self::CHILD),
            t0: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
        }
    }

    /// The root's prompt, and its `spawn_agent`'s child started.
    fn new(r: &mut Reducer, scene: &mut SceneState) -> Self {
        let t = Self::ids();
        t.root_prompt(r, scene, t.t0);
        let start = serde_json::json!({"hook_event_name": "SubagentStart"});
        t.hook(r, scene, start, Some(Self::CHILD), t.t0);
        t
    }

    /// Both seen first by the watcher, as pixtuoid starting mid-run sees them:
    /// each rollout's head registers its session, the child's under the root
    /// its `parent_thread_id` names.
    fn replayed(r: &mut Reducer, scene: &mut SceneState) -> Self {
        let t = Self::ids();
        t.registration(r, scene, None, t.t0);
        t.registration(r, scene, Some(t.root), t.t0);
        t
    }

    /// The watcher's registration of the root's (`parent_id: None`) or the
    /// child's rollout, at its first sight and ahead of each read holding turn
    /// traffic.
    fn registration(
        &self,
        r: &mut Reducer,
        scene: &mut SceneState,
        parent_id: Option<AgentId>,
        at: SystemTime,
    ) {
        let (agent_id, session_id) = match parent_id {
            None => (self.root, Self::ROOT),
            Some(_) => (self.child, Self::CHILD),
        };
        let start = AgentEvent::SessionStart {
            agent_id,
            source: "codex".into(),
            session_id: session_id.into(),
            cwd: PathBuf::from("/repo"),
            parent_id,
        };
        r.apply(scene, start, at, Transport::Jsonl);
    }

    fn hook(
        &self,
        r: &mut Reducer,
        scene: &mut SceneState,
        mut v: serde_json::Value,
        by: Option<&str>,
        at: SystemTime,
    ) {
        // Codex stamps each hook with its session's id, a child's its root's,
        // and its cwd (`codex-rs/core/src/hook_runtime.rs:208`, `:284`, `:328`,
        // `:433`, `:717` at rust-v0.172.0): the recording's empty ones are its
        // strip's blanks of fields no decoder reads there.
        v["session_id"] = serde_json::json!(Self::ROOT);
        v["cwd"] = serde_json::json!("/repo");
        v["_pixtuoid_source"] = serde_json::json!("codex");
        if let Some(agent) = by {
            v["agent_id"] = serde_json::json!(agent);
        }
        apply_hook_payload(r, scene, v, at);
    }

    fn root_prompt(&self, r: &mut Reducer, scene: &mut SceneState, at: SystemTime) {
        let v = serde_json::json!({"hook_event_name": "UserPromptSubmit",
            "turn_id": "", "model": "gpt-5.5"});
        self.hook(r, scene, v, None, at);
    }

    /// The child's `UserPromptSubmit`, which opens each of its turns.
    fn prompt(&self, r: &mut Reducer, scene: &mut SceneState, turn: &str, at: SystemTime) {
        let v = serde_json::json!({"hook_event_name": "UserPromptSubmit", "turn_id": turn,
            "model": "gpt-5.5"});
        self.hook(r, scene, v, Some(Self::CHILD), at);
    }

    fn ask(&self, r: &mut Reducer, scene: &mut SceneState, turn: &str, at: SystemTime) {
        let v = serde_json::json!({"hook_event_name": "PermissionRequest", "turn_id": turn,
            "tool_name": "Bash", "tool_input": {"command": "rm NOTE.txt"}});
        self.hook(r, scene, v, Some(Self::CHILD), at);
    }

    fn stop(&self, r: &mut Reducer, scene: &mut SceneState, turn: &str, at: SystemTime) {
        let v = serde_json::json!({"hook_event_name": "SubagentStop", "turn_id": turn,
            "stop_hook_active": false});
        self.hook(r, scene, v, Some(Self::CHILD), at);
    }

    fn live(&self, scene: &SceneState) -> bool {
        scene
            .agents
            .get(&self.child)
            .is_some_and(|s| s.exiting_at.is_none())
    }

    fn state(&self, scene: &SceneState) -> pixtuoid_core::ActivityState {
        scene.agents[&self.child].state.clone()
    }
}

/// A transcript line's event, without the registration the watcher sends ahead
/// of each read holding turn traffic ([`CodexTurns::registration`]).
fn line(r: &mut Reducer, scene: &mut SceneState, ev: AgentEvent, at: SystemTime) {
    r.apply(scene, ev, at, Transport::Jsonl);
}

/// Its `SubagentStop`, which a hook can veto, ends nothing; its rollout's turn
/// end, written once every hook decided, ends it alone.
#[test]
fn a_codex_childs_turn_end_ends_it() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::new(&mut r, &mut scene);
    let at = |s| cx.t0 + Duration::from_secs(s);
    cx.prompt(&mut r, &mut scene, CodexTurns::T1, at(1));
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T1),
        at(1),
    );
    cx.stop(&mut r, &mut scene, CodexTurns::T1, at(2));
    assert!(cx.live(&scene), "its SubagentStop ended the child");
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T1),
        at(3),
    );
    assert!(!cx.live(&scene), "its turn end left the child working");
    assert!(
        scene.agents[&cx.root].exiting_at.is_none(),
        "the child's end took its root"
    );
}

/// A turn end naming no turn, drift, ends the turn open on its rollout: it is
/// the named turn's end when that turn is open, and no other's.
#[test]
fn a_codex_childs_turnless_end_is_the_end_of_its_open_turn() {
    for (named, ends) in [(CodexTurns::T1, true), (CodexTurns::T2, false)] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        let cx = CodexTurns::new(&mut r, &mut scene);
        let at = |s| cx.t0 + Duration::from_secs(s);
        line(
            &mut r,
            &mut scene,
            turn_start_event(cx.child, CodexTurns::T1),
            at(1),
        );
        cx.prompt(&mut r, &mut scene, named, at(1));
        let turnless = AgentEvent::TurnEnd {
            agent_id: cx.child,
            turn: None,
        };
        line(&mut r, &mut scene, turnless, at(2));
        assert_eq!(
            !cx.live(&scene),
            ends,
            "named {named}: whether the end of its open turn ended it"
        );
    }
}

/// A rollout read late: the child's next turn began on its hooks, and raised a
/// request, before its last turn's end arrived. That end closes its own turn
/// alone.
#[test]
fn a_codex_childs_late_turn_end_leaves_it_working_with_its_request() {
    use pixtuoid_core::ActivityState;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::new(&mut r, &mut scene);
    let at = |s| cx.t0 + Duration::from_secs(s);
    cx.prompt(&mut r, &mut scene, CodexTurns::T1, at(1));
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T1),
        at(1),
    );
    cx.stop(&mut r, &mut scene, CodexTurns::T1, at(2));
    cx.prompt(&mut r, &mut scene, CodexTurns::T2, at(3));
    cx.ask(&mut r, &mut scene, CodexTurns::T2, at(4));
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T1),
        at(5),
    );
    assert!(cx.live(&scene), "the last turn's late end ended the child");
    assert!(
        matches!(cx.state(&scene), ActivityState::RequiresAction { .. }),
        "the last turn's end took this turn's request: {:?}",
        cx.state(&scene)
    );
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T2),
        at(5),
    );
    assert!(
        matches!(cx.state(&scene), ActivityState::RequiresAction { .. }),
        "{:?}",
        cx.state(&scene)
    );
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T2),
        at(6),
    );
    assert!(
        !cx.live(&scene),
        "the named turn's end left the child working"
    );
}

/// The next turn's rollout start can beat its prompt hook: it brings the
/// walking-out child back to work that turn, the hook's start then finds it
/// live and closes nothing, and that turn's own end ends it.
#[test]
fn a_codex_childs_next_turn_starting_on_its_rollout_first_loses_no_end() {
    use pixtuoid_core::ActivityState;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::new(&mut r, &mut scene);
    let at = |ms| cx.t0 + Duration::from_millis(ms);
    cx.prompt(&mut r, &mut scene, CodexTurns::T1, at(1_000));
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T1),
        at(1_000),
    );
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T1),
        at(2_000),
    );
    assert!(!cx.live(&scene), "its turn end left the child working");
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T2),
        at(2_017),
    );
    assert!(cx.live(&scene), "its next turn's start left it walking out");
    assert_eq!(cx.state(&scene), ActivityState::Running { item: None });
    cx.prompt(&mut r, &mut scene, CodexTurns::T2, at(2_034));
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T2),
        at(3_000),
    );
    assert!(
        !cx.live(&scene),
        "its next turn's end left the child working"
    );
}

/// Each prompt hook rides its own connection task (#242), so one can land after
/// its turn ended and the next turn's prompt: a closed turn names nothing, and
/// the next turn's end still ends the child.
#[test]
fn a_late_prompt_of_a_closed_turn_names_no_turn() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::new(&mut r, &mut scene);
    let at = |ms| cx.t0 + Duration::from_millis(ms);
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T1),
        at(1_000),
    );
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T1),
        at(2_000),
    );
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T2),
        at(2_017),
    );
    cx.prompt(&mut r, &mut scene, CodexTurns::T2, at(2_034));
    cx.prompt(&mut r, &mut scene, CodexTurns::T1, at(2_035));
    assert!(cx.live(&scene), "its late prompt walked it out");
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T2),
        at(3_000),
    );
    assert!(
        !cx.live(&scene),
        "a closed turn's late prompt kept the child past its next turn's end"
    );
}

/// Swapped prompts can also leave the name on the turn still open (#242): its
/// end walks the child out, and the next turn's start, written after it, brings
/// it back without that name, in the next read or in the same one, which leaves
/// no walkout to see, so the next turn's end still ends it.
#[test]
fn a_late_prompt_of_its_open_turn_still_lets_the_next_turns_end_end_it() {
    use pixtuoid_core::ActivityState;
    for split in [false, true] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        let cx = CodexTurns::new(&mut r, &mut scene);
        let at = |s| cx.t0 + Duration::from_secs(s);
        line(
            &mut r,
            &mut scene,
            turn_start_event(cx.child, CodexTurns::T1),
            at(1),
        );
        cx.prompt(&mut r, &mut scene, CodexTurns::T2, at(5));
        cx.prompt(&mut r, &mut scene, CodexTurns::T1, at(5));
        let lines = [
            keyed_turn_end_event(cx.child, CodexTurns::T1),
            turn_start_event(cx.child, CodexTurns::T2),
        ];
        let reads: Vec<&[AgentEvent]> = if split {
            lines.chunks(1).collect()
        } else {
            vec![&lines]
        };
        for (s, events) in (6..).zip(reads) {
            cx.registration(&mut r, &mut scene, Some(cx.root), at(s));
            for ev in events {
                line(&mut r, &mut scene, ev.clone(), at(s));
            }
            if split && s == 6 {
                assert!(
                    !cx.live(&scene),
                    "T1's end left it working: the late T1 prompt never took the name"
                );
            }
        }
        assert!(
            cx.live(&scene),
            "split {split}: T2's start left it walking out"
        );
        assert_eq!(cx.state(&scene), ActivityState::Running { item: None });
        cx.registration(&mut r, &mut scene, Some(cx.root), at(9));
        line(
            &mut r,
            &mut scene,
            keyed_turn_end_event(cx.child, CodexTurns::T2),
            at(9),
        );
        assert!(
            !cx.live(&scene),
            "split {split}: a stale name kept the child past T2's end"
        );
    }
}

/// A hook and a transcript read are independent producers: a prompt naming a
/// newer turn can land while a replay is between its older turns. The replay's
/// next start revives the child keeping that named turn, so the older turn's end
/// can't walk it out mid-turn.
#[test]
fn a_codex_childs_next_turn_revive_keeps_a_named_turn_ahead_of_its_rollout() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::ids();
    cx.registration(&mut r, &mut scene, Some(cx.root), cx.t0);
    for ev in [
        turn_start_event(cx.child, CodexTurns::T1),
        keyed_turn_end_event(cx.child, CodexTurns::T1),
    ] {
        line(&mut r, &mut scene, ev, cx.t0);
    }
    cx.prompt(&mut r, &mut scene, CodexTurns::T3, cx.t0);
    for ev in [
        turn_start_event(cx.child, CodexTurns::T2),
        keyed_turn_end_event(cx.child, CodexTurns::T2),
    ] {
        line(&mut r, &mut scene, ev, cx.t0);
    }
    assert!(
        cx.live(&scene),
        "an older turn's end walked out a child its hook named a newer turn of"
    );
}

/// pixtuoid starting while a child works its next turn replays each rollout
/// whole, with no hook naming a turn, in whichever order its scan lists them
/// (`read_dir`'s, "platform and filesystem dependent",
/// <https://doc.rust-lang.org/1.100.0/std/fs/fn.read_dir.html>): the child's last turn's
/// end walks it out, its next turn's start brings it back to work, and that
/// turn's end ends it.
#[test]
fn a_codex_child_replayed_mid_turn_works_that_turn_until_its_end() {
    use pixtuoid_core::ActivityState;
    for root_first in [true, false] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        let cx = CodexTurns::ids();
        if root_first {
            cx.registration(&mut r, &mut scene, None, cx.t0);
        }
        cx.registration(&mut r, &mut scene, Some(cx.root), cx.t0);
        for ev in [
            turn_start_event(cx.child, CodexTurns::T1),
            keyed_turn_end_event(cx.child, CodexTurns::T1),
            turn_start_event(cx.child, CodexTurns::T2),
        ] {
            line(&mut r, &mut scene, ev, cx.t0);
        }
        if !root_first {
            cx.registration(&mut r, &mut scene, None, cx.t0);
        }
        assert!(
            cx.live(&scene),
            "root_first={root_first}: the replay left the working child walking out"
        );
        assert_eq!(cx.state(&scene), ActivityState::Running { item: None });
        let end = cx.t0 + Duration::from_secs(5);
        line(
            &mut r,
            &mut scene,
            keyed_turn_end_event(cx.child, CodexTurns::T2),
            end,
        );
        assert!(
            !cx.live(&scene),
            "root_first={root_first}: its turn's end left the child working"
        );
    }
}

/// Of a rollout's reads, each led by the watcher's registration, only the
/// start of a turn not yet seen brings back a child its own end walked out,
/// and nothing brings back one its root's end cascaded.
#[test]
fn only_its_next_turns_start_brings_a_codex_child_back_from_its_rollout() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::new(&mut r, &mut scene);
    let at = |s| cx.t0 + Duration::from_secs(s);
    let child_read = |r: &mut Reducer, scene: &mut SceneState, evs: &[AgentEvent], at| {
        cx.registration(r, scene, Some(cx.root), at);
        for ev in evs {
            line(r, scene, ev.clone(), at);
        }
    };
    cx.prompt(&mut r, &mut scene, CodexTurns::T1, at(1));
    let t1 = [
        turn_start_event(cx.child, CodexTurns::T1),
        keyed_turn_end_event(cx.child, CodexTurns::T1),
    ];
    child_read(&mut r, &mut scene, &t1, at(1));
    assert!(!cx.live(&scene), "its turn end left the child working");
    child_read(&mut r, &mut scene, &t1[..1], at(2));
    assert!(
        !cx.live(&scene),
        "a registration or a replayed start of its ended turn brought it back"
    );

    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::new(&mut r, &mut scene);
    cx.prompt(&mut r, &mut scene, CodexTurns::T1, at(1));
    child_read(&mut r, &mut scene, &t1[..1], at(1));
    sess_end(&mut r, &mut scene, cx.root, false, at(2), Transport::Hook);
    let late = [
        keyed_turn_end_event(cx.child, CodexTurns::T1),
        turn_start_event(cx.child, CodexTurns::T2),
    ];
    child_read(&mut r, &mut scene, &late, at(3));
    assert!(
        !cx.live(&scene),
        "a late read brought back a cascaded child"
    );
}

/// A start that brings no child back opens nothing on its walking-out slot:
/// the hook's start that revives the child later would close such a turn, and
/// that turn's end would then end nothing.
#[test]
fn a_turn_start_that_revives_no_codex_child_opens_nothing() {
    use pixtuoid_core::state::reducer::STALE_SHORT_IDLE_TIMEOUT;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::new(&mut r, &mut scene);
    let prompted = cx.t0 + STALE_SHORT_IDLE_TIMEOUT;
    sweep_through(&mut r, &mut scene, cx.t0, prompted);
    cx.root_prompt(&mut r, &mut scene, prompted);
    let sweep = prompted + Duration::from_secs(1);
    r.tick(&mut scene, sweep);
    assert!(!cx.live(&scene), "the idle child outlived the short reap");
    let at = |s| sweep + Duration::from_secs(s);
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T2),
        at(1),
    );
    assert!(
        !cx.live(&scene)
            && !matches!(
                cx.state(&scene),
                pixtuoid_core::ActivityState::Running { .. }
            ),
        "a start brought back a child no own turn end walked out: {:?}",
        cx.state(&scene)
    );
    cx.prompt(&mut r, &mut scene, CodexTurns::T2, at(2));
    assert!(cx.live(&scene), "its prompt's start left it walking out");
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T2),
        at(3),
    );
    assert!(!cx.live(&scene), "its turn's end left the child working");
}

/// A child no hook names ends on its turn end too, and its next turn's rollout
/// read just past its walkout registers it again: neither the straggler window
/// nor the #244 gate refuses a start its transcript wrote after the end it
/// reads.
#[test]
fn a_hookless_codex_child_comes_back_for_its_next_turn() {
    use pixtuoid_core::ActivityState;
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::replayed(&mut r, &mut scene);
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T1),
        cx.t0,
    );
    let end = cx.t0 + Duration::from_secs(1);
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T1),
        end,
    );
    assert!(!cx.live(&scene), "its turn end left the child working");
    r.tick(
        &mut scene,
        end + EXIT_GRACE_WINDOW + Duration::from_millis(1),
    );
    assert!(!scene.agents.contains_key(&cx.child), "its walkout ended");

    let next = end + EXIT_GRACE_WINDOW + Duration::from_millis(1);
    assert!(next < end + STRAGGLER_TTL && next < end + CHILD_END_GATE_TTL);
    let root = Some(cx.root);
    cx.registration(&mut r, &mut scene, root, next);
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T2),
        next,
    );
    assert!(cx.live(&scene), "its next turn stayed invisible");
    assert_eq!(scene.agents[&cx.child].parent_id, root);
    assert_eq!(cx.state(&scene), ActivityState::Running { item: None });
}

/// A hook of a codex child's ended turn delivered past its walkout is a
/// straggler of that life until the window its own turn end opened closes.
#[test]
fn a_late_hook_of_a_codex_childs_ended_turn_is_refused_inside_the_straggler_window() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::new(&mut r, &mut scene);
    let started = cx.t0 + Duration::from_secs(1);
    cx.prompt(&mut r, &mut scene, CodexTurns::T1, started);
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T1),
        started,
    );
    let end = started + Duration::from_secs(1);
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T1),
        end,
    );
    r.tick(
        &mut scene,
        end + EXIT_GRACE_WINDOW + Duration::from_millis(1),
    );
    assert!(!scene.agents.contains_key(&cx.child), "its walkout ended");
    let late = serde_json::json!({"hook_event_name": "PostToolUse", "turn_id": CodexTurns::T1,
        "tool_name": "Bash", "tool_use_id": "call_late"});
    let child = Some(CodexTurns::CHILD);
    let window = end + STRAGGLER_TTL;
    cx.hook(
        &mut r,
        &mut scene,
        late.clone(),
        child,
        window - Duration::from_millis(1),
    );
    assert!(
        !scene.agents.contains_key(&cx.child),
        "a straggler of its ended turn came back"
    );
    cx.hook(&mut r, &mut scene, late, child, window);
    assert!(
        scene.agents.contains_key(&cx.child),
        "past the window its hook registered nothing"
    );
}

/// Its root's end, landing while a child walks out after its own turn end,
/// outlives the child's slot. No attempt of the child, its rollout's or its
/// prompt's start or a late hook's identity, registers it then, under the
/// walking-out root whose removal would leave that slot behind, nor once the
/// root has gone, as an orphan, through the window #244 refuses a dead child's
/// echo for.
#[test]
fn a_codex_child_comes_back_by_no_attempt_under_a_root_that_walks_out_or_left() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    const ROOT_LAG: Duration = Duration::from_secs(1);
    let just = Duration::from_millis(1);
    let late_hook = serde_json::json!({"hook_event_name": "PostToolUse", "turn_id": CodexTurns::T2,
        "tool_name": "Bash", "tool_use_id": "call_late"});
    let rollout = |cx: &CodexTurns, r: &mut Reducer, scene: &mut SceneState, at| {
        cx.registration(r, scene, Some(cx.root), at);
        line(r, scene, turn_start_event(cx.child, CodexTurns::T2), at);
    };
    let prompt = |cx: &CodexTurns, r: &mut Reducer, scene: &mut SceneState, at| {
        cx.prompt(r, scene, CodexTurns::T2, at);
    };
    let hook = |cx: &CodexTurns, r: &mut Reducer, scene: &mut SceneState, at| {
        cx.hook(r, scene, late_hook.clone(), Some(CodexTurns::CHILD), at);
    };
    type Attempt<'a> = &'a dyn Fn(&CodexTurns, &mut Reducer, &mut SceneState, SystemTime);
    let attempts: [(&str, Attempt); 3] =
        [("rollout", &rollout), ("prompt", &prompt), ("hook", &hook)];
    let mut came_back = Vec::new();
    let afters = [
        EXIT_GRACE_WINDOW + just,
        STRAGGLER_TTL + just,
        ROOT_LAG + EXIT_GRACE_WINDOW + just,
        CHILD_END_GATE_TTL - just,
    ];
    for after in afters {
        for (what, attempt) in attempts {
            let mut scene = SceneState::uniform(4);
            let mut r = Reducer::new();
            let cx = CodexTurns::new(&mut r, &mut scene);
            let end = cx.t0 + Duration::from_secs(1);
            cx.prompt(&mut r, &mut scene, CodexTurns::T1, cx.t0);
            line(
                &mut r,
                &mut scene,
                turn_start_event(cx.child, CodexTurns::T1),
                cx.t0,
            );
            line(
                &mut r,
                &mut scene,
                keyed_turn_end_event(cx.child, CodexTurns::T1),
                end,
            );
            sess_end(
                &mut r,
                &mut scene,
                cx.root,
                false,
                end + ROOT_LAG,
                Transport::Hook,
            );
            let at = end + after;
            sweep_through(&mut r, &mut scene, end + ROOT_LAG, at);
            assert!(!scene.agents.contains_key(&cx.child), "its walkout ended");
            assert_eq!(
                scene.agents.contains_key(&cx.root),
                after < ROOT_LAG + EXIT_GRACE_WINDOW,
                "{after:?}: the root walks out until its own walkout ends"
            );
            attempt(&cx, &mut r, &mut scene, at);
            if scene.agents.contains_key(&cx.child) {
                came_back.push(format!("{what} {after:?} past its end"));
            }
        }
    }
    assert!(
        came_back.is_empty(),
        "registered under a root that walks out or left: {came_back:?}"
    );
}

/// A child's own turn end exits the child alone: a grandchild its rollout head
/// parents under it ends on its own turn end.
#[test]
fn a_codex_childs_turn_end_leaves_its_running_grandchild() {
    const GRANDCHILD: &str = "01a22fb4-d4e8-7f3a-9a5c-6b7d8e9f0a03";
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::new(&mut r, &mut scene);
    let at = |s| cx.t0 + Duration::from_secs(s);
    let grandchild = AgentId::from_parts("codex", GRANDCHILD);
    cx.prompt(&mut r, &mut scene, CodexTurns::T1, at(1));
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T1),
        at(1),
    );
    let head = AgentEvent::SessionStart {
        agent_id: grandchild,
        source: "codex".into(),
        session_id: GRANDCHILD.into(),
        cwd: PathBuf::from("/repo"),
        parent_id: Some(cx.child),
    };
    r.apply(&mut scene, head, at(2), Transport::Jsonl);
    line(
        &mut r,
        &mut scene,
        turn_start_event(grandchild, CodexTurns::T2),
        at(2),
    );
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T1),
        at(3),
    );
    assert!(!cx.live(&scene), "its turn end left the child working");
    assert!(
        scene.agents[&grandchild].exiting_at.is_none(),
        "the child's end took its running grandchild"
    );
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(grandchild, CodexTurns::T2),
        at(4),
    );
    assert!(
        scene.agents[&grandchild].exiting_at.is_some(),
        "the grandchild's own turn end left it working"
    );
}

/// A replayed end of a turn already closed is stale and ends nothing: not
/// again while the child walks out, which would push its end past its exit
/// and refuse its next prompt's revive, nor once that prompt revived it.
#[test]
fn a_replayed_older_turn_end_ends_no_child() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let cx = CodexTurns::new(&mut r, &mut scene);
    let at = |ms| cx.t0 + Duration::from_millis(ms);
    cx.prompt(&mut r, &mut scene, CodexTurns::T1, at(1_000));
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T1),
        at(1_000),
    );
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T1),
        at(2_000),
    );
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T1),
        at(2_500),
    );
    cx.prompt(&mut r, &mut scene, CodexTurns::T2, at(3_000));
    assert!(
        cx.live(&scene),
        "its next turn's prompt left it walking out"
    );
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.child, CodexTurns::T2),
        at(3_000),
    );
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.child, CodexTurns::T1),
        at(4_000),
    );
    assert!(cx.live(&scene), "a replayed end of a closed turn ended it");
}

/// Only a child whose own turn end is its end leaves on it: a codex root's
/// turn end, a grok child's (`ChildEndInference::None`) and an opencode
/// child's (`Durable`) end nothing.
#[test]
fn a_turn_end_ends_no_child_of_another_inference() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let cx = CodexTurns::new(&mut r, &mut scene);
    let at = |s| cx.t0 + Duration::from_secs(s);
    line(
        &mut r,
        &mut scene,
        turn_start_event(cx.root, CodexTurns::T1),
        at(1),
    );
    line(
        &mut r,
        &mut scene,
        keyed_turn_end_event(cx.root, CodexTurns::T1),
        at(2),
    );
    assert!(
        scene.agents[&cx.root].exiting_at.is_none(),
        "a root's turn end ended it"
    );
    for source in ["grok", "opencode"] {
        let parent = AgentId::from_parts(source, "parent");
        let child = AgentId::from_parts(source, "child");
        for (agent_id, parent_id) in [(parent, None), (child, Some(parent))] {
            let start = AgentEvent::SessionStart {
                agent_id,
                source: source.into(),
                session_id: format!("{agent_id:?}"),
                cwd: PathBuf::from("/repo"),
                parent_id,
            };
            r.apply(&mut scene, start, at(3), Transport::Hook);
        }
        line(
            &mut r,
            &mut scene,
            turn_start_event(child, CodexTurns::T2),
            at(3),
        );
        line(
            &mut r,
            &mut scene,
            keyed_turn_end_event(child, CodexTurns::T2),
            at(4),
        );
        assert!(
            scene.agents[&child].exiting_at.is_none(),
            "{source}: its child's turn end ended it"
        );
    }
}

/// The `Identity` the decode entry puts behind a child's start brings back no
/// ended child whose start was refused, its parent never seen or gone since.
#[test]
fn the_identity_behind_a_refused_childs_start_registers_nothing() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let child = AgentId::from_parts("dsh", "child");
    let hook = |kind: &str, session: &str| {
        let mut v = serde_json::json!({
            "type": kind, "sessionId": session, "cwd": "/repo", "_pixtuoid_source": "dsh",
        });
        if session == "child" {
            v["parentSession"] = "parent".into();
        }
        v
    };
    let start = hook("session_start", "child");
    let decoded = pixtuoid_core::source::decoder::decode_hook_payload(start.clone()).unwrap();
    assert!(
        matches!(&decoded[..], [.., AgentEvent::Identity { agent_id, .. }] if *agent_id == child),
        "premise: {decoded:?}"
    );
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for parent_seen in [false, true] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        if parent_seen {
            apply_hook_payload(&mut r, &mut scene, hook("session_start", "parent"), t0);
            apply_hook_payload(&mut r, &mut scene, start.clone(), t0);
            assert!(scene.agents.contains_key(&child), "premise: it registered");
        }
        apply_hook_payload(&mut r, &mut scene, hook("session_end", "child"), t0);
        if parent_seen {
            apply_hook_payload(&mut r, &mut scene, hook("session_end", "parent"), t0);
        }
        let gone = t0 + EXIT_GRACE_WINDOW + Duration::from_millis(10);
        r.tick(&mut scene, gone);
        assert!(gone < t0 + STRAGGLER_TTL);
        for at in [gone, t0 + STRAGGLER_TTL + Duration::from_secs(1)] {
            assert!(at < t0 + CHILD_END_GATE_TTL);
            apply_hook_payload(&mut r, &mut scene, start.clone(), at);
            assert!(
                !scene.agents.contains_key(&child),
                "parent_seen={parent_seen}: it came back"
            );
        }
    }
}
