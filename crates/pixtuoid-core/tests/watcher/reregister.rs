use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use tokio::sync::mpsc;

use pixtuoid_core::AgentId;
use pixtuoid_core::harness::WireLine;
use pixtuoid_core::source::AgentEvent;
use pixtuoid_core::source::Source;
use pixtuoid_core::source::Transport;
use pixtuoid_core::source::codex::CodexSource;

use crate::today::spawn_source;
use crate::{
    Watched, a_first_sight_ends, append, collect_until, fast_watch, recorded, split_before_last,
    stage, start_id, write_lines,
};

#[tokio::test]
async fn in_flight_multi_turn_codex_child_revives_and_relinks_on_its_next_turn() {
    use pixtuoid_core::source::decoder::decode_hook_payload;
    use pixtuoid_core::state::reducer::{CHILD_END_GATE_TTL, EXIT_GRACE_WINDOW, STRAGGLER_TTL};
    use pixtuoid_core::{ActivityState, Reducer, SceneState};

    fast_watch();
    let dir = TempDir::new().unwrap();
    let sessions_root = dir.path().to_path_buf();
    let child_uuid = "0e000000-0000-7000-8000-0000000000e1";
    let rollout = sessions_root.join(format!("rollout-2026-06-11T10-00-00-{child_uuid}.jsonl"));
    let parent = AgentId::from_parts("codex", "parent-sess");
    let child = AgentId::from_parts("codex", child_uuid);

    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let apply_hook = |r: &mut Reducer, scene: &mut SceneState, payload: serde_json::Value| {
        for ev in decode_hook_payload(payload).expect("hook payload decodes") {
            r.apply(scene, ev, SystemTime::now(), Transport::Hook);
        }
    };

    apply_hook(
        &mut r,
        &mut scene,
        serde_json::json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "parent-sess",
            "_pixtuoid_source": "codex",
            "cwd": "/repo",
        }),
    );
    apply_hook(
        &mut r,
        &mut scene,
        serde_json::json!({
            "hook_event_name": "SubagentStart",
            "session_id": "parent-sess",
            "agent_id": child_uuid,
            "cwd": "/repo",
            "_pixtuoid_source": "codex",
        }),
    );
    assert_eq!(
        scene.agents.get(&child).map(|s| s.parent_id),
        Some(Some(parent)),
        "first life: the child registers with the parent link"
    );

    let src = CodexSource { sessions_root };
    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(64);
    let watcher_task = tokio::spawn(async move { Box::new(src).run(tx).await });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let meta = serde_json::json!({
        "type": "session_meta",
        "payload": { "id": child_uuid, "cwd": "/repo" }
    });
    let work = serde_json::json!({
        "type": "event_msg",
        "payload": { "type": "task_started", "turn_id": "t1" }
    });
    write_lines(&rollout, &[meta, work]).await;
    let claim = collect_until(
        &mut rx,
        "the watcher must claim the child's flat rollout",
        |e| start_id(e) == Some(child),
    )
    .await;
    for (transport, ev) in claim {
        r.apply(&mut scene, ev, SystemTime::now(), transport);
    }

    let end = serde_json::json!({
        "type": "event_msg",
        "payload": { "type": "task_complete", "turn_id": "t1" }
    });
    append(&rollout, &format!("{end}\n"));
    let ended = SystemTime::now();
    let read = collect_until(
        &mut rx,
        "the watcher must read the child's turn end",
        |e| matches!(e, AgentEvent::TurnEnd { agent_id, .. } if *agent_id == child),
    )
    .await;
    for (transport, ev) in read {
        r.apply(&mut scene, ev, ended, transport);
    }
    r.tick(
        &mut scene,
        ended + EXIT_GRACE_WINDOW + Duration::from_millis(1),
    );
    assert!(
        !scene.agents.contains_key(&child),
        "the child's first life is GC'd after its turn end"
    );

    let next = serde_json::json!({
        "type": "event_msg",
        "payload": { "type": "task_started", "turn_id": "t2" }
    });
    append(&rollout, &format!("{next}\n"));
    let revival = collect_until(
        &mut rx,
        "turn N+1 must re-send the held claim's start, then its turn's",
        |e| matches!(e, AgentEvent::TurnStart { agent_id, .. } if *agent_id == child),
    )
    .await;
    assert!(
        revival.iter().any(|(_, e)| start_id(e) == Some(child)),
        "turn N+1 re-sent no start of the held claim"
    );
    // Inside the straggler window and the #244 gate, which a start the rollout
    // wrote after the end it reads passes.
    let turn = ended + EXIT_GRACE_WINDOW + Duration::from_millis(1);
    assert!(turn < ended + STRAGGLER_TTL && turn < ended + CHILD_END_GATE_TTL);
    for (transport, ev) in revival {
        r.apply(&mut scene, ev, turn, transport);
    }
    let slot = scene
        .agents
        .get(&child)
        .expect("turn N+1 must re-register the child");
    assert!(
        slot.exiting_at.is_none() && slot.state == ActivityState::Running { item: None },
        "turn N+1 left the child out of work: {:?}",
        slot.state
    );
    assert_eq!(
        scene.agents.get(&child).map(|s| s.parent_id),
        Some(Some(parent)),
        "the revived child must re-link to the remembered parent (the #249 \
         ledger), not register as an orphan"
    );
    watcher_task.abort();
}

/// The reducer forgets a claimed session on its own (the stale sweep, a
/// disconnect's reconcile), and the session's next read that
/// shows life registers it again, renaming nothing yet under the label its
/// reads last gave it: omp's is its transcript's title.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_claim_the_reducer_forgot_registers_again_on_its_next_live_read() {
    use std::collections::HashSet;

    use pixtuoid_core::SceneState;
    use pixtuoid_core::harness::{Drive, sweep_through};
    use pixtuoid_core::state::reducer::{EXIT_GRACE_WINDOW, Reducer, STALE_BLOCKED_TIMEOUT};

    const DESKS: usize = 8;
    /// What forgets the session.
    type Forget = (&'static str, fn(&mut Watched));
    let forgets: [Forget; 2] = [
        ("the stale sweep", |fold| {
            let swept = fold.at + STALE_BLOCKED_TIMEOUT * 2;
            sweep_through(&mut fold.reducer, &mut fold.scene, fold.at, swept);
            fold.at = swept + EXIT_GRACE_WINDOW * 2;
            fold.reducer.tick(&mut fold.scene, fold.at);
        }),
        ("a disconnect's reconcile", |fold| {
            fold.reducer
                .reconcile_connected(&mut fold.scene, &HashSet::new(), fold.at);
            fold.at += EXIT_GRACE_WINDOW * 2;
            fold.reducer.tick(&mut fold.scene, fold.at);
        }),
    ];
    let is_call = |e: &AgentEvent| matches!(e, AgentEvent::ToolUseStart { .. });
    for (source, scenario) in [("copilot", "tool-run-hermetic"), ("omp", "ask-hermetic")] {
        let (transcript, dir) = recorded(source, scenario);
        let (head, tail) = split_before_last(source, &transcript, is_call);
        let drive = Drive::transcript_at(source, &transcript).expect("a transcript source");
        let renames = |line: &WireLine| {
            (drive.lines([line]).events.iter()).any(|e| matches!(e, AgentEvent::Rename { .. }))
        };
        // Cut where the transcript names its session again, so only the
        // re-registration can name the slot it brings back.
        let tail: Vec<WireLine> = tail.into_iter().take_while(|l| !renames(l)).collect();
        let calls = (drive.lines(&tail).events.iter())
            .filter(|e| is_call(e))
            .count();
        for (forget, forgotten) in forgets {
            let case = format!("{source}, {forget}");
            let (root, path) = stage(&transcript, &dir, &WireLine::file_text(&head));
            let (tx, rx) = mpsc::channel(64);
            let handle = spawn_source(source, root.path().to_path_buf(), tx);
            let mut fold = Watched::new(rx, Reducer::new(), SystemTime::now());
            fold.scene = SceneState::uniform(DESKS);
            let ends = a_first_sight_ends(source, &transcript, &head);
            let first_sight = fold.until(&case, ends).await;
            let id = first_sight
                .iter()
                .find_map(|e| match e {
                    AgentEvent::SessionStart { agent_id, .. } => Some(*agent_id),
                    _ => None,
                })
                .expect("first sight registers it");
            let named = |events: &[AgentEvent]| {
                events.iter().rev().find_map(|e| match e {
                    AgentEvent::Rename { agent_id, label } if *agent_id == id => {
                        Some(label.clone())
                    }
                    _ => None,
                })
            };
            let label = fold.scene.agents[&id].label.text();
            forgotten(&mut fold);
            assert!(fold.scene.agents.is_empty(), "{case}: not forgotten");

            append(&path, &WireLine::file_text(&tail));
            let again = fold.until(&case, is_call).await;
            handle.abort();
            let slot = fold.scene.agents.get(&id);
            assert_eq!(
                slot.map(|s| (s.tool_call_count as usize, s.label.text())),
                Some((calls, label)),
                "{case}: {again:?}"
            );
            assert_eq!(named(&again), None, "{case}: a re-registration renames");
        }
    }
}

/// omp's session picker renames a session no process runs by appending to its
/// file, past its end (as the 19.9.0 linux-x64 binary wrote it, its ids and
/// stamps aside): the name brings no one back, and the next turn does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rename_of_an_ended_omp_session_registers_nothing() {
    let (transcript, dir) = recorded("omp", "tool-run-hermetic");
    let lines = WireLine::read_recorded(&transcript).expect("recorded");
    let (root, path) = stage(&transcript, &dir, &WireLine::file_text(&lines));
    let (tx, mut rx) = mpsc::channel(64);
    let handle = spawn_source("omp", root.path().to_path_buf(), tx);
    // Its rename is read by a walk of its own, past the boot scan that parks the
    // ended file.
    let marker = root.path().join("2026-12-31T00-00-00-000Z_marker.jsonl");
    append(
        &marker,
        "{\"type\":\"session\",\"id\":\"marker\",\"cwd\":\"/r\"}\n",
    );
    let boot = collect_until(&mut rx, "the marker", |e| start_id(e).is_some()).await;
    let marked = boot.iter().find_map(|(_, e)| start_id(e));
    append(
        &marker,
        "{\"type\":\"message\",\"message\":{\"role\":\"user\"}}\n{\"type\":\"title_change\",\"title\":\"marker\"}\n",
    );
    let is_rename = |e: &AgentEvent| matches!(e, AgentEvent::Rename { .. });
    collect_until(&mut rx, "the marker's walk", is_rename).await;

    let stamps = r#""id":"50cb7c56","parentId":"f7bc6a0b","timestamp":"2026-12-31T00:52:38.525Z""#;
    append(
        &path,
        &format!("{{\"type\":\"title_change\",{stamps},\"title\":\"zed\",\"source\":\"user\"}}\n"),
    );
    let named = collect_until(&mut rx, "its new name", is_rename).await;
    let started = |events: &[(Transport, AgentEvent)]| {
        (events.iter().filter_map(|(_, e)| start_id(e))).find(|id| Some(*id) != marked)
    };
    assert_eq!(started(&named), None, "{named:?}");

    append(
        &path,
        &format!(
            "{{\"type\":\"message\",{stamps},\"message\":{{\"role\":\"user\",\"content\":[]}}}}\n"
        ),
    );
    let resumed = collect_until(&mut rx, "its next turn", |e| start_id(e).is_some()).await;
    assert!(started(&resumed).is_some(), "{resumed:?}");
    handle.abort();
}
