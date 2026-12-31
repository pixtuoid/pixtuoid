mod attach;
mod first_sight;
mod liveness;
mod native;
mod reregister;
#[cfg(unix)]
mod sealed;
mod sources;
mod tailing;
mod today;
mod wait;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tokio::sync::mpsc;

use pixtuoid_core::harness::{Drive, WireLine, fixtures_dir, sources_root, transcript_in};
use pixtuoid_core::source::copilot::CopilotSource;
use pixtuoid_core::source::jsonl::{JsonlWatcher, ProbeSnapshot, force_polling_backend_for_tests};
use pixtuoid_core::source::{AgentEvent, Source, Transport};
use pixtuoid_core::{Reducer, SceneState};

use wait::{collect_for, collect_until, is_call};

/// Run every watcher test's root watch but [`native`]'s on a fast `PollWatcher`
/// backend instead of the native FSEvents/inotify watcher, whose stream
/// setup/teardown dominated test time.
/// Idempotent / set-once. Call at the top of any other test that drives a real
/// `JsonlWatcher`/`Source::run`.
fn fast_watch() {
    force_polling_backend_for_tests(POLL);
}

/// [`fast_watch`]'s scan period.
const POLL: Duration = Duration::from_millis(25);

/// A HEALTHY probe snapshot vouching exactly `ids`, each bound to this live
/// process's pid — a placeholder that can never spuriously instant-exit. The
/// id→pid exit-watch join belongs to `vouch_snapshot_with_pids`.
fn vouch_snapshot(ids: &[&str]) -> Option<ProbeSnapshot> {
    vouch_snapshot_with_pids(ids, &[std::process::id() as i32])
}

/// A HEALTHY snapshot vouching `ids`, each held by every one of `pids`.
fn vouch_snapshot_with_pids(ids: &[&str], pids: &[i32]) -> Option<ProbeSnapshot> {
    let mut snap = ProbeSnapshot::default();
    for id in ids {
        for &pid in pids {
            snap.bind_pid(id.to_string(), pid);
        }
    }
    Some(snap)
}

fn cc_watcher(root: std::path::PathBuf) -> JsonlWatcher {
    fast_watch();
    JsonlWatcher::new(root, "claude-code".to_string()).expect("a transcript source")
}

/// Write a complete transcript (each line + trailing newline) in one shot, so
/// the watcher's first sight always reads the full fixture content.
async fn write_lines(path: &std::path::Path, lines: &[serde_json::Value]) {
    let mut content = String::new();
    for l in lines {
        content.push_str(&l.to_string());
        content.push('\n');
    }
    tokio::fs::write(path, content).await.unwrap();
}

fn backdate(path: &std::path::Path, secs: u64) {
    let mtime = SystemTime::now() - Duration::from_secs(secs);
    std::fs::set_times(path, std::fs::FileTimes::new().set_modified(mtime)).unwrap();
}

/// The first line of the codex transcript `uuid`.
fn codex_meta_line(uuid: &str, cwd: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "session_meta",
        "payload": { "id": uuid, "cwd": cwd }
    })
}

/// Decodes to a call's `ToolUseStart`.
fn codex_work_line() -> serde_json::Value {
    serde_json::json!({
        "type": "response_item",
        "payload": { "type": "function_call", "name": "exec_command", "call_id": "c1" }
    })
}

fn cc_session_start_line(uuid: &str, cwd: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "system",
        "subtype": "session_start",
        "sessionId": uuid,
        "cwd": cwd
    })
}

fn cc_tool_use_line(
    uuid: &str,
    cwd: &str,
    tool_use_id: &str,
    name: &str,
    input: serde_json::Value,
) -> serde_json::Value {
    serde_json::json!({
        "type": "assistant",
        "sessionId": uuid,
        "cwd": cwd,
        "message": {
            "role": "assistant",
            "content": [
                { "type": "tool_use", "id": tool_use_id, "name": name, "input": input }
            ]
        }
    })
}

fn cc_subagent_line(stem: &str, cwd: &str, tool_use_id: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "assistant",
        "sessionId": stem,
        "cwd": cwd,
        "attributionAgent": "feature-dev:code-explorer",
        "message": {
            "role": "assistant",
            "content": [
                { "type": "tool_use", "id": tool_use_id, "name": "Read",
                  "input": { "file_path": "/x" } }
            ]
        }
    })
}

fn codex_watcher(root: std::path::PathBuf) -> JsonlWatcher {
    fast_watch();
    JsonlWatcher::new(root, "codex".to_string()).expect("a transcript source")
}

/// Runs the production `CopilotSource` wiring: a bare `JsonlWatcher`, no probe
/// or label seams to differ from.
fn spawn_copilot(
    sessions_root: std::path::PathBuf,
    tx: tokio::sync::mpsc::Sender<(Transport, AgentEvent)>,
) -> tokio::task::JoinHandle<anyhow::Result<()>> {
    fast_watch();
    tokio::spawn(async move { Box::new(CopilotSource { sessions_root }).run(tx).await })
}

fn copilot_start_line(sid: &str, cwd: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "session.start",
        "data": { "sessionId": sid, "context": { "cwd": cwd } }
    })
}

fn copilot_tool_line(call_id: &str, tool: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "tool.execution_start",
        "data": { "toolCallId": call_id, "toolName": tool, "arguments": { "path": "/repo" } }
    })
}

fn ag_step_line() -> serde_json::Value {
    serde_json::json!({ "step_index": 0, "type": "PLANNER_RESPONSE", "tool_calls": [] })
}

/// The watcher tests' bound on a wait, for an event or an ask: a hang guard past any
/// native watch's setup, never a verdict.
const DEADLINE: Duration = Duration::from_secs(30);

/// The first `T` `pick` finds in what the watcher sends, by [`collect_until`].
async fn first_of<T>(
    rx: &mut mpsc::Receiver<(Transport, AgentEvent)>,
    what: &str,
    mut pick: impl FnMut(&AgentEvent) -> Option<T>,
) -> T {
    let mut found = None;
    collect_until(rx, what, |event| {
        found = pick(event);
        found.is_some()
    })
    .await;
    found.expect("collect_until ends on its event")
}

/// A `SessionStart`'s id, `None` for any other event.
fn start_id(event: &AgentEvent) -> Option<pixtuoid_core::AgentId> {
    match event {
        AgentEvent::SessionStart { agent_id, .. } => Some(*agent_id),
        _ => None,
    }
}

/// `done` for the `ToolUseStart` of call `id`.
fn starts_call(id: &str) -> impl Fn(&AgentEvent) -> bool + '_ {
    move |event| {
        matches!(event, AgentEvent::ToolUseStart { tool_use_id, .. }
            if tool_use_id.as_deref() == Some(id))
    }
}

/// How long a check listens past a moment it names (a positive event, the
/// watcher's spawn) for what must not follow: the same read's events are
/// queued behind it, a scan's within a few polls.
const TRAIL: Duration = POLL.saturating_mul(20);

#[tokio::test]
#[should_panic(expected = "the stream closed")]
async fn a_dead_watcher_proves_no_quiet() {
    let (tx, mut rx) = mpsc::channel(1);
    drop(tx);
    collect_for(&mut rx, TRAIL, "quiet").await;
}

#[tokio::test]
#[should_panic(expected = "the stream closed")]
async fn a_dead_watcher_fails_a_wait_at_once() {
    let (tx, mut rx) = mpsc::channel(1);
    drop(tx);
    collect_until(&mut rx, "a start", |_| false).await;
}

/// `done` for a replaying read: its closing bracket, which `walk_jsonl` sends
/// after every event the read decoded, one per agent it opened.
fn a_replay_closes() -> impl FnMut(&AgentEvent) -> bool {
    let (mut opened, mut closed) = (0, 0);
    move |event| {
        match event {
            AgentEvent::Backlog {
                replaying: true, ..
            } => opened += 1,
            AgentEvent::Backlog {
                replaying: false, ..
            } if opened > 0 => closed += 1,
            _ => {}
        }
        opened > 0 && closed == opened
    }
}

/// `done` for `transcript`'s first sight at boot when it holds `lines`: the
/// replay's closing bracket, or, when the lines decode to no event and the
/// watcher brackets nothing, its folder, its start where that names none.
fn a_first_sight_ends(
    source: &str,
    transcript: &Path,
    lines: &[WireLine],
) -> impl FnMut(&AgentEvent) -> bool {
    let drive = Drive::transcript_at(source, transcript).expect("a transcript source");
    let brackets = !drive.lines(lines).events.is_empty();
    let mut closes = a_replay_closes();
    move |event| match brackets {
        true => closes(event),
        false => match event {
            AgentEvent::SessionStart { cwd, .. } => cwd.as_os_str().is_empty(),
            _ => matches!(event, AgentEvent::Cwd { .. }),
        },
    }
}

/// A reducer folding a watched source's stream, every event at `at`.
struct Watched {
    rx: mpsc::Receiver<(Transport, AgentEvent)>,
    reducer: Reducer,
    scene: SceneState,
    at: SystemTime,
}

impl Watched {
    fn new(rx: mpsc::Receiver<(Transport, AgentEvent)>, reducer: Reducer, at: SystemTime) -> Self {
        Self {
            rx,
            reducer,
            scene: SceneState::uniform(8),
            at,
        }
    }

    /// Folds what [`collect_until`] gathers, and returns it.
    async fn until(
        &mut self,
        what: &str,
        done: impl FnMut(&AgentEvent) -> bool,
    ) -> Vec<AgentEvent> {
        let mut folded = Vec::new();
        for (transport, event) in collect_until(&mut self.rx, what, done).await {
            folded.push(event.clone());
            self.reducer
                .apply(&mut self.scene, event, self.at, transport);
        }
        folded
    }
}

/// `source`'s one transcript in its recorded `scenario`, and that scenario's dir.
fn recorded(source: &str, scenario: &str) -> (PathBuf, PathBuf) {
    let dir = fixtures_dir(&sources_root(), source).join(scenario);
    let transcript = transcript_in(source, &dir)
        .unwrap_or_else(|found| panic!("{source}: one recorded transcript, found {found:?}"));
    (transcript, dir)
}

/// `transcript`'s lines before the last one `source` decodes to an event `cut`
/// accepts, and the rest.
fn split_before_last(
    source: &str,
    transcript: &Path,
    cut: impl Fn(&AgentEvent) -> bool,
) -> (Vec<WireLine>, Vec<WireLine>) {
    let mut lines = WireLine::read_recorded(transcript).expect("a committed transcript");
    let drive = Drive::transcript_at(source, transcript).expect("a transcript source");
    let last = lines
        .iter()
        .rposition(|line| drive.lines([line]).events.iter().any(&cut))
        .unwrap_or_else(|| panic!("{source}: no line decodes to it"));
    assert!(last > 0, "{source}: nothing before it");
    let tail = lines.split_off(last);
    (lines, tail)
}

/// `lines` as a file holds them.
fn text(lines: &[WireLine]) -> String {
    lines.iter().map(|l| format!("{}\n", l.as_str())).collect()
}

/// `head` written where `transcript` sits under `dir`, in a fresh root.
fn stage(transcript: &Path, dir: &Path, head: &str) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::TempDir::new().unwrap();
    let path = root
        .path()
        .join(transcript.strip_prefix(dir).expect("under it"));
    std::fs::create_dir_all(path.parent().expect("a parent")).unwrap();
    std::fs::write(&path, head).unwrap();
    (root, path)
}

fn append(path: &Path, text: &str) {
    let mut file = (std::fs::OpenOptions::new().create(true).append(true))
        .open(path)
        .unwrap();
    std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
}
