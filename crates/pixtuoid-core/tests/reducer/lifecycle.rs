use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pixtuoid_core::AgentId;
use pixtuoid_core::source::{AgentEvent, Transport};
use pixtuoid_core::state::reducer::{
    B1_CASCADE_GRACE, EXIT_GRACE_WINDOW, Reducer, STALE_BLOCKED_TIMEOUT, STRAGGLER_TTL,
};
use pixtuoid_core::state::{ActivityState, FloorDesk, SceneState};

use crate::{
    DRAIN_INFERRED, HOOK_AND_TRANSCRIPT, delegating_pair, identity, proof_of_life, sess_end,
    start_at, tool_use_end, tool_use_start, user_action_request,
};

fn desk(floor: usize, index: usize) -> Option<FloorDesk> {
    Some(FloorDesk::new(floor, index))
}

#[test]
fn session_start_creates_idle_slot_at_first_free_desk() {
    let mut scene = SceneState::uniform(4);
    let mut reducer = Reducer::new();
    let id = AgentId::from_transcript_path("/p/a.jsonl");

    reducer.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "abc".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
        Transport::Hook,
    );

    let slot = scene.agents.get(&id).expect("agent inserted");
    assert_eq!(slot.desk, desk(0, 0));
    assert_eq!(
        &*slot.label, "cc·repo",
        "label = source prefix + cwd basename"
    );
    assert_eq!(slot.state, ActivityState::Idle);
}

#[test]
fn session_end_marks_slot_exiting_then_tick_removes_it_after_grace() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(2);
    let mut r = Reducer::new();
    let a = AgentId::from_transcript_path("/p/a.jsonl");
    let b = AgentId::from_transcript_path("/p/b.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_at(&mut r, &mut scene, a, t0);
    start_at(&mut r, &mut scene, b, t0);

    sess_end(&mut r, &mut scene, a, false, t0, Transport::Hook);

    let slot = scene
        .agents
        .get(&a)
        .expect("slot still present during exit walk-out");
    assert!(
        slot.exiting_at.is_some(),
        "SessionEnd should mark exiting_at"
    );

    let swept = t0 + EXIT_GRACE_WINDOW + Duration::from_millis(100);
    r.tick(&mut scene, swept);
    assert!(
        !scene.agents.contains_key(&a),
        "tick should sweep expired exit"
    );
    let c = AgentId::from_transcript_path("/p/c.jsonl");
    start_at(&mut r, &mut scene, c, swept);
    assert_eq!(scene.agents[&c].desk, desk(0, 0), "the swept slot's desk");
}

#[test]
fn session_start_overflows_to_floor1_with_heterogeneous_capacity() {
    let mut r = Reducer::new();
    let mut scene = SceneState::new([2, 4, 0, 0, 0, 0, 0, 0, 0, 0]);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    for i in 0..3 {
        let id = AgentId::from_transcript_path(&format!("/proj/{i}.jsonl"));
        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id: id,
                source: "cc".into(),
                session_id: format!("s{i}"),
                cwd: std::path::PathBuf::from("/repo"),
                parent_id: None,
            },
            t0,
            Transport::Jsonl,
        );
    }
    let mut desks: Vec<_> = scene.agents.values().map(|a| a.desk).collect();
    desks.sort();
    assert_eq!(
        desks,
        [desk(0, 0), desk(0, 1), desk(1, 0)],
        "the third agent takes floor 1's first desk"
    );
}

/// A layout shrinking under its agents keeps every one. Whoever loses
/// a desk is unseated, a new arrival too, and the oldest unseated agent takes
/// the next desk that frees; a layout growing back seats the rest, and nobody
/// it kept a desk for ever moves.
#[test]
fn a_shrunk_layout_keeps_every_agent_and_seats_each_as_a_desk_frees() {
    let mut r = Reducer::new();
    let mut scene = SceneState::new([2, 2, 0, 0, 0, 0, 0, 0, 0, 0]);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let id = |i: usize| AgentId::from_transcript_path(&format!("/proj/{i}.jsonl"));
    let begin = |r: &mut Reducer, scene: &mut SceneState, i: usize| {
        r.apply(
            scene,
            AgentEvent::SessionStart {
                agent_id: id(i),
                source: "claude-code".into(),
                session_id: format!("s{i}"),
                cwd: PathBuf::from("/repo"),
                parent_id: None,
            },
            t0 + Duration::from_secs(i as u64),
            Transport::Hook,
        );
    };
    let desks = |scene: &SceneState| {
        (0..5)
            .map(|i| scene.agents.get(&id(i)).and_then(|a| a.desk))
            .collect::<Vec<_>>()
    };
    for i in 0..4 {
        begin(&mut r, &mut scene, i);
    }

    let t1 = t0 + Duration::from_secs(10);
    scene.set_capacities([1, 2, 0, 0, 0, 0, 0, 0, 0, 0], t1);
    tool_use_start(
        &mut r,
        &mut scene,
        id(1),
        Some("t1"),
        Some("Read"),
        t1,
        Transport::Hook,
    );
    begin(&mut r, &mut scene, 4);
    assert!(
        matches!(scene.agents[&id(1)].state, ActivityState::Running { .. }),
        "an unseated agent still works"
    );
    assert_eq!(scene.agents.len(), 5, "nobody is dropped");
    assert_eq!(
        desks(&scene),
        [desk(0, 0), None, desk(1, 0), desk(1, 1), None]
    );

    sess_end(&mut r, &mut scene, id(0), false, t1, Transport::Hook);
    r.tick(
        &mut scene,
        t1 + EXIT_GRACE_WINDOW + Duration::from_millis(100),
    );
    assert_eq!(
        desks(&scene),
        [None, desk(0, 0), desk(1, 0), desk(1, 1), None],
        "the oldest unseated agent takes the freed desk"
    );

    scene.set_capacities([2, 2, 0, 0, 0, 0, 0, 0, 0, 0], t1);
    assert_eq!(
        desks(&scene),
        [None, desk(0, 0), desk(1, 0), desk(1, 1), desk(0, 1)]
    );
}

/// A one-desk office: `ids` registered in order, a second apart from `t0`.
fn one_desk_office(r: &mut Reducer, ids: &[AgentId], t0: SystemTime) -> SceneState {
    let mut caps = [0; pixtuoid_core::state::MAX_FLOORS];
    caps[0] = 1;
    let mut scene = SceneState::new(caps);
    for (i, &id) in ids.iter().enumerate() {
        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id: id,
                source: "claude-code".into(),
                session_id: format!("s{i}"),
                cwd: PathBuf::from("/repo"),
                parent_id: None,
            },
            t0 + Duration::from_secs(i as u64),
            Transport::Hook,
        );
    }
    scene
}

/// Any apply sweeps out a walked-out slot, so the unseated agent takes its
/// desk on that same apply, not at the next tick, and walks in from then: past
/// its registration's entry walk, it would otherwise appear in its chair.
#[test]
fn an_unseated_agent_walks_in_on_the_apply_where_its_holder_walks_out() {
    let mut r = Reducer::new();
    let t0 = UNIX_EPOCH + Duration::from_secs(1_000_000);
    let holder = AgentId::from_transcript_path("/p/holder.jsonl");
    let unseated = AgentId::from_transcript_path("/p/unseated.jsonl");
    let mut scene = one_desk_office(&mut r, &[holder, unseated], t0);
    assert_eq!(scene.agents[&unseated].desk, None, "premise: one desk");

    let t1 = t0 + Duration::from_secs(2);
    sess_end(&mut r, &mut scene, holder, false, t1, Transport::Hook);
    let walked_out = t1 + EXIT_GRACE_WINDOW + Duration::from_millis(100);
    proof_of_life(&mut r, &mut scene, unseated, walked_out, Transport::Hook);
    assert!(!scene.agents.contains_key(&holder), "premise: swept out");
    let slot = &scene.agents[&unseated];
    assert_eq!(slot.desk, desk(0, 0));
    assert_eq!(slot.arrived_at, Some(walked_out));
}

/// Seating skips one walking out, so a desk that frees mid-exit stays free; a
/// start that revives the unseated agent seats it there and walks it in.
#[test]
fn a_revived_unseated_agent_takes_the_desk_that_freed_mid_exit() {
    let mut r = Reducer::new();
    let t0 = UNIX_EPOCH + Duration::from_secs(1_000_000);
    let holder = AgentId::from_transcript_path("/p/holder.jsonl");
    let unseated = AgentId::from_transcript_path("/p/unseated.jsonl");
    let mut scene = one_desk_office(&mut r, &[holder, unseated], t0);

    let t1 = t0 + Duration::from_secs(2);
    sess_end(&mut r, &mut scene, holder, false, t1, Transport::Hook);
    let t2 = t1 + Duration::from_secs(2);
    sess_end(&mut r, &mut scene, unseated, false, t2, Transport::Hook);
    let freed = t1 + EXIT_GRACE_WINDOW + Duration::from_millis(100);
    proof_of_life(&mut r, &mut scene, unseated, freed, Transport::Hook);
    assert!(!scene.agents.contains_key(&holder), "premise: swept out");
    assert_eq!(scene.agents[&unseated].desk, None, "premise: mid-exit");

    let revived = freed + Duration::from_millis(100);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: unseated,
            source: "claude-code".into(),
            session_id: "s1".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        revived,
        Transport::Hook,
    );
    let slot = &scene.agents[&unseated];
    assert_eq!(slot.exiting_at, None, "premise: revived");
    assert_eq!(slot.desk, desk(0, 0));
    assert_eq!(slot.arrived_at, Some(revived));
}

/// A gone slot's newest turn position goes at the tick that finds the slot
/// gone, so a new life of the same id opens a lower-numbered turn.
#[test]
fn a_gone_slots_turn_position_goes_with_it() {
    use pixtuoid_core::state::TurnKey;
    let mut r = Reducer::new();
    let mut scene = SceneState::uniform(4);
    let t0 = UNIX_EPOCH + Duration::from_secs(1_000_000);
    let id = AgentId::from_parts("opencode", "ses_p");
    let begin = |r: &mut Reducer, scene: &mut SceneState, at: SystemTime| {
        r.apply(
            scene,
            AgentEvent::SessionStart {
                agent_id: id,
                source: "opencode".into(),
                session_id: "ses_p".into(),
                cwd: PathBuf::from("/repo"),
                parent_id: None,
            },
            at,
            Transport::Hook,
        );
    };
    let turn = |r: &mut Reducer, scene: &mut SceneState, seq: u64, at: SystemTime| {
        let start = AgentEvent::TurnStart {
            agent_id: id,
            turn: TurnKey::Seq(seq),
        };
        r.apply(scene, start, at, Transport::Hook);
    };

    begin(&mut r, &mut scene, t0);
    turn(&mut r, &mut scene, 5, t0);
    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);
    let gone = t0 + EXIT_GRACE_WINDOW + Duration::from_secs(1);
    r.tick(&mut scene, gone);
    assert!(!scene.agents.contains_key(&id), "premise: swept out");

    let next_life = gone + Duration::from_secs(1);
    begin(&mut r, &mut scene, next_life);
    turn(&mut r, &mut scene, 3, next_life);
    assert_eq!(
        scene.agents[&id].state,
        ActivityState::Running { item: None },
        "the old life's position must not refuse the new life's turn"
    );
}

#[test]
fn session_start_on_exiting_slot_resurrects_in_place() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("reasonix", "/Users/dev/proj");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    start_at(&mut r, &mut scene, id, t0);
    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);
    assert!(scene.agents.get(&id).unwrap().exiting_at.is_some());

    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "reasonix".into(),
            session_id: "/Users/dev/proj".into(),
            cwd: "/Users/dev/proj".into(),
            parent_id: None,
        },
        t0 + Duration::from_millis(20),
        Transport::Hook,
    );
    assert!(
        scene.agents.get(&id).unwrap().exiting_at.is_none(),
        "SessionStart on an exiting slot must cancel the walkout"
    );

    tool_use_start(
        &mut r,
        &mut scene,
        id,
        None,
        None,
        t0 + Duration::from_millis(500),
        Transport::Hook,
    );
    r.tick(&mut scene, t0 + EXIT_GRACE_WINDOW + Duration::from_secs(1));
    let slot = scene
        .agents
        .get(&id)
        .expect("slot survives the grace window");
    assert!(matches!(slot.state, ActivityState::Running { .. }));
}

#[test]
fn resurrect_in_place_folds_the_running_span_into_running_ms() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("reasonix", "/Users/dev/proj");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    start_at(&mut r, &mut scene, id, t0);
    tool_use_start(&mut r, &mut scene, id, None, None, t0, Transport::Hook);
    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);
    assert_eq!(
        scene.agents.get(&id).unwrap().running_ms,
        0,
        "span not folded yet (mark_exiting doesn't accumulate)"
    );

    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "reasonix".into(),
            session_id: "/Users/dev/proj".into(),
            cwd: "/Users/dev/proj".into(),
            parent_id: None,
        },
        t0 + Duration::from_secs(2),
        Transport::Hook,
    );

    let slot = scene.agents.get(&id).unwrap();
    assert!(slot.exiting_at.is_none(), "walkout cancelled");
    assert_eq!(
        slot.running_ms, 2000,
        "the 2s Running span must fold into running_ms on resurrect"
    );
}

#[test]
fn session_start_on_exiting_subagent_does_not_resurrect() {
    use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let (parent, child) = delegating_pair(&mut r, &mut scene, "resurr-parent", t0);

    sess_end(
        &mut r,
        &mut scene,
        parent,
        false,
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    assert!(
        scene.agents.get(&child).unwrap().exiting_at.is_some(),
        "child cascaded to exiting when the parent ended"
    );

    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: child,
            source: DRAIN_INFERRED.into(),
            session_id: "c".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(parent),
        },
        t0 + Duration::from_secs(2),
        Transport::Jsonl,
    );
    assert!(
        scene.agents.get(&child).unwrap().exiting_at.is_some(),
        "an exiting SUBAGENT must NOT resurrect (the root-only gate)"
    );

    r.tick(
        &mut scene,
        t0 + Duration::from_secs(1) + EXIT_GRACE_WINDOW + Duration::from_secs(1),
    );
    assert!(
        !scene.agents.contains_key(&child),
        "the cascaded subagent is reaped after its grace window"
    );
}

/// A parent's word links its child's slot and never registers one: it is no
/// proof the child lives. A walking-out slot keeps its end.
#[test]
fn a_parent_link_links_an_unlinked_slot_and_never_creates_one() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let t0 = UNIX_EPOCH + Duration::from_secs(1_000_000);
    let [parent, child, other, unseen, ended] = ["parent", "child", "other", "unseen", "ended"]
        .map(|s| AgentId::from_parts("antigravity", s));
    for id in [parent, child, other, ended] {
        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id: id,
                source: "antigravity".into(),
                session_id: "s".into(),
                cwd: PathBuf::from("/repo"),
                parent_id: None,
            },
            t0,
            Transport::Hook,
        );
    }
    sess_end(&mut r, &mut scene, ended, true, t0, Transport::Hook);
    for (agent_id, parent_id) in [
        (child, parent),
        (unseen, parent),
        (ended, parent),
        (child, other),
        (parent, child),
    ] {
        r.apply(
            &mut scene,
            AgentEvent::ParentLink {
                agent_id,
                parent_id,
            },
            t0,
            Transport::Hook,
        );
    }
    let parent_of = |id| scene.agents.get(&id).map(|s| s.parent_id);
    assert_eq!(
        parent_of(child),
        Some(Some(parent)),
        "a live root is linked, and its link then stands"
    );
    assert_eq!(parent_of(unseen), None, "an absent child stays absent");
    assert_eq!(
        parent_of(ended),
        Some(Some(parent)),
        "a walking-out slot is linked"
    );
    assert_eq!(
        parent_of(parent),
        Some(None),
        "a link that would close a cycle is refused"
    );
    r.tick(
        &mut scene,
        t0 + EXIT_GRACE_WINDOW + Duration::from_millis(1),
    );
    identity(
        &mut r,
        &mut scene,
        ended,
        "antigravity",
        t0 + EXIT_GRACE_WINDOW + (STRAGGLER_TTL - EXIT_GRACE_WINDOW) / 2,
    );
    assert!(
        !scene.agents.contains_key(&ended),
        "a straggler re-registered the walking-out slot's finished life"
    );
}

#[test]
fn duplicate_root_session_start_does_not_resurrect_a_live_session() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let root = AgentId::from_transcript_path("/p/live-root.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: root,
            source: "claude-code".into(),
            session_id: "r".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    tool_use_start(
        &mut r,
        &mut scene,
        root,
        Some("t1"),
        Some("Edit: foo.rs"),
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    assert!(matches!(
        scene.agents.get(&root).unwrap().state,
        ActivityState::Running { .. }
    ));
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: root,
            source: "claude-code".into(),
            session_id: "r".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        t0 + Duration::from_secs(2),
        Transport::Hook,
    );
    let slot = scene.agents.get(&root).unwrap();
    assert!(
        slot.exiting_at.is_none(),
        "the live session was never exiting"
    );
    assert!(
        matches!(slot.state, ActivityState::Running { .. }),
        "a duplicate root start on a LIVE session must NOT reset it to Idle: a \
         resurrect here (the surviving mutant) drops Running + ends its calls"
    );
}

#[test]
fn resurrect_in_place_ends_the_dead_lifes_tasks_so_the_fresh_session_is_not_delegating() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_transcript_path("/p/resurr-tasks.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "res".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("task-stale"),
        Some("Agent"),
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    sess_end(
        &mut r,
        &mut scene,
        id,
        false,
        t0 + Duration::from_secs(2),
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "res".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        t0 + Duration::from_millis(2_500),
        Transport::Hook,
    );
    assert!(
        scene.agents.get(&id).unwrap().exiting_at.is_none(),
        "resurrected"
    );

    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("t-new"),
        Some("Read: /x"),
        t0 + Duration::from_secs(3),
        Transport::Hook,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        id,
        Some("t-new"),
        t0 + Duration::from_secs(4),
        Transport::Hook,
    );
    assert_eq!(
        scene.agents[&id].state,
        ActivityState::Idle,
        "the dead life's Task residue put the fresh session back to Delegating"
    );
}

#[test]
fn resurrect_in_place_cancels_stale_pending_b1_cascade() {
    let mut scene = SceneState::uniform(8);
    let mut r = Reducer::new();
    let parent = AgentId::from_parts(DRAIN_INFERRED, "/p/resurr-b1.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: parent,
            source: DRAIN_INFERRED.into(),
            session_id: "p".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    tool_use_start(
        &mut r,
        &mut scene,
        parent,
        Some("task-old"),
        Some("Agent"),
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    tool_use_end(
        &mut r,
        &mut scene,
        parent,
        Some("task-old"),
        t0 + Duration::from_secs(2),
        Transport::Hook,
    );
    sess_end(
        &mut r,
        &mut scene,
        parent,
        false,
        t0 + Duration::from_millis(2_200),
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: parent,
            source: DRAIN_INFERRED.into(),
            session_id: "p".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        t0 + Duration::from_millis(2_400),
        Transport::Hook,
    );
    let child = AgentId::from_parts(DRAIN_INFERRED, "/p/resurr-b1/subagents/agent-1.jsonl");
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: child,
            source: DRAIN_INFERRED.into(),
            session_id: "c".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(parent),
        },
        t0 + Duration::from_millis(2_600),
        Transport::Jsonl,
    );

    r.tick(
        &mut scene,
        t0 + Duration::from_secs(2) + B1_CASCADE_GRACE + Duration::from_millis(10),
    );
    assert!(
        scene.agents.get(&child).unwrap().exiting_at.is_none(),
        "the dead life's armed b1 cascade must not fire into the resurrected session's fresh subagent"
    );
}

#[test]
fn duplicate_session_start_refreshes_liveness() {
    use pixtuoid_core::state::reducer::STALE_IDLE_TIMEOUT;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("reasonix", "/Users/dev/proj");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_at(&mut r, &mut scene, id, t0);

    let near = t0 + STALE_IDLE_TIMEOUT - Duration::from_secs(10);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "reasonix".into(),
            session_id: "/Users/dev/proj".into(),
            cwd: "/Users/dev/proj".into(),
            parent_id: None,
        },
        near,
        Transport::Hook,
    );
    r.tick(
        &mut scene,
        t0 + STALE_IDLE_TIMEOUT + Duration::from_secs(60),
    );
    assert!(
        scene
            .agents
            .get(&id)
            .is_some_and(|s| s.exiting_at.is_none()),
        "duplicate SessionStart must refresh last_event_at"
    );
}

fn codex_session_start(
    r: &mut Reducer,
    scene: &mut SceneState,
    id: AgentId,
    parent: Option<AgentId>,
    at: SystemTime,
    transport: Transport,
) {
    r.apply(
        scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "codex".into(),
            session_id: "sid".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: parent,
        },
        at,
        transport,
    );
}

#[test]
fn session_start_enriches_parent_id_on_existing_orphan() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let parent = AgentId::from_parts("codex", "parent-sess");
    let child = AgentId::from_parts("codex", "child-agent");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    codex_session_start(&mut r, &mut scene, child, None, t0, Transport::Jsonl);
    assert!(
        scene.agents.get(&child).unwrap().parent_id.is_none(),
        "JSONL-created subagent starts orphaned"
    );

    codex_session_start(&mut r, &mut scene, child, Some(parent), t0, Transport::Hook);
    assert_eq!(
        scene.agents.get(&child).unwrap().parent_id,
        Some(parent),
        "existing orphan must be enriched with the parent link"
    );
}

#[test]
fn session_start_does_not_reparent_when_parent_already_set() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let child = AgentId::from_parts("codex", "child");
    let p1 = AgentId::from_parts("codex", "p1");
    let p2 = AgentId::from_parts("codex", "p2");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    codex_session_start(&mut r, &mut scene, child, Some(p1), t0, Transport::Hook);
    codex_session_start(&mut r, &mut scene, child, Some(p2), t0, Transport::Hook);
    assert_eq!(
        scene.agents.get(&child).unwrap().parent_id,
        Some(p1),
        "an established parent link is never overwritten"
    );
}

#[test]
fn codex_subagent_cascades_with_parent_on_session_end() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let parent = AgentId::from_parts("codex", "parent-sess");
    let child = AgentId::from_parts("codex", "child-agent");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    codex_session_start(&mut r, &mut scene, parent, None, t0, Transport::Hook);
    codex_session_start(&mut r, &mut scene, child, Some(parent), t0, Transport::Hook);

    sess_end(&mut r, &mut scene, parent, false, t0, Transport::Hook);
    assert!(
        scene.agents.get(&parent).unwrap().exiting_at.is_some(),
        "parent should be exiting"
    );
    assert!(
        scene.agents.get(&child).unwrap().exiting_at.is_some(),
        "subagent should cascade out with its parent"
    );
}

/// Activity names no identity: only a start or a hook's `Identity` registers.
#[test]
fn activity_for_an_unknown_id_creates_nothing_on_either_transport() {
    let id = AgentId::from_parts("codex", "replayed-sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for from in [Transport::Hook, Transport::Jsonl] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        tool_use_start(&mut r, &mut scene, id, Some("t1"), None, t0, from);
        user_action_request(&mut r, &mut scene, id, "perm", t0, from);
        tool_use_end(&mut r, &mut scene, id, Some("t1"), t0, from);
        assert!(scene.agents.is_empty(), "{from:?}");
    }
}

#[test]
fn hook_session_end_for_unknown_id_does_not_create_slot() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "already-gone");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);

    assert!(scene.agents.is_empty(), "SessionEnd must not register");
}

/// An `Identity` `authorizes` refuses leaves no call record behind: a
/// straggler's hook call must not swallow the transcript's copy of that call
/// once a new life registers.
#[test]
fn a_refused_hook_registration_leaves_no_call_record_for_the_later_jsonl_copy() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let id = AgentId::from_parts(HOOK_AND_TRANSCRIPT, "gated-sess");
    let step = Duration::from_millis(100);

    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);
    identity(&mut r, &mut scene, id, HOOK_AND_TRANSCRIPT, t0 + step);
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("t9"),
        None,
        t0 + step,
        Transport::Hook,
    );
    assert!(
        !scene.agents.contains_key(&id),
        "premise: a straggler's Identity is refused"
    );

    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: HOOK_AND_TRANSCRIPT.into(),
            session_id: "gated-sess".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        t0 + 2 * step,
        Transport::Hook,
    );
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("t9"),
        None,
        t0 + 3 * step,
        Transport::Jsonl,
    );

    let slot = scene
        .agents
        .get(&id)
        .expect("the hook start registers the new life");
    assert!(
        matches!(slot.state, ActivityState::Running { .. }),
        "the JSONL ToolUseStart must not meet a record the refused hook left"
    );
}

#[test]
fn duplicate_session_start_with_real_cwd_heals_an_unknown_cwd_ghost() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("codex", "cx-sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "codex".into(),
            session_id: "cx-sess".into(),
            cwd: PathBuf::from(""),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    let slot = scene.agents.get(&id).unwrap();
    assert!(slot.unknown_cwd);
    assert_eq!(&*slot.label, "cx#1");

    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "codex".into(),
            session_id: "cx-sess".into(),
            cwd: PathBuf::from("/Users/me/myrepo"),
            parent_id: None,
        },
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );

    let slot = scene.agents.get(&id).unwrap();
    assert_eq!(&*slot.cwd, std::path::Path::new("/Users/me/myrepo"));
    assert!(!slot.unknown_cwd, "healed ghost leaves the 3-min reap");
    assert_eq!(&*slot.label, "cx·myrepo");
}

#[test]
fn duplicate_session_start_never_overwrites_established_cwd_or_label() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    for cwd in ["/Users/me/repo-a", "/Users/me/repo-b"] {
        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id: id,
                source: "claude-code".into(),
                session_id: "sess".into(),
                cwd: PathBuf::from(cwd),
                parent_id: None,
            },
            t0,
            Transport::Hook,
        );
    }

    let slot = scene.agents.get(&id).unwrap();
    assert_eq!(&*slot.cwd, std::path::Path::new("/Users/me/repo-a"));
    assert_eq!(&*slot.label, "cc·repo-a");
}

/// A desk its folder named goes by the new one, or by a number where that names
/// nothing, and a rename stays, even one that spells the old folder's name.
#[test]
fn a_new_folder_renames_only_a_desk_its_folder_named() {
    for (name, to, want) in [
        (None, "/Users/me/repo-b", "cc·repo-b"),
        (Some("cc·repo-a"), "/Users/me/repo-b", "cc·repo-a"),
        (Some("fix login"), "/Users/me/repo-b", "fix login"),
        (None, "/", "cc#1"),
        (Some("fix login"), "/", "fix login"),
    ] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        let id = AgentId::from_parts("claude-code", "sess");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let moved = AgentEvent::Cwd {
            agent_id: id,
            cwd: PathBuf::from(to),
        };
        r.apply(&mut scene, moved.clone(), t0, Transport::Jsonl);
        assert!(scene.agents.is_empty(), "a move registers nobody");

        let start = AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "sess".into(),
            cwd: PathBuf::from("/Users/me/repo-a"),
            parent_id: None,
        };
        r.apply(&mut scene, start, t0, Transport::Hook);
        if let Some(label) = name {
            let rename = AgentEvent::Rename {
                agent_id: id,
                label: label.into(),
            };
            r.apply(&mut scene, rename, t0, Transport::Jsonl);
        }
        // The CLIs repeat the line.
        for _ in 0..2 {
            r.apply(&mut scene, moved.clone(), t0, Transport::Jsonl);
        }
        let slot = scene.agents.get(&id).unwrap();
        assert_eq!(&*slot.cwd, std::path::Path::new(to));
        assert_eq!(&*slot.label, want);
        assert!(!slot.unknown_cwd, "a move arms no 3-min reap");
    }
}

/// A registration sends its folder after its start.
#[test]
fn a_session_told_the_folder_it_is_in_stays_as_it_registered() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("codex", "cx-sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let root = PathBuf::from("/");
    let start = AgentEvent::SessionStart {
        agent_id: id,
        source: "codex".into(),
        session_id: "cx-sess".into(),
        cwd: root.clone(),
        parent_id: None,
    };
    r.apply(&mut scene, start, t0, Transport::Jsonl);
    let cwd_event = AgentEvent::Cwd {
        agent_id: id,
        cwd: root,
    };
    r.apply(&mut scene, cwd_event, t0, Transport::Jsonl);
    let slot = &scene.agents[&id];
    assert_eq!(&*slot.label, "cx#1", "no last part names it");
}

/// `/` is a folder like any other, though it gives its desk no name.
#[test]
fn a_desk_in_the_root_folder_stays_there_when_a_start_or_a_hook_names_another() {
    let id = AgentId::from_parts("codex", "cx-sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let start = |cwd: &str| AgentEvent::SessionStart {
        agent_id: id,
        source: "codex".into(),
        session_id: "cx-sess".into(),
        cwd: PathBuf::from(cwd),
        parent_id: None,
    };
    let elsewhere = "/Users/me/repo";
    let identity = AgentEvent::Identity {
        agent_id: id,
        source: "codex".into(),
        session_id: "cx-sess".into(),
        cwd: Some(PathBuf::from(elsewhere)),
        pid: None,
    };
    for later in [start(elsewhere), identity] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        r.apply(&mut scene, start("/"), t0, Transport::Hook);
        r.apply(&mut scene, later.clone(), t0, Transport::Hook);
        let slot = &scene.agents[&id];
        assert_eq!(&*slot.cwd, std::path::Path::new("/"), "{later:?}");
        assert_eq!(&*slot.label, "cx#1", "{later:?}");
    }
}

#[test]
fn a_ghost_told_it_is_in_the_root_folder_leaves_the_early_reap() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("codex", "cx-sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let start = AgentEvent::SessionStart {
        agent_id: id,
        source: "codex".into(),
        session_id: "cx-sess".into(),
        cwd: PathBuf::new(),
        parent_id: None,
    };
    r.apply(&mut scene, start, t0, Transport::Jsonl);
    let cwd_event = AgentEvent::Cwd {
        agent_id: id,
        cwd: PathBuf::from("/"),
    };
    r.apply(&mut scene, cwd_event, t0, Transport::Jsonl);
    let slot = &scene.agents[&id];
    assert_eq!(&*slot.cwd, std::path::Path::new("/"));
    assert!(!slot.unknown_cwd, "its folder is known");
}

#[test]
fn backfill_does_not_clobber_a_renamed_label() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "gated-sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    r.apply(
        &mut scene,
        AgentEvent::Identity {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "gated-sess".into(),
            cwd: None,
            pid: None,
        },
        t0,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::Rename {
            agent_id: id,
            label: "code-explorer".into(),
        },
        t0,
        Transport::Jsonl,
    );
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "gated-sess".into(),
            cwd: PathBuf::from("/Users/me/repo"),
            parent_id: None,
        },
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );

    let slot = scene.agents.get(&id).unwrap();
    assert_eq!(
        &*slot.cwd,
        std::path::Path::new("/Users/me/repo"),
        "cwd healed"
    );
    assert_eq!(&*slot.label, "code-explorer", "renamed label kept");
}

#[test]
fn two_step_backfill_a_cwd_less_start_then_a_cwd_still_upgrades_the_label() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "gated-sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    r.apply(
        &mut scene,
        AgentEvent::Identity {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "gated-sess".into(),
            cwd: None,
            pid: None,
        },
        t0,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "gated-sess".into(),
            cwd: PathBuf::from(""),
            parent_id: None,
        },
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    let slot = scene.agents.get(&id).unwrap();
    assert_eq!(&*slot.label, "cc#1", "no cwd yet — label unchanged");

    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "gated-sess".into(),
            cwd: PathBuf::from("/Users/me/repo"),
            parent_id: None,
        },
        t0 + Duration::from_secs(2),
        Transport::Hook,
    );
    let slot = scene.agents.get(&id).unwrap();
    assert_eq!(&*slot.cwd, std::path::Path::new("/Users/me/repo"));
    assert_eq!(
        &*slot.label, "cc·repo",
        "fallback still upgrades once a start names the cwd"
    );
}

#[test]
fn hook_identity_pid_fills_refreshes_and_never_downgrades_slot_pid() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("dsh", "ses_pid");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let pid_id = |pid: i32| pixtuoid_core::source::PidIdentity::new(pid, Some(1_000));
    let identity = |pid: Option<pixtuoid_core::source::PidIdentity>| AgentEvent::Identity {
        agent_id: id,
        source: "dsh".into(),
        session_id: "ses_pid".into(),
        cwd: Some(PathBuf::from("/w")),
        pid,
    };

    r.apply(&mut scene, identity(Some(pid_id(41))), t0, Transport::Hook);
    assert_eq!(
        scene.agents[&id].pid,
        Some(pid_id(41)),
        "registration fills pid"
    );

    r.apply(&mut scene, identity(Some(pid_id(42))), t0, Transport::Hook);
    assert_eq!(
        scene.agents[&id].pid,
        Some(pid_id(42)),
        "backfill refreshes pid"
    );

    r.apply(&mut scene, identity(None), t0, Transport::Hook);
    assert_eq!(
        scene.agents[&id].pid,
        Some(pid_id(42)),
        "None never downgrades"
    );
}

#[test]
fn session_start_registration_leaves_pid_unset() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_transcript_path("/t/pidless.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "pidless".into(),
            cwd: PathBuf::from("/t"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    assert_eq!(scene.agents[&id].pid, None);
}

#[test]
fn model_info_caches_model_and_effort_on_an_existing_slot() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "ses_m");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "ses_m".into(),
            cwd: PathBuf::from("/w"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    let info = |model: Option<&str>, effort: Option<&str>| AgentEvent::ModelInfo {
        agent_id: id,
        model: model.map(String::from),
        effort: effort.map(String::from),
    };

    r.apply(
        &mut scene,
        info(Some("claude-opus-4-8"), None),
        t0,
        Transport::Jsonl,
    );
    assert_eq!(scene.agents[&id].model.as_deref(), Some("claude-opus-4-8"));
    r.apply(
        &mut scene,
        info(Some("claude-fable-5"), None),
        t0,
        Transport::Jsonl,
    );
    assert_eq!(scene.agents[&id].model.as_deref(), Some("claude-fable-5"));
    let t1 = t0 + Duration::from_secs(60);
    r.apply(&mut scene, info(None, Some("xhigh")), t1, Transport::Jsonl);
    assert_eq!(scene.agents[&id].model.as_deref(), Some("claude-fable-5"));
    let eff = scene.agents[&id].effort.clone().expect("effort cached");
    assert_eq!(&*eff.value, "xhigh");
    assert_eq!(eff.seen_at, t1);
    let t2 = t1 + Duration::from_secs(120);
    r.apply(&mut scene, info(None, Some("xhigh")), t2, Transport::Jsonl);
    assert_eq!(scene.agents[&id].effort.clone().unwrap().seen_at, t2);
}

#[test]
fn model_events_and_ultracode_for_an_unknown_agent_never_register() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let ghost = AgentId::from_parts("claude-code", "ses_ghost");
    let model_info = AgentEvent::ModelInfo {
        agent_id: ghost,
        model: Some("claude-fable-5".into()),
        effort: Some("xhigh".into()),
    };
    let model_hint = AgentEvent::ModelHint {
        agent_id: ghost,
        model: "claude-opus-5-5".into(),
    };
    let ultracode = AgentEvent::Ultracode {
        agent_id: ghost,
        on: true,
    };
    for transport in [Transport::Jsonl, Transport::Hook] {
        for event in [&model_info, &model_hint, &ultracode] {
            r.apply(
                &mut scene,
                event.clone(),
                SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
                transport,
            );
            assert!(
                scene.agents.is_empty(),
                "{event:?} must not register a slot ({transport:?})"
            );
        }
    }
}

/// Two facts with one producer each: "Turning ultracode on or off … leaves
/// the effort level unchanged"
/// (<https://code.claude.com/docs/en/model-config#adjust-effort-level>).
#[test]
fn a_cc_effort_level_and_ultracode_end_alike_in_either_order() {
    let id = AgentId::from_parts("claude-code", "ses_x");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let level = AgentEvent::ModelInfo {
        agent_id: id,
        model: None,
        effort: Some("xhigh".into()),
    };
    let ultracode = AgentEvent::Ultracode {
        agent_id: id,
        on: true,
    };
    let end = |order: [&AgentEvent; 2]| {
        let (mut r, mut scene) = (Reducer::new(), SceneState::uniform(4));
        start_at(&mut r, &mut scene, id, t0);
        for event in order {
            r.apply(&mut scene, event.clone(), t0, Transport::Jsonl);
        }
        let slot = &scene.agents[&id];
        (
            slot.effort.as_ref().map(|e| e.value.to_string()),
            slot.ultracode,
        )
    };
    let both = (Some("xhigh".to_owned()), true);
    assert_eq!(end([&level, &ultracode]), both);
    assert_eq!(end([&ultracode, &level]), both);
}

#[test]
fn a_model_hint_yields_only_to_a_model_info() {
    let id = AgentId::from_parts("claude-code", "ses_h");
    let hint = |model: &str| {
        (
            AgentEvent::ModelHint {
                agent_id: id,
                model: model.into(),
            },
            Transport::Hook,
        )
    };
    let info = |model: &str| {
        (
            AgentEvent::ModelInfo {
                agent_id: id,
                model: Some(model.into()),
                effort: None,
            },
            Transport::Jsonl,
        )
    };
    let (opus, sonnet) = (hint("claude-opus-5-5"), hint("claude-sonnet-5"));
    let (fable, haiku) = (info("claude-fable-5"), info("claude-haiku-5"));
    let confirmed = info("claude-opus-5-5");
    let effort_only = (
        AgentEvent::ModelInfo {
            agent_id: id,
            model: None,
            effort: Some("high".into()),
        },
        Transport::Jsonl,
    );
    let rows = [
        (
            "a hint replaces a hint past an effort that names no model",
            vec![&opus, &effort_only, &sonnet],
            "claude-sonnet-5",
        ),
        (
            "a hint fills an unset model",
            vec![&opus],
            "claude-opus-5-5",
        ),
        (
            "a hint replaces a hint",
            vec![&opus, &sonnet],
            "claude-sonnet-5",
        ),
        (
            "a model replaces a hint",
            vec![&opus, &fable],
            "claude-fable-5",
        ),
        (
            "a hint never replaces a model",
            vec![&fable, &opus],
            "claude-fable-5",
        ),
        (
            "a hint never replaces a model that equals the hint before it",
            vec![&opus, &confirmed, &sonnet],
            "claude-opus-5-5",
        ),
        (
            "the last model wins past a hint",
            vec![&fable, &opus, &haiku],
            "claude-haiku-5",
        ),
    ];
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for (row, events, model) in rows {
        let (mut r, mut scene) = (Reducer::new(), SceneState::uniform(4));
        start_at(&mut r, &mut scene, id, t0);
        for (event, from) in events {
            r.apply(&mut scene, event.clone(), t0, *from);
        }
        assert_eq!(scene.agents[&id].model.as_deref(), Some(model), "{row}");
    }
}

#[test]
fn ultracode_holds_until_it_turns_off() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "ses_u");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_at(&mut r, &mut scene, id, t0);
    let ultracode = |on| AgentEvent::Ultracode { agent_id: id, on };
    r.apply(&mut scene, ultracode(true), t0, Transport::Jsonl);
    // An hour is past the scene's effort TTL (`tooltip`'s private `EFFORT_TTL_SECS`).
    let later = t0 + Duration::from_secs(60 * 60);
    let level = AgentEvent::ModelInfo {
        agent_id: id,
        model: None,
        effort: Some("medium".into()),
    };
    let turn_end = AgentEvent::TurnEnd {
        agent_id: id,
        turn: None,
    };
    for event in [level, turn_end] {
        r.apply(&mut scene, event, later, Transport::Jsonl);
    }
    assert!(scene.agents[&id].ultracode);
    r.apply(&mut scene, ultracode(false), later, Transport::Jsonl);
    assert!(!scene.agents[&id].ultracode);
}

#[test]
fn usage_accumulates_saturating_and_stamps_the_last_reading() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "ses_u");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "ses_u".into(),
            cwd: PathBuf::from("/w"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    let usage = |fresh_tokens: u64| AgentEvent::usage(id, fresh_tokens, None);
    r.apply(&mut scene, usage(56_500), t0, Transport::Jsonl);
    let t1 = t0 + Duration::from_secs(30);
    r.apply(&mut scene, usage(120_000), t1, Transport::Jsonl);
    let slot = &scene.agents[&id];
    assert_eq!(slot.tokens_used, 176_500);
    let reading = slot.last_usage.expect("reading stamped");
    assert_eq!(reading.delta, 120_000);
    assert_eq!(reading.seen_at, t1);
    r.apply(&mut scene, usage(u64::MAX), t1, Transport::Jsonl);
    assert_eq!(scene.agents[&id].tokens_used, u64::MAX);
}

fn usage_of(agent_id: AgentId, fresh_tokens: u64, reading_id: Option<&str>) -> AgentEvent {
    AgentEvent::usage(agent_id, fresh_tokens, reading_id.map(Into::into))
}

fn usage_scene() -> (Reducer, SceneState, AgentId, SystemTime) {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "ses_m");
    let t0 = UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_at(&mut r, &mut scene, id, t0);
    (r, scene, id, t0)
}

#[test]
fn a_named_reading_counts_once_and_leaves_the_last_reading_alone() {
    let (mut r, mut scene, id, t0) = usage_scene();
    let t1 = t0 + Duration::from_secs(1);
    r.apply(
        &mut scene,
        usage_of(id, 100, Some("msg_1")),
        t0,
        Transport::Jsonl,
    );
    r.apply(
        &mut scene,
        usage_of(id, 100, Some("msg_1")),
        t1,
        Transport::Jsonl,
    );
    let slot = &scene.agents[&id];
    assert_eq!(slot.tokens_used, 100);
    assert_eq!(
        slot.last_usage.expect("stamped").seen_at,
        t0,
        "no second sheet"
    );

    r.apply(
        &mut scene,
        usage_of(id, 100, Some("msg_2")),
        t1,
        Transport::Jsonl,
    );
    assert_eq!(
        scene.agents[&id].tokens_used, 200,
        "equal, but its own reading"
    );
}

#[test]
fn an_unnamed_reading_counts_every_time() {
    let (mut r, mut scene, id, t0) = usage_scene();
    r.apply(&mut scene, usage_of(id, 100, None), t0, Transport::Jsonl);
    r.apply(&mut scene, usage_of(id, 100, None), t0, Transport::Jsonl);
    assert_eq!(scene.agents[&id].tokens_used, 200);
}

#[test]
fn a_reading_id_is_its_own_agents() {
    let (mut r, mut scene, id, t0) = usage_scene();
    let other = AgentId::from_parts("claude-code", "ses_n");
    start_at(&mut r, &mut scene, other, t0);
    for agent in [id, other] {
        r.apply(
            &mut scene,
            usage_of(agent, 100, Some("msg_1")),
            t0,
            Transport::Jsonl,
        );
    }
    assert_eq!(scene.agents[&id].tokens_used, 100);
    assert_eq!(scene.agents[&other].tokens_used, 100);
}

/// A slot gone takes its ids, as its calls go: its next life's readings are
/// new.
#[test]
fn a_slots_end_forgets_its_reading_ids() {
    let (mut r, mut scene, id, t0) = usage_scene();
    r.apply(
        &mut scene,
        usage_of(id, 100, Some("msg_1")),
        t0,
        Transport::Jsonl,
    );
    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);
    let reborn = t0 + EXIT_GRACE_WINDOW + Duration::from_millis(1);
    r.tick(&mut scene, reborn);
    assert!(!scene.agents.contains_key(&id));
    start_at(&mut r, &mut scene, id, reborn);
    r.apply(
        &mut scene,
        usage_of(id, 100, Some("msg_1")),
        reborn,
        Transport::Jsonl,
    );
    assert_eq!(scene.agents[&id].tokens_used, 100);
}

/// A rewritten transcript re-reads every reading in it, however old (omp's
/// workspace-dir change, copilot's rewind).
#[test]
fn a_live_slot_keeps_its_reading_ids_past_every_sweep() {
    let (mut r, mut scene, id, t0) = usage_scene();
    r.apply(
        &mut scene,
        usage_of(id, 100, Some("msg_1")),
        t0,
        Transport::Jsonl,
    );
    let later = t0 + STALE_BLOCKED_TIMEOUT + Duration::from_secs(1);
    proof_of_life(&mut r, &mut scene, id, later, Transport::Jsonl);
    r.tick(&mut scene, later);
    assert!(
        scene.agents[&id].exiting_at.is_none(),
        "precondition: still live"
    );
    r.apply(
        &mut scene,
        usage_of(id, 100, Some("msg_1")),
        later,
        Transport::Jsonl,
    );
    assert_eq!(scene.agents[&id].tokens_used, 100);
}

/// A slot's call ids last its life, as its reading ids do: a rewrite re-reads
/// calls of any age (omp's `moveTo`, its header-growing rewrites).
#[test]
fn a_live_slot_keeps_its_call_ids_past_every_sweep() {
    let (mut r, mut scene, id, t0) = usage_scene();
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("t1"),
        Some("Bash"),
        t0,
        Transport::Jsonl,
    );
    let later = t0 + STALE_BLOCKED_TIMEOUT + Duration::from_secs(1);
    // A probe vouches for its process, or the running call's own stale sweep
    // would end the slot first.
    proof_of_life(&mut r, &mut scene, id, later, Transport::Jsonl);
    r.tick(&mut scene, later);
    assert!(
        scene.agents[&id].exiting_at.is_none(),
        "precondition: still live"
    );
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("t1"),
        Some("Bash"),
        later,
        Transport::Jsonl,
    );
    assert_eq!(scene.agents[&id].tool_call_count, 1);
}

/// A resurrect keeps `tool_call_count`, so it keeps the call ids that built it.
#[test]
fn a_resurrect_keeps_its_call_ids() {
    let (mut r, mut scene, id, t0) = usage_scene();
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("t1"),
        Some("Bash"),
        t0,
        Transport::Jsonl,
    );
    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);
    let revived = t0 + EXIT_GRACE_WINDOW / 2;
    let restart = AgentEvent::SessionStart {
        agent_id: id,
        source: "claude-code".into(),
        session_id: "abc".into(),
        cwd: PathBuf::from("/"),
        parent_id: None,
    };
    r.apply(&mut scene, restart, revived, Transport::Hook);
    let slot = &scene.agents[&id];
    assert!(
        slot.exiting_at.is_none() && slot.tool_call_count == 1,
        "precondition: resurrected in place"
    );
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("t1"),
        Some("Bash"),
        revived,
        Transport::Jsonl,
    );
    assert_eq!(scene.agents[&id].tool_call_count, 1);
}

/// A resurrect keeps `model`, so a hint still yields to the `ModelInfo` that
/// set it.
#[test]
fn a_resurrect_keeps_its_models_owner() {
    let (mut r, mut scene, id, t0) = usage_scene();
    let info = AgentEvent::ModelInfo {
        agent_id: id,
        model: Some("claude-fable-5".into()),
        effort: None,
    };
    r.apply(&mut scene, info, t0, Transport::Jsonl);
    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);
    let revived = t0 + EXIT_GRACE_WINDOW / 2;
    let restart = AgentEvent::SessionStart {
        agent_id: id,
        source: "claude-code".into(),
        session_id: "abc".into(),
        cwd: PathBuf::from("/"),
        parent_id: None,
    };
    r.apply(&mut scene, restart, revived, Transport::Hook);
    assert!(
        scene.agents[&id].exiting_at.is_none(),
        "precondition: resurrected in place"
    );
    let hint = AgentEvent::ModelHint {
        agent_id: id,
        model: "claude-opus-5-5".into(),
    };
    r.apply(&mut scene, hint, revived, Transport::Hook);
    assert_eq!(scene.agents[&id].model.as_deref(), Some("claude-fable-5"));
}

/// A call the dead life left open ended with it: its late gate raises no wait
/// on the revived slot.
#[test]
fn a_dead_lifes_open_call_raises_no_wait_after_a_resurrect() {
    let (mut r, mut scene, id, t0) = usage_scene();
    tool_use_start(
        &mut r,
        &mut scene,
        id,
        Some("t1"),
        Some("Bash"),
        t0,
        Transport::Hook,
    );
    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);
    let revived = t0 + EXIT_GRACE_WINDOW / 2;
    let restart = AgentEvent::SessionStart {
        agent_id: id,
        source: "claude-code".into(),
        session_id: "abc".into(),
        cwd: PathBuf::from("/"),
        parent_id: None,
    };
    r.apply(&mut scene, restart, revived, Transport::Hook);
    assert!(
        scene.agents[&id].exiting_at.is_none(),
        "precondition: resurrected in place"
    );
    crate::user_action_request_for(
        &mut r,
        &mut scene,
        id,
        "permission",
        Some("t1"),
        revived,
        Transport::Jsonl,
    );
    assert_eq!(scene.agents[&id].state, ActivityState::Idle);
}

#[test]
fn usage_for_an_unknown_agent_never_registers() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let ghost = AgentId::from_parts("claude-code", "ses_ghost_u");
    for transport in [Transport::Jsonl, Transport::Hook] {
        r.apply(
            &mut scene,
            AgentEvent::usage(ghost, 1_000_000, None),
            SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
            transport,
        );
        assert!(
            scene.agents.is_empty(),
            "Usage must not register a slot ({transport:?})"
        );
    }
}

#[test]
fn hook_identity_registers_unknown_id_with_real_identity() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "gated-sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    r.apply(
        &mut scene,
        AgentEvent::Identity {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "gated-sess".into(),
            cwd: Some(PathBuf::from("/Users/me/repo")),
            pid: None,
        },
        t0,
        Transport::Hook,
    );

    let slot = scene
        .agents
        .get(&id)
        .expect("hook Identity must register the slot");
    assert_eq!(
        &*slot.label, "cc·repo",
        "the normal minted label, NOT a blank #N ordinal"
    );
    assert_eq!(&*slot.source, "claude-code");
    assert_eq!(&*slot.session_id, "gated-sess");
    assert_eq!(&*slot.cwd, std::path::Path::new("/Users/me/repo"));
    assert!(
        !slot.unknown_cwd,
        "real-cwd registration — not an unknown-cwd ghost"
    );
    assert_eq!(slot.desk, desk(0, 0));
    assert!(
        matches!(slot.state, ActivityState::Idle),
        "Identity itself sets no activity state — the paired activity event does"
    );
}

#[test]
fn hook_identity_without_cwd_registers_reap_exempt_blank_cwd() {
    use pixtuoid_core::state::reducer::STALE_UNKNOWN_CWD_TIMEOUT;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("codex", "cx-sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    r.apply(
        &mut scene,
        AgentEvent::Identity {
            agent_id: id,
            source: "codex".into(),
            session_id: "cx-sess".into(),
            cwd: None,
            pid: None,
        },
        t0,
        Transport::Hook,
    );

    let slot = scene.agents.get(&id).expect("registered");
    assert_eq!(&*slot.label, "cx#1", "no cwd → ordinal label");
    assert_eq!(&*slot.source, "codex", "source still lands");
    assert_eq!(&*slot.session_id, "cx-sess", "session_id still lands");
    assert!(!slot.unknown_cwd, "process-proven — reap-exempt");

    r.tick(
        &mut scene,
        t0 + STALE_UNKNOWN_CWD_TIMEOUT + Duration::from_secs(60),
    );
    assert!(
        scene
            .agents
            .get(&id)
            .is_some_and(|s| s.exiting_at.is_none()),
        "must outlive the 3-min unknown-cwd reap"
    );
}

#[test]
fn hook_identity_on_existing_unknown_cwd_slot_clears_ghost_reap() {
    use pixtuoid_core::state::reducer::STALE_UNKNOWN_CWD_TIMEOUT;
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("codex", "cx-revive");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "codex".into(),
            session_id: "cx-revive".into(),
            cwd: PathBuf::from(""),
            parent_id: None,
        },
        t0,
        Transport::Jsonl,
    );
    assert!(
        scene.agents.get(&id).unwrap().unknown_cwd,
        "empty-cwd JSONL registration arms the ghost reap"
    );

    r.apply(
        &mut scene,
        AgentEvent::Identity {
            agent_id: id,
            source: "codex".into(),
            session_id: "cx-revive".into(),
            cwd: None,
            pid: None,
        },
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    user_action_request(
        &mut r,
        &mut scene,
        id,
        "permission",
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    assert!(
        !scene.agents.get(&id).unwrap().unknown_cwd,
        "a hook Identity is proof of life — the ghost reap must disarm on the existing-slot branch too"
    );

    r.tick(
        &mut scene,
        t0 + STALE_UNKNOWN_CWD_TIMEOUT + Duration::from_secs(60),
    );
    assert!(
        scene
            .agents
            .get(&id)
            .is_some_and(|s| s.exiting_at.is_none()),
        "a process-proven-alive RequiresAction session must outlive the 3-min unknown-cwd reap"
    );
}

/// agy's transcript names no folder, so its first sight registers the desk
/// without one, and a hook that isn't a start brings it.
#[test]
fn a_hook_identity_heals_a_missing_cwd_and_the_name_it_left_open() {
    for (title, want) in [(None, "ag\u{b7}proj"), (Some("fix login"), "fix login")] {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        let id = AgentId::from_parts("antigravity", "c1");
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let start = AgentEvent::SessionStart {
            agent_id: id,
            source: "antigravity".into(),
            session_id: "c1".into(),
            cwd: PathBuf::new(),
            parent_id: None,
        };
        let rename = title.map(|label| AgentEvent::Rename {
            agent_id: id,
            label: label.into(),
        });
        for event in [Some(start), rename].into_iter().flatten() {
            r.apply(&mut scene, event, t0, Transport::Jsonl);
        }
        let identity = AgentEvent::Identity {
            agent_id: id,
            source: "antigravity".into(),
            session_id: "c1".into(),
            cwd: Some(PathBuf::from("/work/proj")),
            pid: None,
        };
        r.apply(&mut scene, identity, t0, Transport::Hook);

        let slot = scene.agents.get(&id).unwrap();
        assert_eq!(&*slot.cwd, std::path::Path::new("/work/proj"));
        assert!(!slot.unknown_cwd);
        assert_eq!(&*slot.label, want);
    }
}

#[test]
fn hook_identity_does_not_clobber_existing_identity() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "sess".into(),
            cwd: PathBuf::from("/Users/me/repo-a"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::Identity {
            agent_id: id,
            source: "codex".into(),
            session_id: "other-sess".into(),
            cwd: Some(PathBuf::from("/Users/me/repo-b")),
            pid: None,
        },
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );

    let slot = scene.agents.get(&id).unwrap();
    assert_eq!(&*slot.source, "claude-code");
    assert_eq!(&*slot.session_id, "sess");
    assert_eq!(&*slot.cwd, std::path::Path::new("/Users/me/repo-a"));
    assert_eq!(&*slot.label, "cc·repo-a");
}

#[test]
fn hook_identity_respects_the_straggler_window() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "exited-invisible");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    sess_end(&mut r, &mut scene, id, false, t0, Transport::Hook);
    r.apply(
        &mut scene,
        AgentEvent::Identity {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "exited-invisible".into(),
            cwd: Some(PathBuf::from("/Users/me/repo")),
            pid: None,
        },
        t0 + Duration::from_millis(50),
        Transport::Hook,
    );
    assert!(
        !scene.agents.contains_key(&id),
        "an id that just ended must not be re-registered by a reordered Identity"
    );
}

#[test]
fn jsonl_identity_is_a_no_op() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "replayed-sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    r.apply(
        &mut scene,
        AgentEvent::Identity {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "replayed-sess".into(),
            cwd: Some(PathBuf::from("/Users/me/repo")),
            pid: None,
        },
        t0,
        Transport::Jsonl,
    );
    assert!(
        scene.agents.is_empty(),
        "a JSONL Identity must not register a slot"
    );
}

#[test]
fn a_hook_identity_with_no_free_desk_registers_unseated() {
    use pixtuoid_core::state::MAX_FLOORS;
    let mut scene = SceneState::new([0; MAX_FLOORS]);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("claude-code", "gated-sess");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    r.apply(
        &mut scene,
        AgentEvent::Identity {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "gated-sess".into(),
            cwd: Some(PathBuf::from("/Users/me/repo")),
            pid: None,
        },
        t0,
        Transport::Hook,
    );
    let slot = scene
        .agents
        .get(&id)
        .expect("registered, though no desk is free");
    assert_eq!(slot.desk, None, "unseated");
}

fn connected_set<const N: usize>(srcs: [&str; N]) -> std::collections::HashSet<String> {
    srcs.iter().map(|s| s.to_string()).collect()
}

#[test]
fn reconcile_connected_evicts_disconnected_sources_and_cascades_subtree() {
    let mut scene = SceneState::uniform(8);
    let mut reducer = Reducer::new();
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    let (cc_parent, cc_child) = delegating_pair(&mut reducer, &mut scene, "x", now);
    let cx = AgentId::from_transcript_path("/p/cx.jsonl");
    reducer.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: cx,
            source: "codex".into(),
            session_id: "cx".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        now,
        Transport::Hook,
    );

    reducer.reconcile_connected(&mut scene, &connected_set(["codex"]), now);

    assert!(
        scene.agents.get(&cc_parent).unwrap().exiting_at.is_some(),
        "the disconnected source's agent exits"
    );
    assert!(
        scene.agents.get(&cc_child).unwrap().exiting_at.is_some(),
        "its subtree cascades out"
    );
    assert!(
        scene.agents.get(&cx).unwrap().exiting_at.is_none(),
        "a CONNECTED source is untouched"
    );
}

#[test]
fn reconcile_connected_is_idempotent_on_already_exiting() {
    let mut scene = SceneState::uniform(4);
    let mut reducer = Reducer::new();
    let id = AgentId::from_transcript_path("/p/a.jsonl");
    let t1 = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
    start_at(&mut reducer, &mut scene, id, t1);

    let none = connected_set([]);
    reducer.reconcile_connected(&mut scene, &none, t1);
    let first = scene.agents.get(&id).unwrap().exiting_at;
    assert!(first.is_some(), "first reconcile marks exiting");

    reducer.reconcile_connected(&mut scene, &none, t1 + Duration::from_secs(2));
    assert_eq!(
        scene.agents.get(&id).unwrap().exiting_at,
        first,
        "already-exiting slot's exiting_at is left untouched"
    );
}
