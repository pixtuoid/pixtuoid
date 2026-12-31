use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

use pixtuoid_core::source::AgentEvent;
use pixtuoid_core::source::Transport;
use pixtuoid_core::{AgentId, Reducer, SceneState};

use crate::{
    TRAIL, Watched, a_replay_closes, append, cc_watcher, collect_for, collect_until,
    copilot_start_line, copilot_tool_line, recorded, spawn_copilot, split_before_last, stage,
    starts_call, text, today::spawn_source, write_lines,
};

#[tokio::test]
async fn watcher_emits_session_start_then_activity_for_tool_use() {
    let dir = TempDir::new().unwrap();
    let session_dir = dir.path().join("ses-abc");
    tokio::fs::create_dir_all(&session_dir).await.unwrap();
    let transcript = session_dir.join("events.jsonl");

    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(32);
    let handle = spawn_copilot(dir.path().to_path_buf(), tx);

    tokio::time::sleep(Duration::from_millis(50)).await;

    let mut f = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&transcript)
        .await
        .unwrap();
    let lines = [
        copilot_start_line("ses-abc", "/repo"),
        copilot_tool_line("tu_1", "bash"),
    ];
    for line in lines {
        f.write_all(format!("{line}\n").as_bytes()).await.unwrap();
    }
    f.flush().await.unwrap();
    drop(f);

    let mut events = collect_until(&mut rx, "a ToolUseStart from the JSONL watcher", |e| {
        matches!(e, AgentEvent::ToolUseStart { .. })
    })
    .await;
    let activity = events
        .pop()
        .map(|(t, e)| (t, e.agent_id()))
        .expect("collect_until ends on its event");
    let starts: Vec<_> = events
        .iter()
        .filter(|(_, e)| matches!(e, AgentEvent::SessionStart { .. }))
        .map(|(t, e)| (*t, e.agent_id()))
        .collect();
    assert!(
        !starts.is_empty(),
        "expected SessionStart from JSONL watcher"
    );
    // The SessionStart key (id_derive) and the per-line decode key
    // (transcript_path_str) are computed at two different walk_jsonl sites —
    // they diverged on the windows runner.
    assert!(
        starts
            .iter()
            .all(|start| *start == (Transport::Jsonl, activity.1)),
        "SessionStart and per-line events must share one AgentId: {starts:?} vs {activity:?}"
    );
    assert_eq!(activity.0, Transport::Jsonl);
    handle.abort();
}

#[tokio::test]
async fn watcher_does_not_consume_partial_trailing_line() {
    let dir = TempDir::new().unwrap();
    let session_dir = dir.path().join("ses-abc");
    tokio::fs::create_dir_all(&session_dir).await.unwrap();
    let transcript = session_dir.join("events.jsonl");

    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(32);
    let handle = spawn_copilot(dir.path().to_path_buf(), tx);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let complete = copilot_tool_line("tu_1", "bash");
    let partial_head = r#"{"type":"tool.execution_start","data":{"toolCallId":"tu_2","toolName":"view","arguments":{"path":"/etc/host"#;
    let mut f = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&transcript)
        .await
        .unwrap();
    f.write_all(format!("{complete}\n{partial_head}").as_bytes())
        .await
        .unwrap();
    f.flush().await.unwrap();
    drop(f);

    let mut seen = collect_until(&mut rx, "tu_1 from the complete line", starts_call("tu_1")).await;
    seen.extend(collect_for(&mut rx, TRAIL, "past the complete line").await);
    assert!(
        !seen.iter().any(|(_, e)| starts_call("tu_2")(e)),
        "tu_2 came from a partial line and must not be emitted yet: {seen:?}"
    );

    let partial_tail = "s\"}}}\n";
    let mut f = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .await
        .unwrap();
    f.write_all(partial_tail.as_bytes()).await.unwrap();
    f.flush().await.unwrap();
    drop(f);

    collect_until(
        &mut rx,
        "tu_2 should appear after partial line is completed",
        starts_call("tu_2"),
    )
    .await;

    handle.abort();
}

#[tokio::test]
async fn watcher_resets_cursor_on_truncation_below_cursor() {
    let dir = TempDir::new().unwrap();
    let session_dir = dir.path().join("trunc");
    tokio::fs::create_dir_all(&session_dir).await.unwrap();
    let transcript = session_dir.join("events.jsonl");

    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(64);
    let handle = spawn_copilot(dir.path().to_path_buf(), tx);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let tool_line = |id: &str| copilot_tool_line(id, "bash").to_string();

    // Long first line so the cursor advances well past a later short one.
    let long = tool_line("tu_long") + &" ".repeat(400);
    tokio::fs::write(&transcript, format!("{long}\n"))
        .await
        .unwrap();

    collect_until(&mut rx, "the first long line", starts_call("tu_long")).await;

    let fresh = tool_line("tu_fresh");
    tokio::fs::write(&transcript, format!("{fresh}\n"))
        .await
        .unwrap();

    collect_until(
        &mut rx,
        "after truncation the cursor must reset so the fresh line decodes",
        starts_call("tu_fresh"),
    )
    .await;
    handle.abort();
}

#[tokio::test]
async fn watcher_skips_non_utf8_line_and_keeps_going() {
    let dir = TempDir::new().unwrap();
    let session_dir = dir.path().join("nonutf8");
    tokio::fs::create_dir_all(&session_dir).await.unwrap();
    let transcript = session_dir.join("events.jsonl");

    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(32);
    let handle = spawn_copilot(dir.path().to_path_buf(), tx);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let valid = copilot_tool_line("tu_valid", "bash");
    // Invalid-UTF8 bytes can't go through serde_json — write them raw.
    let mut bytes: Vec<u8> = vec![0xff, 0xfe, b'\n'];
    bytes.extend_from_slice(format!("{valid}\n").as_bytes());
    let mut f = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&transcript)
        .await
        .unwrap();
    f.write_all(&bytes).await.unwrap();
    f.flush().await.unwrap();
    drop(f);

    collect_until(
        &mut rx,
        "a non-UTF8 line must be skipped, not block the following valid line",
        starts_call("tu_valid"),
    )
    .await;
    handle.abort();
}

/// Lost events are rescanned for at once, not at the poll: a polled walk
/// reports an unreadable directory as an error each pass, as a recursive
/// watch reports a subtree it failed to cover.
#[cfg(unix)]
#[tokio::test]
async fn watcher_rescans_at_once_when_events_may_have_been_lost() {
    use crate::sealed::Sealed;
    use crate::{codex_watcher, vouch_snapshot};
    let dir = TempDir::new().unwrap();
    // A root reads it anyway, and then this proves nothing.
    let Some(_sealed) = Sealed::within(dir.path()) else {
        return;
    };
    let uuid = "01000000-0000-7000-8000-0000000000ad";
    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(32);
    let watcher = codex_watcher(dir.path().to_path_buf())
        .with_poll_interval(Duration::from_secs(3600))
        .with_liveness_probe(std::sync::Arc::new(move || vouch_snapshot(&[uuid])));
    let handle = tokio::spawn(async move { watcher.run(tx).await });

    // Each pass vouches the probe's id once, the boot's first.
    let mut passes = 0;
    collect_until(&mut rx, "a pass past the boot's", |e| {
        passes += usize::from(matches!(e, AgentEvent::ProofOfLife { .. }));
        passes == 2
    })
    .await;
    handle.abort();
}

/// The slot follows its session's move, which can be all a read holds, keeps the
/// folder past the next read's repeated registration, and a restart reads it
/// too.
#[tokio::test]
async fn a_moved_copilot_session_goes_by_its_new_folder() {
    let dir = TempDir::new().unwrap();
    let session_dir = dir.path().join("ses-abc");
    tokio::fs::create_dir_all(&session_dir).await.unwrap();
    let transcript = session_dir.join("events.jsonl");
    write_lines(
        &transcript,
        &[
            copilot_start_line("ses-abc", "/work/old"),
            copilot_tool_line("before", "bash"),
        ],
    )
    .await;
    let watch = || {
        let (tx, rx) = mpsc::channel(64);
        let handle = spawn_copilot(dir.path().to_path_buf(), tx);
        (handle, Watched::new(rx, Reducer::new(), SystemTime::now()))
    };
    let goes_by = |fold: &Watched| {
        let slots: Vec<_> = fold.scene.agents.values().collect();
        let [slot] = slots[..] else {
            panic!("{} slots", slots.len());
        };
        (slot.cwd.to_path_buf(), slot.label.to_string())
    };
    let old = (Path::new("/work/old").to_path_buf(), "cp·old".to_owned());
    let new = (Path::new("/work/new").to_path_buf(), "cp·new".to_owned());

    let (handle, mut live) = watch();
    live.until("the first folder", starts_call("before")).await;
    assert_eq!(goes_by(&live), old);

    let moved = serde_json::json!({
        "type": "session.context_changed",
        "data": { "cwd": "/work/new" }
    });
    append(&transcript, &format!("{moved}\n"));
    live.until("the move", |ev| matches!(ev, AgentEvent::Cwd { .. }))
        .await;
    assert_eq!(goes_by(&live), new, "the move");

    append(
        &transcript,
        &format!("{}\n", copilot_tool_line("after", "bash")),
    );
    live.until("the read after it", starts_call("after")).await;
    assert_eq!(goes_by(&live), new, "the read after it");
    handle.abort();

    let (handle, mut restarted) = watch();
    restarted.until("a restart", starts_call("after")).await;
    assert_eq!(goes_by(&restarted), new, "a restart");
    handle.abort();
}

/// `id`'s desk alone in the office, as a Claude Code hook run in `cwd` seats it.
fn seat_by_hook(fold: &mut Watched, id: AgentId, cwd: &str) {
    let hook = AgentEvent::Identity {
        agent_id: id,
        source: "claude-code".into(),
        session_id: "ses".into(),
        cwd: Some(cwd.into()),
        pid: None,
    };
    fold.scene = SceneState::uniform(4);
    fold.reducer = Reducer::new();
    (fold.reducer).apply(&mut fold.scene, hook, fold.at, Transport::Hook);
    assert_eq!(&*fold.scene.agents[&id].cwd, Path::new(cwd));
}

/// The line a Codex thread's settings are saved on
/// (`codex/fixtures/tool-run-hermetic`).
fn codex_settings_line(thread: &str, cwd: &str) -> serde_json::Value {
    serde_json::json!({"type": "event_msg", "payload": {
        "type": "thread_settings_applied", "thread_id": thread,
        "thread_settings": {"cwd": cwd}}})
}

/// A resume elsewhere saves its changed settings before any prompt
/// (<https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/core/src/session/mod.rs#L2075-L2093>)
/// and writes no second head
/// (<https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/rollout/src/recorder.rs#L1043-L1064>).
#[tokio::test]
async fn a_codex_session_resumed_elsewhere_goes_by_the_folder_it_runs_in() {
    use crate::{codex_meta_line, codex_watcher, codex_work_line};
    const UUID: &str = "0a0a0a0a-0b0b-7c0c-8d0d-0e0e0e0e0e0e";
    let dir = TempDir::new().unwrap();
    let path = dir
        .path()
        .join(format!("rollout-2026-01-01T00-00-00-{UUID}.jsonl"));
    let lines = [codex_meta_line(UUID, "/work/a"), codex_work_line()];
    write_lines(&path, &lines).await;
    let (tx, rx) = mpsc::channel(64);
    let watcher = codex_watcher(dir.path().to_path_buf());
    let handle = tokio::spawn(async move { watcher.run(tx).await });
    let mut fold = Watched::new(rx, Reducer::new(), SystemTime::now());
    fold.until("the first run", a_replay_closes()).await;

    append(
        &path,
        &format!("{}\n", codex_settings_line(UUID, "/work/b")),
    );
    fold.until("the resume", |ev| matches!(ev, AgentEvent::Cwd { .. }))
        .await;
    let slot = &fold.scene.agents[&AgentId::from_parts("codex", UUID)];
    let got = (&*slot.cwd, &*slot.label);
    assert_eq!(got, (Path::new("/work/b"), "cx·b"));
    handle.abort();
}

/// A fork's own head comes first, then its parent's lines, then its own
/// settings
/// (<https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/core/src/session/mod.rs#L2140-L2149>).
#[tokio::test]
async fn a_codex_fork_goes_by_its_own_folder_and_not_its_parents() {
    use crate::{codex_meta_line, codex_watcher, codex_work_line};
    const PARENT: &str = "0a0a0a0a-0b0b-7c0c-8d0d-0e0e0e0e0e0e";
    const FORK: &str = "0a0a0a0a-0b0b-7c0c-8d0d-0f0f0f0f0f0f";
    let dir = TempDir::new().unwrap();
    let path = dir
        .path()
        .join(format!("rollout-2026-01-01T00-00-00-{FORK}.jsonl"));
    let lines = [
        codex_meta_line(FORK, "/work/b"),
        serde_json::json!({"type": "turn_context", "payload": {"cwd": "/work/a"}}),
        codex_settings_line(PARENT, "/work/a"),
        codex_work_line(),
        codex_settings_line(FORK, "/work/b"),
    ];
    write_lines(&path, &lines).await;
    let (tx, rx) = mpsc::channel(64);
    let watcher = codex_watcher(dir.path().to_path_buf());
    let handle = tokio::spawn(async move { watcher.run(tx).await });
    let mut fold = Watched::new(rx, Reducer::new(), SystemTime::now());
    fold.until("the fork", a_replay_closes()).await;
    let slot = &fold.scene.agents[&AgentId::from_parts("codex", FORK)];
    let got = (&*slot.cwd, &*slot.label);
    assert_eq!(got, (Path::new("/work/b"), "cx·b"));
    handle.abort();
}

/// A Claude Code hook names the folder a `cd` took the session to
/// (<https://code.claude.com/docs/en/hooks#reference-scripts-by-path>), and can
/// come before the first read, or before the one that brings a swept desk back.
#[tokio::test]
async fn a_desk_a_hook_put_in_another_folder_goes_by_its_transcripts() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("repo").join("ses.jsonl");
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    let call = |id: &str| {
        serde_json::json!({"type": "assistant", "cwd": "/work/repo", "message": {
        "content": [{"type": "tool_use", "id": id, "name": "Bash", "input": {}}]}})
    };
    let id = AgentId::from_parts("claude-code", "ses");
    let (tx, rx) = mpsc::channel(64);
    let watcher = cc_watcher(dir.path().to_path_buf());
    let handle = tokio::spawn(async move { watcher.run(tx).await });
    let mut fold = Watched::new(rx, Reducer::new(), SystemTime::now());
    for (case, line) in [("a first sight", "one"), ("a swept desk", "two")] {
        seat_by_hook(&mut fold, id, "/work/repo/sub");
        append(&path, &format!("{}\n", call(line)));
        fold.until(case, starts_call(line)).await;
        let slot = &fold.scene.agents[&id];
        let got = (&*slot.cwd, &*slot.label);
        assert_eq!(got, (Path::new("/work/repo"), "cc·repo"), "{case}");
    }
    handle.abort();
}

/// Claude Code takes the transcript along to each new folder's project
/// (<https://code.claude.com/docs/en/sessions>), so every move is a first sight
/// that reads the session's first folder again.
#[tokio::test]
async fn a_claude_code_session_goes_by_the_last_folder_it_moved_to() {
    let work = serde_json::json!({"type": "assistant", "cwd": "/work/a", "message": {"content": [
        {"type": "tool_use", "id": "call", "name": "Bash", "input": {}}]}});
    let moved = |to: &str| serde_json::json!({"type": "relocated", "relocatedCwd": to});
    let id = AgentId::from_parts("claude-code", "ses");
    let goes_by = |fold: &Watched| {
        let slot = &fold.scene.agents[&id];
        (slot.cwd.to_path_buf(), slot.label.to_string())
    };
    let dir = TempDir::new().unwrap();
    let watch = || {
        let (tx, rx) = mpsc::channel(64);
        let watcher = cc_watcher(dir.path().to_path_buf());
        let handle = tokio::spawn(async move { watcher.run(tx).await });
        (handle, Watched::new(rx, Reducer::new(), SystemTime::now()))
    };

    let mut lines = vec![work];
    let mut path = dir.path().join("a").join("ses.jsonl");
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    write_lines(&path, &lines).await;
    let (handle, mut live) = watch();
    live.until("the first folder", a_replay_closes()).await;
    for to in ["b", "c"] {
        lines.push(moved(&format!("/work/{to}")));
        tokio::fs::remove_file(&path).await.unwrap();
        path = dir.path().join(to).join("ses.jsonl");
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        write_lines(&path, &lines).await;
        let folder = Path::new("/work").join(to);
        live.until(
            "a move",
            |e| matches!(e, AgentEvent::Cwd { cwd, .. } if *cwd == folder),
        )
        .await;
        let want = (folder, format!("cc·{to}"));
        assert_eq!(goes_by(&live), want);
    }
    handle.abort();

    let (handle, mut resumed) = watch();
    let start = AgentEvent::SessionStart {
        agent_id: id,
        source: "claude-code".into(),
        session_id: "ses".into(),
        cwd: PathBuf::from("/work/c"),
        parent_id: None,
    };
    (resumed.reducer).apply(&mut resumed.scene, start, resumed.at, Transport::Hook);
    resumed
        .until("a hook-registered desk", a_replay_closes())
        .await;
    assert_eq!(goes_by(&resumed), goes_by(&live));
    handle.abort();
}

/// The new path's first sight reads the folder left, as it can until omp has
/// rewritten the header (`SESSION_MOVE` in `source/omp.rs`).
#[tokio::test]
async fn an_omp_session_goes_by_the_folder_its_move_names() {
    let (transcript, dir) = recorded("omp", "move-hermetic");
    let line_and_before = |is: fn(&AgentEvent) -> bool| {
        let (before, mut line) = split_before_last("omp", &transcript, is);
        line.truncate(1);
        (text(&line), text(&before))
    };
    let is_call = |e: &AgentEvent| matches!(e, AgentEvent::ToolUseStart { .. });
    let (moves, head) = line_and_before(|e| matches!(e, AgentEvent::Cwd { .. }));
    let (call, _) = line_and_before(is_call);
    let (root, path) = stage(&transcript, &dir, &head.replace("/moved\"", "\""));
    let (tx, rx) = mpsc::channel(64);
    let handle = spawn_source("omp", root.path().to_path_buf(), tx);
    let mut fold = Watched::new(rx, Reducer::new(), SystemTime::now());
    let folders = |fold: &Watched| -> Vec<PathBuf> {
        (fold
            .scene
            .agents
            .values()
            .map(|slot| slot.cwd.to_path_buf()))
        .collect()
    };
    fold.until("the folder left", a_replay_closes()).await;
    let left = folders(&fold);
    append(&path, &format!("{moves}{call}"));
    fold.until("its next call", is_call).await;
    assert_eq!(folders(&fold), [left[0].join("moved")]);
    handle.abort();
}
