use std::io::Write;
use std::time::Instant;

use super::health::FailureLatch;
use super::liveness::{ProbeLadder, ProbeSnapshot, emit_session_exit, revouch_gated_files};
use super::walk::{LOOK_BACK_BYTES, park_if_truncated_below_cursor, scan_root, walk_jsonl};
use super::*;
use crate::AgentId;
use crate::source::claude_code::{cc_activity_recency, decode_cc_line};
use crate::source::decoder::{
    HEAD_BYTES, HeadVerdict, PathKind, default_id_from_path, every_path_a_session,
};
use crate::source::first_sight::{Registration, first_sight_start};
use crate::source::{AgentEvent, Resolution, Transport};
use crate::state::TurnKey;

fn snap(pairs: &[(&str, i32)]) -> ProbeSnapshot {
    let mut s = ProbeSnapshot::default();
    for (id, pid) in pairs {
        s.bind_pid(id.to_string(), *pid);
    }
    s
}

#[test]
fn bind_pid_keeps_every_holder_in_both_orders() {
    for pids in [[100, 200], [200, 100]] {
        let mut s = ProbeSnapshot::default();
        for pid in pids {
            s.bind_pid("sess".to_string(), pid);
        }
        assert_eq!(s.pids("sess"), [100, 200], "{pids:?}");
        assert_eq!(s.focus_pid("sess"), Some(200), "the larger pid is focused");
    }
}

#[test]
fn from_open_fd_pairs_filters_under_root_then_recognizes_and_derives() {
    let root = std::path::Path::new("/root");
    let recognize = |p: &std::path::Path| p.extension().and_then(|e| e.to_str()) == Some("jsonl");
    let pairs = [
        (7, std::path::PathBuf::from("/root/a/keep.jsonl")),
        (9, std::path::PathBuf::from("/elsewhere/keep.jsonl")),
        (11, std::path::PathBuf::from("/root/a/skip.txt")),
    ];
    let got = ProbeSnapshot::from_open_fd_pairs(root, pairs.into_iter(), recognize, stem_id);
    assert_eq!(
        got.ids().cloned().collect::<Vec<_>>(),
        vec!["keep".to_string()]
    );
    assert_eq!(
        got.pids("keep"),
        [7],
        "only the under-root .jsonl vouches, bound to its pid"
    );
}

fn stem_id(p: &std::path::Path) -> String {
    p.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

#[test]
fn from_open_fds_with_reports_an_enumeration_failure_as_none() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let got = ProbeSnapshot::from_open_fds_with(
        tmp.path(),
        &["codex"],
        |_| true,
        default_id_from_path,
        |_| None,
        |_| Vec::new(),
    );
    assert!(
        got.is_none(),
        "an enumeration failure must be None, never a healthy empty"
    );
}

#[test]
fn from_open_fds_with_reports_an_absent_root_as_a_healthy_empty() {
    let got = ProbeSnapshot::from_open_fds_with(
        std::path::Path::new("/definitely/not/here"),
        &["codex"],
        |_| true,
        default_id_from_path,
        |_| panic!("an absent root must short-circuit before enumerating"),
        |_| Vec::new(),
    )
    .expect("an absent root is a healthy observation, not a probe failure");
    assert!(
        got.is_empty(),
        "nothing is alive under a root that does not exist"
    );
}

#[test]
fn from_open_fds_with_joins_each_pid_to_the_transcripts_it_holds_open() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical root");
    let held = [(7, root.join("a.jsonl")), (9, root.join("b.jsonl"))];
    let got = ProbeSnapshot::from_open_fds_with(
        tmp.path(),
        &["codex"],
        |p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"),
        stem_id,
        |_| Some(vec![7, 9]),
        move |pid| {
            held.iter()
                .filter(|(held_pid, _)| *held_pid == pid)
                .map(|(_, path)| path.clone())
                .collect()
        },
    )
    .expect("a healthy enumeration");
    assert!(
        !got.is_empty(),
        "a probe that found live sessions is not empty"
    );
    assert_eq!(got.pids("a"), [7]);
    assert_eq!(got.pids("b"), [9], "each pid keeps its own rollout");
}

/// Safe to call from a unit test: only `RootWatch::new` reads this process-wide
/// `OnceLock`, and no lib unit test builds one.
#[test]
fn force_polling_backend_for_tests_actually_sets_the_override() {
    force_polling_backend_for_tests(Duration::from_millis(25));
    assert!(
        TEST_POLL_OVERRIDE.get().is_some(),
        "the seam must actually install the polling override"
    );
}

#[test]
fn fold_confirms_an_exit_only_after_a_sustained_miss() {
    let span = Duration::from_secs(60);
    let mut ladder = ProbeLadder::new(span);
    let t0 = Instant::now();
    assert!(ladder.fold(&snap(&[("sess", 1)]), t0).exits.is_empty());
    assert!(ladder.fold(&snap(&[]), t0).exits.is_empty());
    assert!(ladder.fold(&snap(&[]), t0 + span / 2).exits.is_empty());
    assert_eq!(
        ladder.fold(&snap(&[]), t0 + span).exits,
        vec!["sess".to_string()],
        "a miss sustained past min_span confirms the exit"
    );
    assert!(ladder.fold(&snap(&[]), t0 + span * 2).exits.is_empty());
}

#[test]
fn fold_reappearance_cancels_a_pending_miss_window() {
    let span = Duration::from_secs(60);
    let mut ladder = ProbeLadder::new(span);
    let t0 = Instant::now();
    ladder.fold(&snap(&[("sess", 1)]), t0);
    ladder.fold(&snap(&[]), t0);
    ladder.fold(&snap(&[("sess", 1)]), t0 + span / 2);
    assert!(
        ladder.fold(&snap(&[]), t0 + span).exits.is_empty(),
        "a re-appearing id resets its miss window"
    );
}

#[test]
fn fold_returns_each_new_pid_once_for_the_exit_watch() {
    let mut ladder = ProbeLadder::new(Duration::from_secs(60));
    let t = Instant::now();
    let mut watched = ladder
        .fold(&snap(&[("a", 1), ("b", 1), ("c", 2)]), t)
        .newly_watched;
    watched.sort_unstable();
    assert_eq!(watched, vec![1, 2]);
    assert!(
        ladder
            .fold(&snap(&[("a", 1), ("c", 2)]), t)
            .newly_watched
            .is_empty()
    );
}

#[test]
fn fold_migrates_a_rebound_id_and_keeps_the_old_pids_sibling() {
    let mut ladder = ProbeLadder::new(Duration::from_secs(60));
    let t = Instant::now();
    ladder.fold(&snap(&[("a", 1), ("b", 1)]), t);
    let out = ladder.fold(&snap(&[("a", 2), ("b", 1)]), t);
    assert_eq!(out.newly_watched, vec![2], "only the new pid 2 registers");
    assert_eq!(
        ladder.pid_died(2),
        vec!["a".to_string()],
        "pid 1, still alive, no longer holds the migrated id"
    );
    assert_eq!(ladder.pid_died(1), vec!["b".to_string()]);
}

/// A CC session resumed in a second terminal, both writing to one transcript
/// (<https://code.claude.com/docs/en/sessions#branch-a-session>): two live processes
/// each register it under their own pid, so either one's death alone leaves it running.
#[cfg(unix)]
#[test]
fn a_session_two_live_registry_entries_hold_outlives_either_exit() {
    let mut children = [crate::test_child::sleeper(), crate::test_child::sleeper()];
    let pids = children.each_ref().map(|c| c.id() as i32);
    let dir = tempfile::tempdir().unwrap();
    for pid in pids {
        let started = crate::source::proc_start::pid_start(pid).map_or(0, |s| s.secs) * 1000;
        let entry = serde_json::json!({ "pid": pid, "sessionId": "s", "startedAt": started });
        std::fs::write(dir.path().join(format!("{pid}.json")), entry.to_string()).unwrap();
    }
    let snapshot = crate::source::claude_code::live_cc_session_ids(dir.path());
    for child in &mut children {
        let _ = child.kill();
        let _ = child.wait();
    }
    let snapshot = snapshot.expect("a readable registry is a healthy probe");
    for [first, last] in [pids, [pids[1], pids[0]]] {
        let mut ladder = ProbeLadder::new(Duration::from_secs(60));
        ladder.fold(&snapshot, Instant::now());
        assert!(ladder.pid_died(first).is_empty(), "pid {first} died first");
        assert_eq!(ladder.pid_died(last), vec!["s".to_string()]);
    }
}

#[test]
fn pid_died_returns_its_ids_and_disarms_the_negative_vouch() {
    let span = Duration::from_secs(60);
    let mut ladder = ProbeLadder::new(span);
    let t0 = Instant::now();
    ladder.fold(&snap(&[("sess", 2)]), t0);
    assert_eq!(ladder.pid_died(2), vec!["sess".to_string()]);
    assert!(ladder.pid_died(2).is_empty());
    assert!(ladder.fold(&snap(&[]), t0).exits.is_empty());
    assert!(ladder.fold(&snap(&[]), t0 + span * 2).exits.is_empty());
}

#[test]
fn fold_drops_a_pid_emptied_by_a_confirmed_exit_so_a_reused_pid_re_registers() {
    let span = Duration::from_secs(60);
    let mut ladder = ProbeLadder::new(span);
    let t0 = Instant::now();
    assert_eq!(
        ladder.fold(&snap(&[("sess", 5)]), t0).newly_watched,
        vec![5]
    );
    ladder.fold(&snap(&[]), t0);
    assert_eq!(
        ladder.fold(&snap(&[]), t0 + span).exits,
        vec!["sess".to_string()]
    );
    assert_eq!(
        ladder.fold(&snap(&[("other", 5)]), t0 + span).newly_watched,
        vec![5]
    );
}

#[test]
fn default_id_from_path_returns_normalized_path_key() {
    let p = Path::new("/users/me/.claude/projects/x/abc.jsonl");
    assert_eq!(
        default_id_from_path(p),
        "/users/me/.claude/projects/x/abc.jsonl"
    );
}

/// The test source's decoder: its structural end, and nothing else.
fn t_decode(t: &str, s: &str, v: serde_json::Value) -> Vec<AgentEvent> {
    if v.get("subtype").and_then(|x| x.as_str()) == Some("session_end") {
        return vec![AgentEvent::SessionEnd {
            agent_id: AgentId::from_parts(s, t),
            as_child: false,
        }];
    }
    vec![]
}
/// [`t_decode`] keyed by the file stem, as `cc_id_from_path` keys the probe
/// tests' transcripts: a decoder keyed differently from its row's deriver ends nothing.
fn t_decode_stem_keyed(t: &str, s: &str, v: serde_json::Value) -> Vec<AgentEvent> {
    t_decode(
        &crate::source::claude_code::cc_id_from_path(Path::new(t)),
        s,
        v,
    )
}
fn t_decode_lifecycle(t: &str, s: &str, v: serde_json::Value) -> Vec<AgentEvent> {
    let ended = t_decode(t, s, v.clone());
    if !ended.is_empty() {
        return ended;
    }
    let agent_id = AgentId::from_parts(s, t);
    match v.get("type").and_then(|x| x.as_str()) {
        Some("tool_use") => vec![AgentEvent::ToolUseStart {
            agent_id,
            tool_use_id: None,
            detail: None,
            copy_id: None,
        }],
        Some("usage") => vec![AgentEvent::Usage {
            agent_id,
            fresh_tokens: 1,
            reading_id: None,
            copy_id: None,
        }],
        _ => vec![],
    }
}
fn t_label(_p: &Path) -> Option<String> {
    Some("t".to_string())
}

async fn walk_once_with(
    path: &Path,
    window: Duration,
    decode_line: LineDecoder,
    cursors: &Arc<Mutex<HashMap<PathBuf, u64>>>,
    seen: &Arc<Mutex<HashMap<PathBuf, Sight>>>,
) -> Vec<(Transport, AgentEvent)> {
    walk_once_with_recency(
        path,
        window,
        decode_line,
        super::no_activity_recency,
        cursors,
        seen,
    )
    .await
}

async fn walk_once_with_recency(
    path: &Path,
    window: Duration,
    decode_line: LineDecoder,
    activity_recency: super::ActivityRecency,
    cursors: &Arc<Mutex<HashMap<PathBuf, u64>>>,
    seen: &Arc<Mutex<HashMap<PathBuf, Sight>>>,
) -> Vec<(Transport, AgentEvent)> {
    let decoders = SourceDecoders {
        decode_line,
        activity_recency,
        ..t_decoders()
    };
    walk_decoded(path, window, decoders, cursors, seen).await
}

/// What `pass` sends, collected while it runs: a bounded channel drained only
/// once it returned would block a pass that sends more than it holds.
async fn collected<F: AsyncFnOnce(&TaggedSender)>(pass: F) -> Vec<(Transport, AgentEvent)> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let run = async move { pass(&tx).await };
    let collect = async {
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            events.push(event);
        }
        events
    };
    tokio::join!(run, collect).1
}

async fn walk_decoded(
    path: &Path,
    window: Duration,
    decoders: SourceDecoders,
    cursors: &Arc<Mutex<HashMap<PathBuf, u64>>>,
    seen: &Arc<Mutex<HashMap<PathBuf, Sight>>>,
) -> Vec<(Transport, AgentEvent)> {
    walk_vouched(path, window, decoders, &[], cursors, seen).await
}

async fn walk_vouched(
    path: &Path,
    window: Duration,
    decoders: SourceDecoders,
    live_ids: &[&str],
    cursors: &Arc<Mutex<HashMap<PathBuf, u64>>>,
    seen: &Arc<Mutex<HashMap<PathBuf, Sight>>>,
) -> Vec<(Transport, AgentEvent)> {
    collected(async |tx: &TaggedSender| {
        let source: Arc<str> = Arc::from("test");
        let live = Arc::new(Mutex::new(live_ids.iter().map(|s| s.to_string()).collect()));
        let ctx = WatchCtx {
            source: &source,
            cursors,
            seen,
            tx,
            window,
            live: &live,
            follower: None,
        };
        walk_jsonl(path, decoders, &ctx, false).await;
    })
    .await
}

/// A walk that sends more than the test channel holds still returns, with
/// every event.
#[tokio::test]
async fn a_walk_sending_past_the_channels_capacity_returns_every_event() {
    const CALLS: usize = 40;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("busy.jsonl");
    std::fs::write(&path, "{\"type\":\"tool_use\"}\n".repeat(CALLS)).unwrap();
    let decoders = SourceDecoders {
        decode_line: t_decode_lifecycle,
        ..t_decoders()
    };
    let (cursors, seen) = (Arc::default(), Arc::default());
    let walk = walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen);
    let events = tokio::time::timeout(Duration::from_secs(5), walk)
        .await
        .expect("the walk returned");
    let calls = (events.iter())
        .filter(|(_, e)| matches!(e, AgentEvent::ToolUseStart { .. }))
        .count();
    assert_eq!(calls, CALLS);
}

#[tokio::test]
async fn first_sight_cwd_falls_back_to_the_path_deriver_when_content_has_none() {
    fn derived_cwd(_p: &Path) -> Option<PathBuf> {
        Some(PathBuf::from("/derived/proj"))
    }
    async fn first_sight_cwd(line: &str) -> PathBuf {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("updates.jsonl");
        std::fs::write(&path, format!("{line}\n")).unwrap();
        let decoders = SourceDecoders {
            cwd_derive: derived_cwd,
            ..t_decoders()
        };
        let window = Duration::from_secs(3600);
        for (_, ev) in walk_decoded(&path, window, decoders, &Arc::default(), &Arc::default()).await
        {
            if let AgentEvent::SessionStart { cwd, .. } = ev {
                return cwd;
            }
        }
        panic!("no SessionStart emitted for {line:?}");
    }

    assert_eq!(
        first_sight_cwd(r#"{"x":1}"#).await,
        PathBuf::from("/derived/proj")
    );
    assert_eq!(
        first_sight_cwd(r#"{"cwd":"/content/proj"}"#).await,
        PathBuf::from("/content/proj")
    );
}

async fn walk_once_live(
    path: &Path,
    window: Duration,
    live_ids: &[&str],
    cursors: &Arc<Mutex<HashMap<PathBuf, u64>>>,
    seen: &Arc<Mutex<HashMap<PathBuf, Sight>>>,
) -> Vec<(Transport, AgentEvent)> {
    let decoders = SourceDecoders {
        decode_line: t_decode_stem_keyed,
        id_derive: super::folded::FoldedDeriver::new(crate::source::claude_code::cc_id_from_path),
        ..t_decoders()
    };
    walk_vouched(path, window, decoders, live_ids, cursors, seen).await
}

fn backdate_one_hour(path: &Path) {
    let mtime = std::time::SystemTime::now() - Duration::from_secs(3600);
    std::fs::set_times(path, std::fs::FileTimes::new().set_modified(mtime)).unwrap();
}

async fn walk_once(
    path: &Path,
    window: Duration,
    cursors: &Arc<Mutex<HashMap<PathBuf, u64>>>,
    seen: &Arc<Mutex<HashMap<PathBuf, Sight>>>,
) -> Vec<(Transport, AgentEvent)> {
    walk_once_with(path, window, t_decode, cursors, seen).await
}

/// A CC transcript whose only TURN line is old and whose tail is the metadata
/// run a DIFFERENT live session appends — so its mtime reads as live.
fn cc_metadata_touched_transcript() -> String {
    [
        r#"{"type":"assistant","cwd":"/repo/dead","timestamp":"2026-07-29T05:46:24.525Z"}"#,
        r#"{"type":"bridge-session","sessionId":"dead"}"#,
        r#"{"type":"last-prompt","sessionId":"dead"}"#,
        r#"{"type":"file-history-snapshot"}"#,
        r#"{"type":"pr-link","timestamp":"2026-08-02T05:56:43.894Z"}"#,
    ]
    .join("\n")
        + "\n"
}

#[tokio::test]
async fn a_metadata_touched_dead_cc_transcript_is_gated_though_its_mtime_is_fresh() {
    // Wide enough to hold the fixture's 2026 stamps for this suite's lifetime.
    const TEN_YEARS: Duration = Duration::from_secs(10 * 365 * 24 * 3600);
    const ONE_HOUR: Duration = Duration::from_secs(3600);

    async fn walk(window: Duration, recency: super::ActivityRecency) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dead-session.jsonl");
        tokio::fs::write(&path, cc_metadata_touched_transcript())
            .await
            .unwrap();
        let cursors = Arc::new(Mutex::new(HashMap::new()));
        let seen = Arc::new(Mutex::new(HashMap::new()));
        let events =
            walk_once_with_recency(&path, window, decode_cc_line, recency, &cursors, &seen).await;
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. }))
    }

    assert!(
        !walk(ONE_HOUR, cc_activity_recency).await,
        "a transcript whose newest TURN is outside the window must gate, \
         however recently something else wrote to it"
    );
    assert!(
        walk(TEN_YEARS, cc_activity_recency).await,
        "the same transcript registers once its newest turn is inside the \
         window — the gate reads the turn, not a blanket refusal"
    );
    assert!(
        walk(ONE_HOUR, super::no_activity_recency).await,
        "negative control: with no activity probe the mtime proxy admits it \
         (the pre-fix behaviour), so the first case is the new arm's doing"
    );
}

#[tokio::test]
async fn a_turnless_tail_gates_even_though_the_newest_turn_is_off_window() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("buried-turn.jsonl");
    let mut body = String::new();
    body.push_str(
        r#"{"type":"assistant","cwd":"/repo/dead","timestamp":"2026-07-29T05:46:24.525Z"}"#,
    );
    body.push('\n');
    // An oversized sidecar line pushes the turn above out of any tail window.
    body.push_str(&format!(
        r#"{{"type":"file-history-snapshot","blob":"{}"}}"#,
        "x".repeat(super::walk::TAIL_BYTES as usize)
    ));
    body.push('\n');
    for line in [
        r#"{"type":"custom-title","sessionId":"dead"}"#,
        r#"{"type":"mode","sessionId":"dead"}"#,
        r#"{"type":"pr-link","timestamp":"2026-08-02T05:56:43.894Z"}"#,
    ] {
        body.push_str(line);
        body.push('\n');
    }
    tokio::fs::write(&path, &body).await.unwrap();

    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let events = walk_once_with_recency(
        &path,
        Duration::from_secs(3600),
        decode_cc_line,
        cc_activity_recency,
        &cursors,
        &seen,
    )
    .await;
    assert!(
        !events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "a tail of nothing but sidecar lines is EVIDENCE the recent write was \
         metadata, not an absence of evidence"
    );
}

/// Its writer's process vouches for it, so no metadata before a half-written line
/// has the walk park past that line.
#[tokio::test]
async fn a_live_sessions_half_written_line_behind_metadata_is_read_once_whole() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{LIVE_UUID}.jsonl"));
    let line = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"Bash","input":{}}]}}"#;
    let (half, rest) = line.split_at(line.len() / 2);
    let decoders = SourceDecoders {
        decode_line: decode_cc_line,
        activity_recency: cc_activity_recency,
        id_derive: super::folded::FoldedDeriver::new(crate::source::claude_code::cc_id_from_path),
        ..t_decoders()
    };
    let (cursors, seen) = (Arc::default(), Arc::default());
    let walk = async |body: String| {
        tokio::fs::write(&path, body).await.unwrap();
        let window = Duration::from_secs(3600);
        walk_vouched(&path, window, decoders, &[LIVE_UUID], &cursors, &seen).await
    };
    let before = cc_metadata_touched_transcript();
    walk(format!("{before}{half}")).await;
    let events = walk(format!("{before}{half}{rest}\n")).await;
    assert!(
        (events.iter()).any(|(_, e)| matches!(e, AgentEvent::ToolUseStart { .. })),
        "{events:?}"
    );
}

#[tokio::test]
async fn a_metadata_append_does_not_revive_a_gated_transcript_but_a_turn_does() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dead-then-touched.jsonl");
    let walk = revive_walker(path.clone());
    tokio::fs::write(&path, cc_metadata_touched_transcript())
        .await
        .unwrap();

    assert!(!walk(None).await, "first sight of the dead file must gate");
    assert!(
        !walk(Some(
            "{\"type\":\"pr-link\",\"timestamp\":\"2026-08-02T05:56:43.894Z\"}\n"
        ))
        .await,
        "a metadata-only append must not revive the corpse — this is the ordering \
         a running pixtuoid meets, and the first-sight gate never sees it"
    );
    assert!(
        !walk(Some(
            "{\"type\":\"system-v2\",\"timestamp\":\"2026-08-02T06:01:11.000Z\"}\n"
        ))
        .await,
        "an UNNAMED payload-less type reads as sidecar on the revive path too, so a \
         rename of `system`/`attachment`/`file-history-delta`/`queue-operation` \
         delays the return until the next payload-carrying line — the accepted \
         residual documented on `cc_activity_recency`"
    );
    assert!(
        walk(Some(
            "{\"type\":\"assistant\",\"timestamp\":\"2026-08-02T06:05:26.613Z\"}\n"
        ))
        .await,
        "a real turn still revives it — the documented revive-on-append must survive"
    );
}

/// The other half of the residual: an unnamed type that DOES carry the turn
/// payload revives immediately, which is what stops a renamed turn type gating
/// every live session at once. Its own file — a revival is once-per-transcript.
#[tokio::test]
async fn an_unnamed_type_carrying_the_turn_payload_revives_a_gated_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dead-then-renamed-turn.jsonl");
    let walk = revive_walker(path.clone());
    tokio::fs::write(&path, cc_metadata_touched_transcript())
        .await
        .unwrap();

    assert!(!walk(None).await, "first sight of the dead file must gate");
    assert!(
        walk(Some(
            "{\"type\":\"turn-v2\",\"timestamp\":\"2026-08-02T06:03:00.000Z\",\
             \"message\":{\"role\":\"assistant\",\"content\":[]}}\n"
        ))
        .await,
        "a renamed TURN type carries `message.role`+`content`, so it must revive"
    );
}

/// The gated-transcript revive harness both revive tests need: append one line,
/// walk, and report whether the walk re-emitted `SessionStart`. Separate files
/// because a revival is once-per-transcript; the closure has no such constraint.
fn revive_walker(
    path: std::path::PathBuf,
) -> impl Fn(Option<&'static str>) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool>>> {
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    move |body: Option<&'static str>| {
        let (path, cursors, seen) = (path.clone(), cursors.clone(), seen.clone());
        Box::pin(async move {
            if let Some(line) = body {
                // SYNC append: a tokio File buffers, so an un-flushed write
                // loses the race with the walk's own stat and tests nothing.
                use std::io::Write;
                let mut f = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap();
                f.write_all(line.as_bytes()).unwrap();
                f.sync_all().unwrap();
            }
            walk_once_with_recency(
                &path,
                Duration::from_secs(3600),
                decode_cc_line,
                cc_activity_recency,
                &cursors,
                &seen,
            )
            .await
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. }))
        })
    }
}

async fn first_sight_walk(
    path: &Path,
    window: Duration,
) -> (Vec<(Transport, AgentEvent)>, Option<u64>) {
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let events = walk_once(path, window, &cursors, &seen).await;
    let cursor = cursors.lock().await.get(path).copied();
    (events, cursor)
}

async fn gated_fixture(
    path: &Path,
    initial: &str,
) -> (
    Arc<Mutex<HashMap<PathBuf, u64>>>,
    Arc<Mutex<HashMap<PathBuf, Sight>>>,
) {
    tokio::fs::write(path, initial).await.unwrap();
    backdate_one_hour(path);
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let gated = walk_once(path, Duration::from_secs(60), &cursors, &seen).await;
    assert!(
        gated.is_empty(),
        "stale first sight must gate silently, got {gated:?}"
    );
    assert!(
        !seen.lock().await.contains_key(path),
        "a gated file must not claim `seen`"
    );
    (cursors, seen)
}

#[tokio::test]
async fn walk_jsonl_honors_the_classifier() {
    fn skip_full(p: &Path) -> PathKind {
        if p.file_name().and_then(|s| s.to_str()) == Some("transcript_full.jsonl") {
            PathKind::Ignored
        } else {
            PathKind::Session
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("transcript.jsonl");
    let dropped = dir.path().join("transcript_full.jsonl");
    tokio::fs::write(&kept, "{\"type\":\"x\"}\n").await.unwrap();
    tokio::fs::write(&dropped, "{\"type\":\"x\"}\n")
        .await
        .unwrap();

    let (tx, _rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
    let source: Arc<str> = Arc::from("test");
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let live = Arc::new(Mutex::new(HashSet::new()));
    let decoders = SourceDecoders {
        classifier: skip_full,
        ..t_decoders()
    };
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(60),
        live: &live,
        follower: None,
    };
    walk_jsonl(dir.path(), decoders, &ctx, false).await;

    let cursors = cursors.lock().await;
    assert!(
        cursors.contains_key(&kept),
        "the admitted transcript.jsonl must be processed"
    );
    assert!(
        !cursors.contains_key(&dropped),
        "transcript_full.jsonl must be filtered before any cursor work"
    );
}

#[tokio::test]
async fn a_refused_head_never_registers_and_an_undecided_one_waits_for_its_record() {
    // A title line decides nothing, as omp's title slot doesn't.
    fn head(bytes: &[u8]) -> HeadVerdict {
        let mut lines = crate::source::admit::lines(crate::source::admit::whole(bytes))
            .filter(|line| !line.as_ref().is_ok_and(|l| l.contains("\"title\"")));
        match lines.next() {
            None => HeadVerdict::Undecided,
            Some(Ok(line)) if line.contains("\"header\"") => HeadVerdict::Admits,
            Some(_) => HeadVerdict::Refuses,
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let sidecar = dir.path().join("journal.jsonl");
    let born = dir.path().join("born.jsonl");
    tokio::fs::write(&sidecar, "{\"type\":\"call\"}\n")
        .await
        .unwrap();
    tokio::fs::write(&born, "{\"type\":\"title\"}\n")
        .await
        .unwrap();

    let source: Arc<str> = Arc::from("test");
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let live = Arc::new(Mutex::new(HashSet::new()));
    let decoders = SourceDecoders {
        head_filter: Some(head),
        ..t_decoders()
    };
    let walk = async |tx: &TaggedSender| {
        let ctx = WatchCtx {
            source: &source,
            cursors: &cursors,
            seen: &seen,
            tx,
            window: Duration::from_secs(60),
            live: &live,
            follower: None,
        };
        walk_jsonl(dir.path(), decoders, &ctx, false).await;
    };
    let started = |events: Vec<(Transport, AgentEvent)>| -> Vec<AgentId> {
        (events.into_iter())
            .filter(|(_, ev)| matches!(ev, AgentEvent::SessionStart { .. }))
            .map(|(_, ev)| ev.agent_id())
            .collect()
    };

    assert_eq!(started(collected(walk).await), []);
    assert_eq!(seen.lock().await.get(&sidecar), Some(&Sight::Refused));
    assert!(
        !cursors.lock().await.contains_key(&born),
        "an undecided head is asked again"
    );

    let append = |path: &Path, bytes: &str| {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        file.write_all(bytes.as_bytes()).unwrap();
    };
    append(&sidecar, "{\"type\":\"call\"}\n");
    append(&born, "{\"type\":\"header\"}\n");
    let id = |path: &Path| AgentId::from_parts("test", &default_id_from_path(path));
    assert_eq!(started(collected(walk).await), [id(&born)]);
}

#[tokio::test]
async fn a_header_past_the_first_read_is_still_found() {
    let dir = tempfile::tempdir().unwrap();
    let late = dir.path().join("late.jsonl");
    let filler = "x\n".repeat(super::walk::HEAD_FIRST_READ / 2);
    tokio::fs::write(
        &late,
        format!("{filler}{{\"type\":\"session\",\"id\":\"s\"}}\n"),
    )
    .await
    .unwrap();
    let source: Arc<str> = Arc::from("test");
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let live = Arc::new(Mutex::new(HashSet::new()));
    let decoders = SourceDecoders {
        head_filter: Some(crate::source::omp::omp_head),
        ..t_decoders()
    };
    let (tx, _rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(60),
        live: &live,
        follower: None,
    };
    walk_jsonl(dir.path(), decoders, &ctx, false).await;
    assert!(cursors.lock().await.contains_key(&late));
}

/// A first line longer than the head leaves no record in it to judge. codex's is a
/// session all the same, and omp's is none.
#[tokio::test]
async fn a_first_line_longer_than_the_head_is_a_codex_session_and_no_omp_one() {
    let line = format!(
        "{{\"type\":\"session_meta\",\"payload\":{{\"dynamic_tools\":\"{}\"}}}}\n",
        "x".repeat(HEAD_BYTES)
    );
    for (source, name, shows) in [
        (
            "codex",
            format!("rollout-2026-10-18T02-22-01-{CODEX_ROOT}.jsonl"),
            true,
        ),
        (
            "omp",
            format!("2026-10-18T02-22-01-000Z_{CODEX_ROOT}.jsonl"),
            false,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(name), &line).unwrap();
        let watcher = JsonlWatcher::new(dir.path().to_owned(), source.to_owned());
        let decoders = watcher.expect("it has transcripts").decoders;
        let events = collected(async |tx: &TaggedSender| {
            let ctx = WatchCtx {
                source: &Arc::from(source),
                cursors: &Default::default(),
                seen: &Default::default(),
                tx,
                window: Duration::from_secs(60),
                live: &Default::default(),
                follower: None,
            };
            walk_jsonl(dir.path(), decoders, &ctx, false).await;
        })
        .await;
        let started = (events.iter()).any(|(_, ev)| matches!(ev, AgentEvent::SessionStart { .. }));
        assert_eq!(started, shows, "{source}");
    }
}

#[tokio::test]
async fn an_oversized_append_revives_an_ended_transcript_only_on_life() {
    // The last row's final line is longer than the activity tail's window.
    let long_tool = format!(
        "{{\"type\":\"tool_use\",\"pad\":\"{}\"}}\n",
        "x".repeat(super::walk::TAIL_BYTES as usize * 2)
    );
    for (filler, last, revives) in [
        ("{\"type\":\"usage\"}\n", "", false),
        ("{\"type\":\"tool_use\"}\n", "", true),
        ("{\"type\":\"usage\"}\n", long_tool.as_str(), true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ended-big.jsonl");
        std::fs::write(&path, "{\"type\":\"tool_use\"}\n").unwrap();
        let cursors = Arc::new(Mutex::new(HashMap::new()));
        let seen = Arc::new(Mutex::new(HashMap::new()));
        let window = Duration::from_secs(3600);
        let append = |bytes: &[u8]| {
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(bytes)
                .unwrap();
        };
        walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
        append(b"{\"type\":\"system\",\"subtype\":\"session_end\"}\n");
        walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
        assert!(
            matches!(seen.lock().await.get(&path), Some(Sight::Ended { .. })),
            "fixture: ended"
        );

        let span = filler.repeat(70_000) + last;
        assert!(
            span.len() as u64 > super::walk::MAX_PENDING_BYTES,
            "fixture: oversized"
        );
        append(span.as_bytes());
        let events = walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
        assert_eq!(
            events
                .iter()
                .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
            revives,
            "an oversized {filler:?} span ending {:?} revives only on life: {events:?}",
            last.get(..24)
        );
    }
}

#[tokio::test]
async fn gated_file_registers_on_oversized_first_append() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gated-big.jsonl");
    let initial = "{\"type\":\"assistant\",\"cwd\":\"/repo/head\"}\n";
    let (cursors, seen) = gated_fixture(&path, initial).await;

    let mut full = String::from(initial);
    full.push_str(&"{\"type\":\"assistant\"}\n".repeat(60_000));
    tokio::fs::write(&path, &full).await.unwrap();
    assert!(
        (full.len() - initial.len()) as u64 > super::walk::MAX_PENDING_BYTES,
        "the appended span must exceed MAX_PENDING_BYTES"
    );

    let events = walk_once(&path, Duration::from_secs(60), &cursors, &seen).await;
    let expected = AgentId::from_parts("test", &default_id_from_path(&path));
    assert!(
        events.iter().any(|(_, e)| matches!(
            e,
            AgentEvent::SessionStart { agent_id, .. } if *agent_id == expected
        )),
        "a gated file's oversized first append must register the agent, got {events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(full.len() as u64),
        "cursor must advance to EOF"
    );
}

/// A stand-in for omp's line-1 title slot: names the session from the head.
fn t_head_label(v: &serde_json::Value) -> Option<String> {
    let t = v.get("title")?.as_str()?;
    (!t.is_empty()).then(|| format!("t·{t}"))
}

async fn walk_once_with_head_label(
    path: &Path,
    cursors: &Arc<Mutex<HashMap<PathBuf, u64>>>,
    seen: &Arc<Mutex<HashMap<PathBuf, Sight>>>,
) -> Vec<(Transport, AgentEvent)> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(64);
    let source: Arc<str> = Arc::from("test");
    let decoders = SourceDecoders {
        head_label: Some(t_head_label),
        ..t_decoders()
    };
    let live = Arc::new(Mutex::new(HashSet::new()));
    let ctx = WatchCtx {
        source: &source,
        cursors,
        seen,
        tx: &tx,
        window: Duration::from_secs(3600),
        live: &live,
        follower: None,
    };
    walk_jsonl(path, decoders, &ctx, false).await;
    drop(tx);
    drain_events(&mut rx)
}

const CODEX_CHILD: &str = "01a14e51-6b67-7d71-bf09-674db3be3c5e";
const CODEX_ROOT: &str = "01a14e51-5f02-7a71-aed3-a441edeac91d";

/// A codex child's head: its rollout path is flat, so its parent rides this
/// `session_meta` line (the shape a recorded 0.163.0 child rollout carries).
fn codex_child_head() -> String {
    format!(
        "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{CODEX_CHILD}\",\
         \"parent_thread_id\":\"{CODEX_ROOT}\",\"cwd\":\"/repo\"}}}}\n"
    )
}

fn codex_child_path(dir: &Path) -> PathBuf {
    dir.join(format!("rollout-2026-10-18T02-22-01-{CODEX_CHILD}.jsonl"))
}

/// One codex walk of `path`: each first sight's `(agent, parent)`.
async fn codex_first_sights(
    path: &Path,
    cursors: &Arc<Mutex<HashMap<PathBuf, u64>>>,
    seen: &Arc<Mutex<HashMap<PathBuf, Sight>>>,
) -> Vec<(AgentId, Option<AgentId>)> {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(64);
    let source: Arc<str> = Arc::from(crate::source::codex::SOURCE_NAME);
    let decoders = SourceDecoders {
        decode_line: crate::source::codex::decode_codex_line,
        id_derive: super::folded::FoldedDeriver::new(crate::source::codex::codex_id_from_path),
        ..t_decoders()
    };
    let live = Arc::new(Mutex::new(HashSet::new()));
    let ctx = WatchCtx {
        source: &source,
        cursors,
        seen,
        tx: &tx,
        window: Duration::from_secs(3600),
        live: &live,
        follower: None,
    };
    walk_jsonl(path, decoders, &ctx, false).await;
    drop(tx);
    let mut starts = Vec::new();
    while let Ok((_, e)) = rx.try_recv() {
        if let AgentEvent::SessionStart {
            agent_id,
            parent_id,
            ..
        } = e
        {
            starts.push((agent_id, parent_id));
        }
    }
    starts
}

fn the_parented_child() -> Vec<(AgentId, Option<AgentId>)> {
    vec![(
        AgentId::from_parts("codex", CODEX_CHILD),
        Some(AgentId::from_parts("codex", CODEX_ROOT)),
    )]
}

#[tokio::test]
async fn a_codex_child_rollouts_first_sight_names_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    let path = codex_child_path(dir.path());
    tokio::fs::write(&path, codex_child_head()).await.unwrap();
    let (cursors, seen) = Default::default();
    assert_eq!(
        codex_first_sights(&path, &cursors, &seen).await,
        the_parented_child()
    );
}

/// The oversized path reads only the head, which must still carry the parent.
#[tokio::test]
async fn an_oversized_codex_child_rollouts_first_sight_names_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    let path = codex_child_path(dir.path());
    let mut full = codex_child_head();
    full.push_str(&"{\"type\":\"event_msg\"}\n".repeat(60_000));
    assert!(full.len() as u64 > super::walk::MAX_PENDING_BYTES);
    tokio::fs::write(&path, &full).await.unwrap();
    let (cursors, seen) = Default::default();
    assert_eq!(
        codex_first_sights(&path, &cursors, &seen).await,
        the_parented_child()
    );
}

/// A revived gated rollout reads its parent off the head too: the append
/// carries none, though its `turn_context` carries a cwd.
#[tokio::test]
async fn a_revived_codex_child_rollout_names_its_parent() {
    let dir = tempfile::tempdir().unwrap();
    let path = codex_child_path(dir.path());
    let (cursors, seen) = gated_fixture(&path, &codex_child_head()).await;
    let mut full = codex_child_head();
    full.push_str("{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n");
    full.push_str("{\"type\":\"turn_context\",\"payload\":{\"cwd\":\"/repo\"}}\n");
    tokio::fs::write(&path, &full).await.unwrap();
    assert_eq!(
        codex_first_sights(&path, &cursors, &seen).await,
        the_parented_child()
    );
}

fn first_rename(events: &[(Transport, AgentEvent)]) -> Option<&str> {
    events.iter().find_map(|(_, e)| match e {
        AgentEvent::Rename { label, .. } => Some(label.as_str()),
        _ => None,
    })
}

/// The oversized path skips the whole backlog, so the decoder never reaches a
/// head-borne title — the bounded head read is its ONLY carrier. Without it a
/// big transcript registers under the cwd basename every concurrent session in
/// one repo shares.
#[tokio::test]
async fn oversized_first_sight_names_the_slot_from_the_head_label() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.jsonl");
    let mut full = String::from("{\"type\":\"title\",\"title\":\"Ship the parser\"}\n");
    full.push_str("{\"type\":\"assistant\",\"cwd\":\"/repo/head\"}\n");
    full.push_str(&"{\"type\":\"assistant\"}\n".repeat(60_000));
    tokio::fs::write(&path, &full).await.unwrap();
    assert!(
        full.len() as u64 > super::walk::MAX_PENDING_BYTES,
        "the span must exceed MAX_PENDING_BYTES to take the oversized path"
    );

    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let events = walk_once_with_head_label(&path, &cursors, &seen).await;
    assert_eq!(
        first_rename(&events),
        Some("t·Ship the parser"),
        "the head label must win over the path's, got {events:?}"
    );
}

/// The head label is an OVERRIDE, not a requirement: a head with none leaves
/// the path's name.
#[tokio::test]
async fn oversized_first_sight_falls_back_to_the_paths_name_without_a_head_label() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big-untitled.jsonl");
    let mut full = String::from("{\"type\":\"title\",\"title\":\"\"}\n");
    full.push_str("{\"type\":\"assistant\",\"cwd\":\"/repo/head\"}\n");
    full.push_str(&"{\"type\":\"assistant\"}\n".repeat(60_000));
    tokio::fs::write(&path, &full).await.unwrap();

    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let events = walk_once_with_head_label(&path, &cursors, &seen).await;
    assert_eq!(
        first_rename(&events),
        t_label(&path).as_deref(),
        "an empty title must leave the path's name, got {events:?}"
    );
}

/// A GATED file revived by an append reads only the tail, which is likewise
/// past a head-borne title — the same head read has to carry it.
#[tokio::test]
async fn revived_gated_file_still_names_the_slot_from_the_head_label() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("revived.jsonl");
    let initial = "{\"type\":\"title\",\"title\":\"Ship the parser\"}\n";
    let (cursors, seen) = gated_fixture(&path, initial).await;

    // The append carries NO cwd, so first-sight falls back to the head read.
    let mut full = String::from(initial);
    full.push_str("{\"type\":\"assistant\"}\n");
    tokio::fs::write(&path, &full).await.unwrap();

    let events = walk_once_with_head_label(&path, &cursors, &seen).await;
    assert_eq!(
        first_rename(&events),
        Some("t·Ship the parser"),
        "a revival must recover the head title, got {events:?}"
    );
}

#[tokio::test]
async fn gated_file_oversized_ended_append_stays_unregistered() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gated-big-ended.jsonl");
    let initial = "{\"type\":\"assistant\",\"cwd\":\"/repo/head\"}\n";
    let (cursors, seen) = gated_fixture(&path, initial).await;

    let mut full = String::from(initial);
    full.push_str(&"{\"type\":\"assistant\"}\n".repeat(60_000));
    full.push_str("{\"type\":\"system\",\"subtype\":\"session_end\"}\n");
    tokio::fs::write(&path, &full).await.unwrap();

    let events = walk_once(&path, Duration::from_secs(60), &cursors, &seen).await;
    let expected = AgentId::from_parts("test", &default_id_from_path(&path));
    assert!(
        events.iter().any(
            |(_, e)| matches!(e, AgentEvent::SessionEnd { agent_id, as_child: false } if *agent_id == expected)
        ),
        "the buried terminator must still emit SessionEnd, got {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "an ended oversized span must not register a ghost, got {events:?}"
    );
}

#[tokio::test]
async fn gated_file_oversized_metadata_only_append_stays_unregistered() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gated-big-sidecar.jsonl");
    let initial = "{\"type\":\"assistant\",\"cwd\":\"/repo/head\"}\n";
    let (cursors, seen) = gated_fixture(&path, initial).await;

    let mut full = String::from(initial);
    full.push_str(&"{\"type\":\"assistant\"}\n".repeat(60_000));
    let sidecar = "{\"type\":\"custom-title\",\"sessionId\":\"s\"}\n";
    full.push_str(&sidecar.repeat((super::walk::TAIL_BYTES as usize / sidecar.len()) + 8));
    tokio::fs::write(&path, &full).await.unwrap();
    assert!(
        (full.len() - initial.len()) as u64 > super::walk::MAX_PENDING_BYTES,
        "the appended span must exceed MAX_PENDING_BYTES"
    );

    let events = walk_once_with_recency(
        &path,
        Duration::from_secs(60),
        decode_cc_line,
        cc_activity_recency,
        &cursors,
        &seen,
    )
    .await;
    assert!(
        !events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "an oversized span whose tail is pure metadata must not register, got {events:?}"
    );
    assert!(
        !seen.lock().await.contains_key(&path),
        "and it must not claim `seen` either"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(full.len() as u64),
        "the cursor must still advance to EOF"
    );
}

#[tokio::test]
async fn session_end_ends_its_claim_so_later_activity_re_registers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("resumed.jsonl");
    tokio::fs::write(&path, "{\"type\":\"assistant\",\"cwd\":\"/repo\"}\n")
        .await
        .unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let window = Duration::from_secs(3600);
    let events = walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "live first sight must register, got {events:?}"
    );

    let mut f = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(
        &mut f,
        b"{\"type\":\"system\",\"subtype\":\"session_end\"}\n",
    )
    .await
    .unwrap();
    tokio::io::AsyncWriteExt::flush(&mut f).await.unwrap();
    drop(f);
    let events = walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionEnd { .. })),
        "the structural end must decode to SessionEnd, got {events:?}"
    );
    assert!(
        matches!(seen.lock().await.get(&path), Some(Sight::Ended { .. })),
        "SessionEnd must END `seen` (not remove it) so a revival can \
         re-register while the re-vouch sweep still skips the path"
    );

    let mut f = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut f, b"{\"type\":\"tool_use\"}\n")
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::flush(&mut f).await.unwrap();
    drop(f);
    let events = walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
    assert!(
        matches!(
            events.as_slice(),
            [
                (_, AgentEvent::SessionStart { .. }),
                ..,
                (_, AgentEvent::ToolUseStart { .. })
            ]
        ),
        "a post-end append that decodes to activity must re-register the agent \
         ahead of that activity, got {events:?}"
    );
}

/// The office `events` leave, counting Today on one fixed day.
fn office_after(events: &[(Transport, AgentEvent)]) -> crate::SceneState {
    fn one_day(_: std::time::SystemTime) -> jiff::civil::Date {
        jiff::civil::Date::MIN
    }
    let mut reducer = crate::Reducer::new().counting(one_day);
    let mut office = crate::SceneState::uniform(8);
    let at = std::time::SystemTime::now();
    for (transport, event) in events {
        reducer.apply(&mut office, event.clone(), at, *transport);
    }
    office
}

/// Whether `office` holds the session as walked in and out again, and the tool
/// calls it counted toward Today.
fn walked_in_and_out(office: &crate::SceneState) -> (bool, Option<u64>) {
    let out = !office.agents.is_empty() && office.agents.values().all(|s| s.exiting_at.is_some());
    (out, office.today.as_ref().map(|today| today.tool_calls))
}

/// An ended path whose one live append both works and ends walks in and out, as
/// a short hook session does, and its call counts toward Today.
#[tokio::test]
async fn a_live_read_that_works_and_ends_walks_in_and_out() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ended.jsonl");
    tokio::fs::write(&path, "{\"type\":\"system\",\"subtype\":\"session_end\"}\n")
        .await
        .unwrap();
    let ended_at = tokio::fs::metadata(&path).await.unwrap().len();
    let cursors = Arc::new(Mutex::new(HashMap::from([(path.clone(), ended_at)])));
    let seen = Arc::new(Mutex::new(HashMap::from([(
        path.clone(),
        Sight::ended(None, None),
    )])));

    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(
        &mut f,
        b"{\"type\":\"tool_use\"}\n{\"type\":\"system\",\"subtype\":\"session_end\"}\n",
    )
    .unwrap();
    let window = Duration::from_secs(3600);
    let events = walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
    assert_eq!(
        walked_in_and_out(&office_after(&events)),
        (true, Some(1)),
        "{events:?}"
    );
    assert!(matches!(
        seen.lock().await.get(&path),
        Some(Sight::Ended { .. })
    ));
}

/// A resume a decoder bears, a child it spawns, its call and its shutdown in one
/// read: read live, the session walks in and out with its call counted; replayed,
/// the read registers nothing, the resume's own start included, and still sends
/// the child's.
#[tokio::test]
async fn a_resume_that_ends_in_one_read_walks_in_live_and_nowhere_replayed() {
    const SHUTDOWN: &str = r#"{"type":"session.shutdown","data":{"shutdownType":"routine"},"id":"s1","timestamp":"t"}"#;
    const RESUME: &str =
        r#"{"type":"session.resume","data":{"context":{"cwd":"/repo"}},"id":"r1","timestamp":"t"}"#;
    const CALL: &str = r#"{"type":"tool.execution_start","data":{"toolCallId":"c1","toolName":"view","arguments":{"path":"/repo"}}}"#;
    const SPAWN: &str = r#"{"type":"subagent.started","data":{"toolCallId":"call_c","agentName":"a","agentDisplayName":"A"},"id":"a1","timestamp":"t","parentId":"r1","agentId":"9fa86eb1-23a6-4234-b2a1-968a568d34af"}"#;
    let decoders = SourceDecoders {
        decode_line: crate::source::copilot::decode_copilot_line,
        id_derive: super::folded::FoldedDeriver::new(crate::source::copilot::copilot_id_from_path),
        ..t_decoders()
    };
    for replayed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sid").join("events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{SHUTDOWN}\n")).unwrap();
        let ended_at = std::fs::metadata(&path).unwrap().len();
        // A cursor past the end reads the file again from its top: a replay.
        let cursor = if replayed { u64::MAX } else { ended_at };
        let cursors = Arc::new(Mutex::new(HashMap::from([(path.clone(), cursor)])));
        let seen = Arc::new(Mutex::new(HashMap::from([(
            path.clone(),
            Sight::ended(None, None),
        )])));

        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        std::io::Write::write_all(
            &mut f,
            format!("{RESUME}\n{SPAWN}\n{CALL}\n{SHUTDOWN}\n").as_bytes(),
        )
        .unwrap();
        let events =
            walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen).await;
        let starts = |child: bool| {
            (events.iter())
                .filter(|(_, e)| {
                    matches!(e, AgentEvent::SessionStart { parent_id, .. } if parent_id.is_some() == child)
                })
                .count()
        };
        if replayed {
            assert_eq!((starts(false), starts(true)), (0, 1), "{events:?}");
        } else {
            assert_eq!(
                walked_in_and_out(&office_after(&events)),
                (true, Some(1)),
                "{events:?}"
            );
        }
        assert!(
            matches!(seen.lock().await.get(&path), Some(Sight::Ended { .. })),
            "replayed {replayed}"
        );
    }
}

#[tokio::test]
async fn a_post_end_trailer_that_decodes_to_nothing_never_re_registers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ended.jsonl");
    tokio::fs::write(&path, "{\"type\":\"tool_use\"}\n")
        .await
        .unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let window = Duration::from_secs(3600);
    let append = |line: &[u8]| {
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(line)
            .unwrap();
    };
    walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
    append(b"{\"type\":\"system\",\"subtype\":\"session_end\"}\n");
    walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
    assert!(
        matches!(seen.lock().await.get(&path), Some(Sight::Ended { .. })),
        "fixture: ended"
    );

    // A trailer flushed after the end line that decodes to nothing registers
    // nothing. Nor does one that decodes to usage, which proves no life either.
    append(b"{\"type\":\"system\",\"subtype\":\"hook_trailer\"}\n{\"type\":\"usage\"}\n");
    let events = walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
    assert!(
        !events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "a trailer that proves no life must not resurrect the ended session, got {events:?}"
    );
    assert!(
        matches!(seen.lock().await.get(&path), Some(Sight::Ended { .. })),
        "the claim stays ended, so a real revival still re-registers"
    );

    append(b"{\"type\":\"tool_use\"}\n");
    let events = walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "activity after the trailer is the revival, got {events:?}"
    );
}

#[tokio::test]
async fn session_exit_drains_pending_bytes_so_a_straggler_walk_cannot_resurrect() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.jsonl");
    std::fs::write(&path, "{\"type\":\"assistant\"}\n").unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let window = Duration::from_secs(3600);

    let events = walk_once(&path, window, &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. }))
    );

    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"type\":\"assistant\"}\n")
        .unwrap();
    let pre_exit_cursor = *cursors.lock().await.get(&path).unwrap();
    let file_len = std::fs::metadata(&path).unwrap().len();
    assert!(pre_exit_cursor < file_len, "fixture: bytes must be pending");

    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
    let source: Arc<str> = Arc::from("test");
    let decoders = t_decoders();
    let live = Arc::new(Mutex::new(HashSet::new()));
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window,
        live: &live,
        follower: None,
    };
    let id = default_id_from_path(&path);
    emit_session_exit(&id, decoders, &ctx).await;
    drop(tx);
    let exit_events = drain_events(&mut rx);
    assert!(
        matches!(
            exit_events.last(),
            Some((Transport::Jsonl, AgentEvent::SessionEnd { .. }))
        ),
        "the terminator must be emitted (last), got {exit_events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(file_len),
        "the exit must drain pending bytes to EOF before un-claiming"
    );
    assert!(
        !seen.lock().await.contains_key(&path),
        "seen must be un-claimed so a genuine post-death append revives"
    );

    let events = walk_once(&path, window, &cursors, &seen).await;
    assert!(
        events.is_empty(),
        "a straggler walk after the exit must not resurrect, got {events:?}"
    );

    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"type\":\"assistant\"}\n")
        .unwrap();
    let events = walk_once(&path, window, &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "a post-exit append must re-register, got {events:?}"
    );
}

#[tokio::test]
async fn session_exit_purges_live_so_a_probe_failure_pass_cannot_revouch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.jsonl");
    std::fs::write(&path, "{\"type\":\"assistant\"}\n").unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let window = Duration::from_secs(3600);

    let id = default_id_from_path(&path);
    let live: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::from([id.clone()])));
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(64);
    let source: Arc<str> = Arc::from("test");
    let decoders = t_decoders();
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window,
        live: &live,
        follower: None,
    };

    walk_jsonl(&path, decoders, &ctx, false).await;
    emit_session_exit(&id, decoders, &ctx).await;
    assert!(
        !live.lock().await.contains(&id),
        "the exit must purge the dead id from the admission set"
    );
    while rx.try_recv().is_ok() {}

    let mut read = RootRead::default();
    scan_root(dir.path(), decoders, &ctx, &mut read).await;
    drop(tx);
    let events = drain_events(&mut rx);
    assert!(
        !events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "a probe-failure pass after the instant exit must not mint a phantom SessionStart, got {events:?}"
    );
}

#[test]
fn failure_latch_fires_once_per_state_change() {
    let mut latch = FailureLatch::default();
    assert!(latch.on_failure(), "first failure after a success reports");
    assert!(!latch.on_failure(), "a persistent failure stays quiet");
    assert!(latch.on_success(), "recovery reports once");
    assert!(!latch.on_success(), "steady success stays quiet");
    assert!(
        latch.on_failure(),
        "a NEW failure after recovery reports again"
    );
}

fn t_decoders() -> SourceDecoders {
    SourceDecoders {
        decode_line: t_decode,
        path_label: Some(t_label),
        activity_recency: super::no_activity_recency,
        id_derive: super::folded::FoldedDeriver::new(default_id_from_path),
        classifier: every_path_a_session,
        head_filter: None,
        meta_file: None,
        cwd_derive: no_cwd_from_path,
        head_label: None,
    }
}

fn drain_events(
    rx: &mut tokio::sync::mpsc::Receiver<(Transport, AgentEvent)>,
) -> Vec<(Transport, AgentEvent)> {
    let mut events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        events.push(ev);
    }
    events
}

#[tokio::test]
async fn a_decoded_terminators_ended_claim_is_not_revouched_into_a_full_replay() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout.jsonl");
    std::fs::write(&path, "{\"type\":\"assistant\"}\n").unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let id = default_id_from_path(&path);
    walk_once(&path, Duration::from_secs(3600), &cursors, &seen).await;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(
        &mut f,
        b"{\"type\":\"system\",\"subtype\":\"session_end\"}\n",
    )
    .unwrap();
    let file_len = std::fs::metadata(&path).unwrap().len();

    let events = walk_once_with(
        &path,
        Duration::from_secs(3600),
        t_decode_lifecycle,
        &cursors,
        &seen,
    )
    .await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionEnd { .. })),
        "the decoded terminator must be forwarded, got {events:?}"
    );
    assert!(
        matches!(seen.lock().await.get(&path), Some(Sight::Ended { .. })),
        "the claim must be ENDED (`Sight::Ended`), not removed — removal is exactly \
         what exposes the path to the re-vouch replay below"
    );

    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(64);
    let source: Arc<str> = Arc::from("test");
    let live: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::from([id])));
    let decoders = SourceDecoders {
        decode_line: t_decode_lifecycle,
        ..t_decoders()
    };
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(3600),
        live: &live,
        follower: None,
    };
    let mut read = RootRead::default();
    scan_root(dir.path(), decoders, &ctx, &mut read).await;
    let events = drain_events(&mut rx);
    assert!(
        events.is_empty(),
        "a re-vouch sweep over an ENDED path must not replay it, got {events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(file_len),
        "the ended path's cursor must stay parked at EOF (no reset-to-0 replay)"
    );
}

#[tokio::test]
async fn oversized_ended_skip_ends_its_claim_so_later_activity_re_registers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big-resumed.jsonl");
    let initial = "{\"type\":\"assistant\",\"cwd\":\"/repo\"}\n";
    tokio::fs::write(&path, initial).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let window = Duration::from_secs(3600);
    let events = walk_once(&path, window, &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "live first sight must register, got {events:?}"
    );

    let mut full = String::from(initial);
    full.push_str(&"{\"type\":\"assistant\"}\n".repeat(60_000));
    full.push_str("{\"type\":\"system\",\"subtype\":\"session_end\"}\n");
    tokio::fs::write(&path, &full).await.unwrap();
    let events = walk_once(&path, window, &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionEnd { .. })),
        "the buried terminator must emit SessionEnd, got {events:?}"
    );
    assert!(
        matches!(seen.lock().await.get(&path), Some(Sight::Ended { .. })),
        "the oversized-ended skip must end `seen`"
    );

    let mut f = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut f, b"{\"type\":\"tool_use\"}\n")
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::flush(&mut f).await.unwrap();
    drop(f);
    let events = walk_once_with(&path, window, t_decode_lifecycle, &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "post-end activity must re-register the agent, got {events:?}"
    );
}

/// A file shorter than the tail window is read from its start, so its first
/// line is whole: a lone end line gates first sight too.
#[tokio::test]
async fn walk_jsonl_gates_a_first_sight_ended_file() {
    let end = "{\"type\":\"system\",\"subtype\":\"session_end\"}\n";
    for content in [
        format!("{{\"type\":\"system\",\"subtype\":\"session_start\"}}\n{end}"),
        end.to_string(),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ended.jsonl");
        tokio::fs::write(&path, &content).await.unwrap();
        let len = tokio::fs::metadata(&path).await.unwrap().len();

        let (events, cursor) = first_sight_walk(&path, Duration::from_secs(3600)).await;
        assert!(
            events.is_empty(),
            "a never-registered ENDED file must not emit SessionStart, got {events:?}"
        );
        assert_eq!(
            cursor,
            Some(len),
            "ended file must be seeded at EOF: {content}"
        );
    }
}

#[tokio::test]
async fn walk_jsonl_gates_a_first_sight_stale_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.jsonl");
    tokio::fs::write(&path, "{\"type\":\"assistant\",\"cwd\":\"/r\"}\n")
        .await
        .unwrap();
    backdate_one_hour(&path);
    let len = tokio::fs::metadata(&path).await.unwrap().len();

    let (events, cursor) = first_sight_walk(&path, Duration::from_secs(60)).await;
    assert!(
        events.is_empty(),
        "a never-registered STALE file must not emit SessionStart, got {events:?}"
    );
    assert_eq!(cursor, Some(len), "stale file must be seeded at EOF");
}

#[tokio::test]
async fn known_oversized_tail_emits_session_end_if_the_skipped_span_ended() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.jsonl");
    let initial = "{\"type\":\"assistant\",\"cwd\":\"/r\"}\n";
    tokio::fs::write(&path, initial).await.unwrap();
    let seeded = initial.len() as u64;

    let mut full = String::from(initial);
    full.push_str(&"{\"type\":\"assistant\"}\n".repeat(60_000));
    full.push_str("{\"type\":\"system\",\"subtype\":\"session_end\"}\n");
    tokio::fs::write(&path, &full).await.unwrap();
    let len = full.len() as u64;
    assert!(
        len - seeded > super::walk::MAX_PENDING_BYTES,
        "the appended span must exceed MAX_PENDING_BYTES"
    );

    let cursors = Arc::new(Mutex::new(HashMap::from([(path.clone(), seeded)])));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
    let source: Arc<str> = Arc::from("test");
    let decoders = t_decoders();
    let live = Arc::new(Mutex::new(HashSet::new()));
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(3600),
        live: &live,
        follower: None,
    };
    walk_jsonl(&path, decoders, &ctx, false).await;
    drop(tx);

    let events = drain_events(&mut rx);
    let expected = AgentId::from_parts("test", &default_id_from_path(&path));
    assert!(
        events.iter().any(
            |(_, e)| matches!(e, AgentEvent::SessionEnd { agent_id, as_child: false } if *agent_id == expected)
        ),
        "a buried session_end in the skipped span must still emit SessionEnd, got {events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(len),
        "cursor must advance to EOF"
    );
}

#[tokio::test]
async fn gated_revive_falls_back_to_head_cwd_when_tail_has_none() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-gated.jsonl");
    let head = "{\"type\":\"meta\",\"cwd\":\"/repo/head\",\"id\":\"u\"}\n";
    let (cursors, seen) = gated_fixture(&path, head).await;

    let mut full = String::from(head);
    full.push_str("{\"type\":\"assistant\"}\n");
    tokio::fs::write(&path, &full).await.unwrap();

    let events = walk_once(&path, Duration::from_secs(60), &cursors, &seen).await;
    let cwds: Vec<PathBuf> = events
        .iter()
        .filter_map(|(_, e)| match e {
            AgentEvent::SessionStart { cwd, .. } => Some(cwd.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        cwds,
        vec![PathBuf::from("/repo/head")],
        "the revive SessionStart must carry the head cwd, got {events:?}"
    );
}

#[tokio::test]
async fn gated_file_revives_on_small_append_with_tail_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gated-small.jsonl");
    let head = "{\"type\":\"assistant\",\"cwd\":\"/repo/head\"}\n";
    let (cursors, seen) = gated_fixture(&path, head).await;

    let mut f = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(
        &mut f,
        b"{\"type\":\"assistant\",\"cwd\":\"/repo/tail\"}\n",
    )
    .await
    .unwrap();
    tokio::io::AsyncWriteExt::flush(&mut f).await.unwrap();
    drop(f);

    let events = walk_once(&path, Duration::from_secs(60), &cursors, &seen).await;
    let expected = AgentId::from_parts("test", &default_id_from_path(&path));
    let starts: Vec<(AgentId, PathBuf)> = events
        .iter()
        .filter_map(|(_, e)| match e {
            AgentEvent::SessionStart { agent_id, cwd, .. } => Some((*agent_id, cwd.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        starts,
        vec![(expected, PathBuf::from("/repo/tail"))],
        "the small-append revive must register exactly once, carrying the APPEND's cwd, got {events:?}"
    );
    assert!(
        events.iter().any(|(_, e)| matches!(
            e,
            AgentEvent::Rename { agent_id, .. } if *agent_id == expected
        )),
        "the revive must emit the Rename half of the registration pair, got {events:?}"
    );
}

#[tokio::test]
async fn walk_jsonl_emits_for_a_first_sight_recent_live_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.jsonl");
    tokio::fs::write(&path, "{\"type\":\"assistant\",\"cwd\":\"/r\"}\n")
        .await
        .unwrap();

    let (events, _cursor) = first_sight_walk(&path, Duration::from_secs(3600)).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "a recent, not-ended file seen first must still emit SessionStart, got {events:?}"
    );
}

const LIVE_UUID: &str = "01000000-0000-7000-8000-0000000000aa";

#[tokio::test]
async fn probe_live_stale_file_registers_at_first_sight() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{LIVE_UUID}.jsonl"));
    tokio::fs::write(&path, "{\"type\":\"assistant\",\"cwd\":\"/repo\"}\n")
        .await
        .unwrap();
    backdate_one_hour(&path);
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_once_live(
        &path,
        Duration::from_secs(60),
        &[LIVE_UUID],
        &cursors,
        &seen,
    )
    .await;
    let expected = AgentId::from_parts("test", LIVE_UUID);
    assert!(
        events.iter().any(|(_, e)| matches!(
            e,
            AgentEvent::SessionStart { agent_id, .. } if *agent_id == expected
        )),
        "a probe-live stale transcript must register at first sight, got {events:?}"
    );
}

#[tokio::test]
async fn probe_miss_keeps_the_stale_gate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{LIVE_UUID}.jsonl"));
    tokio::fs::write(&path, "{\"type\":\"assistant\",\"cwd\":\"/repo\"}\n")
        .await
        .unwrap();
    backdate_one_hour(&path);
    let len = tokio::fs::metadata(&path).await.unwrap().len();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_once_live(
        &path,
        Duration::from_secs(60),
        &["99999999-9999-7999-8999-999999999999"],
        &cursors,
        &seen,
    )
    .await;
    assert!(
        events.is_empty(),
        "a stale transcript the probe does not vouch for must stay gated, got {events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(len),
        "gated file must be seeded at EOF"
    );
}

#[tokio::test]
async fn probe_never_gates_a_recent_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{LIVE_UUID}.jsonl"));
    tokio::fs::write(&path, "{\"type\":\"assistant\",\"cwd\":\"/repo\"}\n")
        .await
        .unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_once_live(
        &path,
        Duration::from_secs(3600),
        &["99999999-9999-7999-8999-999999999999"],
        &cursors,
        &seen,
    )
    .await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "a recent file must register regardless of the probe, got {events:?}"
    );
}

#[tokio::test]
async fn probe_live_oversized_stale_file_registers_via_head_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{LIVE_UUID}.jsonl"));
    let mut full = String::from("{\"type\":\"assistant\",\"cwd\":\"/repo/head\"}\n");
    full.push_str(&"{\"type\":\"assistant\"}\n".repeat(60_000));
    assert!(
        full.len() > MAX_PENDING,
        "body must exceed MAX_PENDING_BYTES"
    );
    tokio::fs::write(&path, &full).await.unwrap();
    backdate_one_hour(&path);
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_once_live(
        &path,
        Duration::from_secs(60),
        &[LIVE_UUID],
        &cursors,
        &seen,
    )
    .await;
    let cwds: Vec<PathBuf> = events
        .iter()
        .filter_map(|(_, e)| match e {
            AgentEvent::SessionStart { cwd, .. } => Some(cwd.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        cwds,
        vec![PathBuf::from("/repo/head")],
        "the oversized probe-live first sight must register with the head cwd, got {events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(full.len() as u64),
        "backlog must be skipped to EOF, not replayed"
    );
}

#[tokio::test]
async fn scan_pass_re_vouches_a_transiently_gated_live_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{LIVE_UUID}.jsonl"));
    tokio::fs::write(&path, "{\"type\":\"assistant\",\"cwd\":\"/repo\"}\n")
        .await
        .unwrap();
    backdate_one_hour(&path);
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let live: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(HashSet::new()));
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
    let source: Arc<str> = Arc::from("test");
    let decoders = SourceDecoders {
        id_derive: super::folded::FoldedDeriver::new(crate::source::claude_code::cc_id_from_path),
        ..t_decoders()
    };
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(60),
        live: &live,
        follower: None,
    };

    let mut read = RootRead::default();
    scan_root(dir.path(), decoders, &ctx, &mut read).await;
    assert!(rx.try_recv().is_err(), "pass 1 must gate silently");
    assert!(
        !seen.lock().await.contains_key(&path),
        "gated, not registered"
    );

    live.lock().await.insert(LIVE_UUID.to_string());

    scan_root(dir.path(), decoders, &ctx, &mut read).await;
    let events = drain_events(&mut rx);
    let expected = AgentId::from_parts("test", LIVE_UUID);
    assert!(
        events.iter().any(|(_, e)| matches!(
            e,
            AgentEvent::SessionStart { agent_id, .. } if *agent_id == expected
        )),
        "a re-vouched scan pass must register the gated live session, got {events:?}"
    );

    scan_root(dir.path(), decoders, &ctx, &mut read).await;
    assert!(
        rx.try_recv().is_err(),
        "a registered file must not be re-vouched/replayed again"
    );
}

/// The probe bypass exempts only the RECENCY half of the first-sight gate: a
/// liveness vouch is a PROXY for "the owning process is alive", never for "this
/// session is over" — omp's fd vouch fires for any bun tool merely READING an
/// old transcript.
#[tokio::test]
async fn probe_live_ended_first_sight_stays_unregistered() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{LIVE_UUID}.jsonl"));
    tokio::fs::write(
        &path,
        "{\"type\":\"assistant\",\"cwd\":\"/repo\"}\n\
         {\"type\":\"system\",\"subtype\":\"session_end\"}\n",
    )
    .await
    .unwrap();
    let file_len = tokio::fs::metadata(&path).await.unwrap().len();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    // Recent mtime, so ONLY the ended half of the gate can fire.
    let events = walk_once_live(
        &path,
        Duration::from_secs(3600),
        &[LIVE_UUID],
        &cursors,
        &seen,
    )
    .await;
    assert!(
        events.is_empty(),
        "an ENDED probe-admitted first sight must emit nothing, got {events:?}"
    );
    assert!(
        !seen.lock().await.contains_key(&path),
        "an ENDED probe-admitted first sight must not claim/register"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(file_len),
        "the ended transcript must be parked at EOF"
    );
}

/// [`t_decode_lifecycle`], breadcrumbing a drift for every line it decodes.
fn drifting(t: &str, s: &str, v: serde_json::Value) -> Vec<AgentEvent> {
    crate::source::drift::missing_field(s, "probe", "field");
    t_decode_lifecycle(t, s, v)
}

/// A first sight's verdict on its tail decodes silently: the read that sends
/// those lines' events breadcrumbs each line's drift once.
#[tokio::test]
async fn a_first_sights_verdict_leaves_drift_to_the_read() {
    let (logs, _guard) = crate::test_capture::capture_warns();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fresh.jsonl");
    let lines = "{\"type\":\"assistant\",\"cwd\":\"/repo\"}\n{\"type\":\"assistant\"}\n";
    tokio::fs::write(&path, lines).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let events = walk_once_with(&path, Duration::from_secs(3600), drifting, &cursors, &seen).await;
    assert!(
        (events.iter()).any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "{events:?}"
    );
    let logs = logs.contents();
    let breadcrumbs = logs.matches(crate::source::drift::TARGET).count();
    assert_eq!(breadcrumbs, lines.lines().count(), "{logs}");
}

/// The oversized twin: on an ended path both verdicts on the skipped span's
/// tail, its end and its revive, decode silently, and the rescan that seeds
/// from that tail breadcrumbs each of its lines once.
#[tokio::test]
async fn an_oversized_skips_verdicts_leave_drift_to_the_rescan() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ended-big.jsonl");
    tokio::fs::write(&path, HEAD_LINE).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    walk_once_with(&path, Duration::from_secs(3600), drifting, &cursors, &seen).await;
    seen.lock()
        .await
        .insert(path.clone(), Sight::ended(None, None));
    let full = oversized_body(&["{\"type\":\"tool_use\"}\n".to_string()]);
    tokio::fs::write(&path, &full).await.unwrap();

    let (logs, _guard) = crate::test_capture::capture_warns();
    walk_once_with(&path, Duration::from_secs(3600), drifting, &cursors, &seen).await;
    let window = &full.as_bytes()[full.len() - LOOK_BACK_BYTES as usize..];
    let from_first_whole = &window[crate::source::admit::first_whole_line(window, false)..];
    let rescanned = crate::source::admit::lines(from_first_whole).count();
    let logs = logs.contents();
    let breadcrumbs = logs.matches(crate::source::drift::TARGET).count();
    assert_eq!(breadcrumbs, rescanned, "{logs}");
}

/// The refusal leaves the path unseen, as first sight's gate does, so a resume
/// whose first append shows no life (omp's text-only turn) still registers.
#[tokio::test]
async fn a_revouch_refuses_an_ended_transcript_until_its_next_append() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{LIVE_UUID}.jsonl"));
    tokio::fs::write(
        &path,
        "{\"type\":\"assistant\",\"cwd\":\"/repo\"}\n\
         {\"type\":\"system\",\"subtype\":\"session_end\"}\n",
    )
    .await
    .unwrap();
    let file_len = tokio::fs::metadata(&path).await.unwrap().len();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let live: Arc<Mutex<HashSet<String>>> =
        Arc::new(Mutex::new(HashSet::from([LIVE_UUID.to_string()])));
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
    let source: Arc<str> = Arc::from("test");
    let decoders = SourceDecoders {
        decode_line: t_decode_stem_keyed,
        id_derive: super::folded::FoldedDeriver::new(crate::source::claude_code::cc_id_from_path),
        ..t_decoders()
    };
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(3600),
        live: &live,
        follower: None,
    };

    let mut read = RootRead::default();
    scan_root(dir.path(), decoders, &ctx, &mut read).await;
    assert!(
        drain_events(&mut rx).is_empty(),
        "the first pass must park the ended transcript silently"
    );
    scan_root(dir.path(), decoders, &ctx, &mut read).await;
    let events = drain_events(&mut rx);
    assert!(
        events.is_empty(),
        "a re-vouched ENDED transcript must not be replayed, got {events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(file_len),
        "the ended transcript's cursor must stay parked at EOF (no reset-to-0 replay)"
    );
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut file, b"{\"type\":\"assistant\"}\n").unwrap();
    scan_root(dir.path(), decoders, &ctx, &mut read).await;
    let events = drain_events(&mut rx);
    assert!(
        (events.iter()).any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "{events:?}"
    );
}

#[tokio::test]
async fn probe_live_oversized_ended_first_sight_stays_unregistered() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{LIVE_UUID}.jsonl"));
    let mut full = String::from("{\"type\":\"assistant\",\"cwd\":\"/repo/head\"}\n");
    full.push_str(&"{\"type\":\"assistant\"}\n".repeat(60_000));
    full.push_str("{\"type\":\"system\",\"subtype\":\"session_end\"}\n");
    assert!(
        full.len() > MAX_PENDING,
        "body must exceed MAX_PENDING_BYTES"
    );
    tokio::fs::write(&path, &full).await.unwrap();
    backdate_one_hour(&path);
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_once_live(
        &path,
        Duration::from_secs(60),
        &[LIVE_UUID],
        &cursors,
        &seen,
    )
    .await;
    assert!(
        events.is_empty(),
        "an ended oversized probe-admitted first sight must not register a ghost \
         (and its terminator is a reducer no-op for the unknown id it parks), got {events:?}"
    );
    assert!(
        !seen.lock().await.contains_key(&path),
        "an ended oversized probe-admitted first sight must not claim/register"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(full.len() as u64),
        "backlog must be skipped to EOF, not replayed"
    );
}

#[tokio::test]
async fn probe_parent_uuid_does_not_admit_subagent_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let sub_dir = dir.path().join(LIVE_UUID).join("subagents");
    tokio::fs::create_dir_all(&sub_dir).await.unwrap();
    let path = sub_dir.join("agent-deadbeef.jsonl");
    tokio::fs::write(&path, "{\"type\":\"assistant\",\"cwd\":\"/repo\"}\n")
        .await
        .unwrap();
    backdate_one_hour(&path);
    let len = tokio::fs::metadata(&path).await.unwrap().len();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_once_live(
        &path,
        Duration::from_secs(60),
        &[LIVE_UUID],
        &cursors,
        &seen,
    )
    .await;
    assert!(
        events.is_empty(),
        "a stale subagent transcript must stay gated even when its parent is probe-live, got {events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(len),
        "gated subagent transcript must be seeded at EOF"
    );
}

const FILLER_LINE: &str = "{\"type\":\"assistant\"}\n";
const HEAD_LINE: &str = "{\"type\":\"assistant\",\"cwd\":\"/repo/head\"}\n";
const MAX_PENDING: usize = super::walk::MAX_PENDING_BYTES as usize;

fn task_dispatch_line(tuid: &str) -> String {
    serde_json::json!({
        "type": "message",
        "message": {
            "role": "assistant",
            "content": [
                { "type": "toolCall", "id": tuid, "name": "task", "arguments": {} }
            ]
        }
    })
    .to_string()
        + "\n"
}

fn task_result_line(tuid: &str) -> String {
    serde_json::json!({
        "type": "message",
        "message": { "role": "toolResult", "toolCallId": tuid }
    })
    .to_string()
        + "\n"
}

fn oversized_body(tail_lines: &[String]) -> String {
    let mut full = String::from(HEAD_LINE);
    while full.len() <= MAX_PENDING + 4096 {
        full.push_str(FILLER_LINE);
    }
    for l in tail_lines {
        full.push_str(l);
    }
    full
}

fn task_start_tuids(events: &[(Transport, AgentEvent)]) -> Vec<String> {
    events
        .iter()
        .filter_map(|(t, e)| match e {
            AgentEvent::ToolUseStart {
                tool_use_id: Some(tuid),
                detail: Some(d),
                ..
            } if d.is_task() => {
                assert_eq!(*t, Transport::Jsonl, "synthesized starts are Jsonl-tagged");
                Some(tuid.clone())
            }
            _ => None,
        })
        .collect()
}

/// A walk with omp's decoder keyed by omp's deriver, as its registry row
/// pairs them: its end ends the path's own agent.
async fn walk_omp(
    path: &Path,
    window: Duration,
    cursors: &Arc<Mutex<HashMap<PathBuf, u64>>>,
    seen: &Arc<Mutex<HashMap<PathBuf, Sight>>>,
) -> Vec<(Transport, AgentEvent)> {
    let decoders = SourceDecoders {
        decode_line: crate::source::omp::decode_omp_line,
        id_derive: super::folded::FoldedDeriver::new(crate::source::omp::omp_id_from_path),
        ..t_decoders()
    };
    walk_decoded(path, window, decoders, cursors, seen).await
}

/// omp's end line, which its decoder alone reads as the session's end.
const OMP_EXIT_LINE: &str = "{\"type\":\"custom\",\"customType\":\"session_exit\",\"data\":{}}\n";

#[tokio::test]
async fn oversized_attach_seeds_unmatched_task_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deleg-big.jsonl");
    let full = oversized_body(&[task_dispatch_line("tu_task")]);
    tokio::fs::write(&path, &full).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_omp(&path, Duration::from_secs(3600), &cursors, &seen).await;
    let start_pos = events
        .iter()
        .position(|(_, e)| matches!(e, AgentEvent::SessionStart { .. }))
        .expect("the oversized first sight must register the agent (#204)");
    assert_eq!(
        task_start_tuids(&events),
        vec!["tu_task".to_string()],
        "the unmatched in-flight dispatch must be re-emitted, got {events:?}"
    );
    let task_pos = events
        .iter()
        .position(|(_, e)| matches!(e, AgentEvent::ToolUseStart { .. }))
        .expect("checked above");
    assert!(
        start_pos < task_pos,
        "registration must precede the synthesized Task start (a JSONL event for an unknown id is a reducer no-op)"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(full.len() as u64),
        "cursor must land at EOF — the scan seeds tasks, it must not replay the backlog"
    );
}

/// The skip may bury a turn's bracket; the window's last one is re-emitted,
/// start or end, so the turn the session is in shows, and one it left ends
/// through the ledger's in-order rule.
#[tokio::test]
async fn oversized_attach_re_emits_the_last_turn_bracket() {
    let line = |inner: &str, turn: &str| {
        serde_json::json!({"type": "event_msg", "payload": {"type": inner, "turn_id": turn}})
            .to_string()
            + "\n"
    };
    let key = |k: &str| crate::state::TurnKey::Id(k.into());
    let ended = [line("task_started", "t1"), line("task_complete", "t1")];
    let started = [line("task_complete", "t1"), line("task_started", "t2")];
    for (tail, want) in [(&ended, (None, Some("t1"))), (&started, (Some("t2"), None))] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-big.jsonl");
        tokio::fs::write(&path, oversized_body(tail)).await.unwrap();
        let (cursors, seen) = Default::default();
        let events = walk_once_with(
            &path,
            Duration::from_secs(3600),
            crate::source::codex::decode_codex_line,
            &cursors,
            &seen,
        )
        .await;
        let brackets: Vec<_> = events
            .iter()
            .filter_map(|(_, e)| match e {
                AgentEvent::TurnStart { turn, .. } => Some((Some(turn.clone()), None)),
                AgentEvent::TurnEnd { turn, .. } => Some((None, turn.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(brackets, [(want.0.map(key), want.1.map(key))], "{events:?}");
    }
}

/// Ultracode holds until it turns off, so a skip that buried its exit must not
/// leave it on: the window's last setting is re-emitted.
#[tokio::test]
async fn oversized_attach_re_emits_the_last_ultracode_setting() {
    let marker = |kind: &str| {
        serde_json::json!({"type": "attachment", "attachment": {"type": kind}}).to_string() + "\n"
    };
    let tail = [marker("ultra_effort_enter"), marker("ultra_effort_exit")];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cc-big.jsonl");
    tokio::fs::write(&path, oversized_body(&tail))
        .await
        .unwrap();
    let (cursors, seen) = Default::default();
    let events = walk_once_with(
        &path,
        Duration::from_secs(3600),
        crate::source::claude_code::decode_cc_line,
        &cursors,
        &seen,
    )
    .await;
    let settings: Vec<bool> = (events.iter())
        .filter_map(|(_, e)| match e {
            AgentEvent::Ultracode { on, .. } => Some(*on),
            _ => None,
        })
        .collect();
    assert_eq!(settings, [false], "{events:?}");
}

fn cc_decoders() -> SourceDecoders {
    SourceDecoders {
        decode_line: crate::source::claude_code::decode_cc_line,
        id_derive: super::folded::FoldedDeriver::new(crate::source::claude_code::cc_id_from_path),
        path_label: None,
        ..t_decoders()
    }
}

/// The folder each start and each move of `events` names.
fn folders(events: &[(Transport, AgentEvent)]) -> Vec<PathBuf> {
    (events.iter())
        .filter_map(|(_, e)| match e {
            AgentEvent::SessionStart { cwd, .. } | AgentEvent::Cwd { cwd, .. } => Some(cwd.clone()),
            _ => None,
        })
        .collect()
}

/// A read that registers says its last folder there alone: sent again after it,
/// the ones before would walk the desk back through them. The start Copilot's
/// transcript opens with (`copilot/fixtures/tool-run-hermetic`) names the first
/// of them, and moves no desk.
#[tokio::test]
async fn a_read_that_registers_sends_no_folder_it_left() {
    let relocated = |to: &str| serde_json::json!({"type": "relocated", "relocatedCwd": to});
    let changed =
        |to: &str| serde_json::json!({"type": "session.context_changed", "data": {"cwd": to}});
    let start = serde_json::json!({
        "type": "session.start", "data": {"sessionId": "sid", "context": {"cwd": "/work/a"}}
    });
    let copilot = SourceDecoders {
        decode_line: crate::source::copilot::decode_copilot_line,
        id_derive: super::folded::FoldedDeriver::new(crate::source::copilot::copilot_id_from_path),
        ..t_decoders()
    };
    let rows = [
        (
            cc_decoders(),
            format!("{HEAD_LINE}{}\n{}\n", relocated("/work/b"), relocated("/")),
        ),
        (
            copilot,
            format!("{start}\n{}\n{}\n", changed("/work/b"), changed("/")),
        ),
    ];
    for (decoders, body) in rows {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sid").join("events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        tokio::fs::write(&path, body).await.unwrap();
        let (cursors, seen) = Default::default();
        let events =
            walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen).await;
        let moves: Vec<_> = (events.iter())
            .filter_map(|(_, e)| match e {
                AgentEvent::Cwd { cwd, .. } => Some(&**cwd),
                _ => None,
            })
            .collect();
        assert_eq!(moves, [Path::new("/")], "{events:?}");
        let office = office_after(&events);
        let desks: Vec<_> = office.agents.values().map(|slot| &*slot.cwd).collect();
        assert_eq!(desks, [Path::new("/")], "{events:?}");
    }
}

/// A read of sidecar lines alone sends no registration, so the folder one names
/// goes out by itself: a hook can have made the desk already.
#[tokio::test]
async fn a_read_that_sends_no_registration_sends_the_folder_it_names() {
    let decoders = SourceDecoders {
        activity_recency: crate::source::claude_code::cc_activity_recency,
        ..cc_decoders()
    };
    let moved =
        |to: &str| serde_json::json!({"type": "relocated", "relocatedCwd": to}).to_string() + "\n";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cc.jsonl");
    let (cursors, seen) = Default::default();
    let walk = || walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen);
    tokio::fs::write(&path, moved("/work/a")).await.unwrap();
    let gated = walk().await;
    assert!(gated.is_empty(), "{gated:?}");

    let both = moved("/work/a") + &moved("/work/b");
    tokio::fs::write(&path, both).await.unwrap();
    let events = walk().await;
    assert_eq!(folders(&events), [Path::new("/work/b")], "{events:?}");
}

/// The same past the skip's cap, on a transcript the first-sight gate left
/// unregistered.
#[tokio::test]
async fn an_oversized_read_that_sends_no_registration_sends_its_last_move() {
    let decoders = SourceDecoders {
        activity_recency: crate::source::claude_code::cc_activity_recency,
        ..cc_decoders()
    };
    let moved =
        |to: &str| serde_json::json!({"type": "relocated", "relocatedCwd": to}).to_string() + "\n";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cc.jsonl");
    let mut body = String::new();
    while body.len() as u64 <= super::walk::MAX_PENDING_BYTES {
        body.push_str(&moved("/work/a"));
    }
    body.push_str(&moved("/work/b"));
    tokio::fs::write(&path, body).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::from([(path.clone(), 0)])));
    let seen = Default::default();
    let events = walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen).await;
    assert_eq!(folders(&events), [Path::new("/work/b")], "{events:?}");
    assert!(
        !seen.lock().await.contains_key(&path),
        "it claims no session"
    );
}

/// A move buried in a skip is re-emitted, and the path's every registration
/// sends the new folder: a desk the idle sweep removed comes back
/// from it.
#[tokio::test]
async fn an_oversized_backlog_keeps_its_last_move() {
    let moved =
        |to: &str| serde_json::json!({"type": "relocated", "relocatedCwd": to}).to_string() + "\n";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cc-big.jsonl");
    let mut body = oversized_body(&[moved("/work/b"), moved("/work/new")]);
    tokio::fs::write(&path, &body).await.unwrap();
    let (cursors, seen) = Default::default();
    let decoders = cc_decoders();
    let walk = || walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen);
    let events = walk().await;
    // The registration's two, and the move's own.
    let new = Path::new("/work/new");
    assert_eq!(folders(&events), [new; 3], "{events:?}");

    let call = serde_json::json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "later", "name": "Bash", "input": {}}]}});
    body.push_str(&format!("{call}\n"));
    tokio::fs::write(&path, &body).await.unwrap();
    let again = walk().await;
    assert_eq!(folders(&again), [new; 2], "{again:?}");
}

/// The lines a skip passes over can hold a move, so the folder the head names
/// may be one the session left: it makes a desk there, and moves none.
#[tokio::test]
async fn a_folder_only_the_head_names_moves_no_desk_past_a_skip() {
    let moved =
        |to: &str| serde_json::json!({"type": "relocated", "relocatedCwd": to}).to_string() + "\n";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cc-big.jsonl");
    let rest = oversized_body(&[]).split_off(HEAD_LINE.len());
    let mut body = format!("{HEAD_LINE}{}{rest}", moved("/work/b"));
    tokio::fs::write(&path, &body).await.unwrap();
    let (cursors, seen) = Default::default();
    let decoders = cc_decoders();
    let walk = || walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen);
    let kinds = |events: &[(Transport, AgentEvent)]| -> (usize, usize) {
        let count = |f: fn(&AgentEvent) -> bool| events.iter().filter(|(_, e)| f(e)).count();
        (
            count(|e| matches!(e, AgentEvent::SessionStart { .. })),
            count(|e| matches!(e, AgentEvent::Cwd { .. })),
        )
    };
    let first = walk().await;
    assert_eq!(kinds(&first), (1, 0), "{first:?}");

    let call = serde_json::json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "later", "name": "Bash", "input": {}}]}});
    body.push_str(&format!("{call}\n"));
    tokio::fs::write(&path, &body).await.unwrap();
    let again = walk().await;
    assert_eq!(kinds(&again), (1, 0), "{again:?}");

    body.push_str(&format!("{}{call}\n", moved("/work/c")));
    tokio::fs::write(&path, &body).await.unwrap();
    let last = walk().await;
    let to = Path::new("/work/c");
    assert_eq!(folders(&last), [to; 2], "{last:?}");
}

/// A claim made before a skip can be left by a move the skip buried, as a head
/// can ([`a_folder_only_the_head_names_moves_no_desk_past_a_skip`]).
#[tokio::test]
async fn a_claims_folder_moves_no_desk_past_a_later_skip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cc.jsonl");
    let (cursors, seen) = Default::default();
    let decoders = cc_decoders();
    let walk = || walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen);
    tokio::fs::write(&path, HEAD_LINE).await.unwrap();
    let head = Path::new("/repo/head");
    assert_eq!(folders(&walk().await), [head; 2]);

    let call = serde_json::json!({"type": "assistant", "message": {"content": [
        {"type": "tool_use", "id": "later", "name": "Bash", "input": {}}]}});
    let moved = serde_json::json!({"type": "relocated", "relocatedCwd": "/work/b"});
    let skipped = format!(
        "{HEAD_LINE}{moved}\n{}",
        oversized_body(&[format!("{call}\n")])
    );
    tokio::fs::write(&path, &skipped).await.unwrap();
    let past = walk().await;
    assert_eq!(folders(&past), [head], "{past:?}");
}

/// A resume that names no folder says nothing of where the life before it went.
#[tokio::test]
async fn a_new_life_in_a_read_moves_no_desk_to_the_reads_first_folder() {
    let decoders = SourceDecoders {
        decode_line: crate::source::copilot::decode_copilot_line,
        id_derive: super::folded::FoldedDeriver::new(crate::source::copilot::copilot_id_from_path),
        ..t_decoders()
    };
    let line = |kind: &str, data: serde_json::Value| {
        // `cwd` for the test source's extractor, on the start alone.
        let head = (kind == "session.start").then_some("/work/a");
        serde_json::json!({"type": kind, "data": data, "cwd": head}).to_string() + "\n"
    };
    let body = [
        line(
            "session.start",
            serde_json::json!({"sessionId": "sid", "context": {"cwd": "/work/a"}}),
        ),
        line(
            "session.context_changed",
            serde_json::json!({"cwd": "/work/b"}),
        ),
        line("session.shutdown", serde_json::json!({})),
        line("session.resume", serde_json::json!({})),
        line(
            "tool.execution_start",
            serde_json::json!({"toolCallId": "t", "toolName": "view"}),
        ),
    ]
    .concat();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sid").join("events.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    tokio::fs::write(&path, body).await.unwrap();
    let (cursors, seen) = Default::default();
    let events = walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen).await;
    let ends = |e: &AgentEvent| matches!(e, AgentEvent::SessionEnd { .. });
    assert!(events.iter().any(|(_, e)| ends(e)), "{events:?}");
    let moves: Vec<_> = (events.iter())
        .filter_map(|(_, e)| match e {
            AgentEvent::Cwd { cwd, .. } => Some(&**cwd),
            _ => None,
        })
        .collect();
    assert_eq!(moves, [Path::new("/work/b")], "{events:?}");
}

/// A resume that names no folder starts in the one its last life ended in, not
/// the one its transcript opens with, however its lines fall into reads.
#[tokio::test]
async fn a_new_life_starts_in_the_folder_the_last_one_ended_in() {
    let decoders = SourceDecoders {
        decode_line: crate::source::copilot::decode_copilot_line,
        id_derive: super::folded::FoldedDeriver::new(crate::source::copilot::copilot_id_from_path),
        ..t_decoders()
    };
    let line = |kind: &str, data: serde_json::Value| {
        // `cwd` for the test source's extractor, on the start alone.
        let head = (kind == "session.start").then_some("/work/a");
        serde_json::json!({"type": kind, "data": data, "cwd": head}).to_string() + "\n"
    };
    let shutdown = line("session.shutdown", serde_json::json!({}));
    let start = line(
        "session.start",
        serde_json::json!({"sessionId": "sid", "context": {"cwd": "/work/a"}}),
    );
    let moved = line(
        "session.context_changed",
        serde_json::json!({"cwd": "/work/b"}),
    );
    let resumed = line("session.resume", serde_json::json!({}))
        + &line(
            "tool.execution_start",
            serde_json::json!({"toolCallId": "t", "toolName": "view"}),
        );
    // The third life starts in the folder the second, which named none, kept.
    let again = format!("{resumed}{shutdown}{resumed}");
    let skipped = "\n".repeat(MAX_PENDING);
    let (a, b) = (Some("/work/a"), Some("/work/b"));
    // A cursor past the end reads the file again from its top: a replay, which
    // registers no life that ended.
    let replay = HashMap::from([(PathBuf::from("events.jsonl"), u64::MAX)]);
    for (case, cursors, reads, want) in [
        (
            "one read",
            HashMap::new(),
            vec![format!("{start}{moved}{shutdown}{again}")],
            [b, b, b],
        ),
        (
            "a replay",
            replay,
            vec![format!("{start}{moved}{shutdown}{again}")],
            [b, None, b],
        ),
        // The end in a read of its own: a first sight of an ended file is gated.
        (
            "an end alone",
            HashMap::new(),
            vec![format!("{start}{moved}"), shutdown.clone(), again.clone()],
            [b, b, b],
        ),
        (
            "a move a skip buried",
            HashMap::new(),
            vec![
                start.clone(),
                format!("{skipped}{moved}{shutdown}"),
                again.clone(),
            ],
            [a, b, b],
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let sid = dir.path().join("sid");
        std::fs::create_dir_all(&sid).unwrap();
        let path = sid.join("events.jsonl");
        let cursors = (cursors.into_iter()).map(|(file, at)| (sid.join(file), at));
        let cursors = Arc::new(Mutex::new(cursors.collect()));
        let seen = Default::default();
        let mut events = Vec::new();
        for read in &reads {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(read.as_bytes())
                .unwrap();
            let window = Duration::from_secs(3600);
            events.extend(walk_decoded(&path, window, decoders, &cursors, &seen).await);
        }
        let lives = events
            .split(|(_, e)| matches!(e, AgentEvent::SessionEnd { .. }))
            .map(|life| folders(life).first().cloned());
        assert_eq!(
            lives.collect::<Vec<_>>(),
            want.map(|folder| folder.map(PathBuf::from)),
            "{case}: {events:?}"
        );
    }
}

/// A session gated at first sight, ended or idle past the window, comes back in
/// the last folder its transcript names, not the one it opens with, however much
/// its next read holds, unless it was named past the look-back.
#[tokio::test]
async fn a_gated_session_comes_back_in_the_last_folder_it_named() {
    let decoders = SourceDecoders {
        decode_line: crate::source::copilot::decode_copilot_line,
        id_derive: super::folded::FoldedDeriver::new(crate::source::copilot::copilot_id_from_path),
        ..t_decoders()
    };
    let line = |kind: &str, data: serde_json::Value| {
        // `cwd` for the test source's extractor, on the start alone.
        let head = (kind == "session.start").then_some("/work/a");
        serde_json::json!({"type": kind, "data": data, "cwd": head}).to_string() + "\n"
    };
    let changed = |to: &str| line("session.context_changed", serde_json::json!({"cwd": to}));
    let start = line(
        "session.start",
        serde_json::json!({"sessionId": "sid", "context": {"cwd": "/work/a"}}),
    );
    let moved = changed("/work/b");
    let shutdown = line("session.shutdown", serde_json::json!({}));
    let call = line(
        "tool.execution_start",
        serde_json::json!({"toolCallId": "t", "toolName": "view"}),
    );
    let padding = "\n".repeat(LOOK_BACK_BYTES as usize);
    let skipped = "\n".repeat(MAX_PENDING);
    let window = Duration::from_secs(60);
    let [a, b, c] = ["/work/a", "/work/b", "/work/c"].map(Path::new);
    let again = changed("/work/c");
    // How much can follow the move for the look-back to still hold its line, and the
    // line break ahead of it, without which the line reads as cut.
    let reach = padding.len() - moved.len() - "\n".len();
    let idle = String::new();
    for (case, then, next, want) in [
        ("ended", &shutdown, call.clone(), vec![b]),
        ("idle", &idle, call.clone(), vec![b]),
        ("a long read", &idle, format!("{padding}{call}"), vec![b]),
        ("a skipped read", &idle, format!("{skipped}{call}"), vec![b]),
        (
            "a move a skip buried",
            &idle,
            format!("{skipped}{again}{call}"),
            vec![c; 3],
        ),
        (
            "a move the look-back just reaches",
            &"\n".repeat(reach),
            call.clone(),
            vec![b],
        ),
        (
            "a move one byte past the look-back",
            &"\n".repeat(reach + 1),
            call.clone(),
            vec![a],
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sid").join("events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{start}{moved}{then}")).unwrap();
        if *then != shutdown {
            backdate_one_hour(&path);
        }
        let (cursors, seen) = Default::default();
        let gated = walk_decoded(&path, window, decoders, &cursors, &seen).await;
        assert!(gated.is_empty(), "premise, {case}: {gated:?}");
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(next.as_bytes()).unwrap();
        let events = walk_decoded(&path, window, decoders, &cursors, &seen).await;
        assert_eq!(folders(&events), want, "{case}: {events:?}");
    }
}

/// Only a turn's `turn_context` lines say codex's own reviewer decides it:
/// skipped, the turn's approvals would each ask for the user, those of a cell
/// that outlives it too.
#[tokio::test]
async fn oversized_attach_re_emits_each_turn_codexs_own_reviewer_decides() {
    let context = |turn: &str| {
        serde_json::json!({"type": "turn_context", "payload": {"turn_id": turn,
            "approval_policy": "on-request", "approvals_reviewer": "auto_review"}})
        .to_string()
            + "\n"
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("codex-big.jsonl");
    tokio::fs::write(&path, oversized_body(&[context("t1"), context("t2")]))
        .await
        .unwrap();
    let (cursors, seen) = Default::default();
    let events = walk_once_with(
        &path,
        Duration::from_secs(3600),
        crate::source::codex::decode_codex_line,
        &cursors,
        &seen,
    )
    .await;
    let reviewed: Vec<&Resolution> = (events.iter())
        .filter_map(|(_, e)| match e {
            AgentEvent::UserActionResolved { by, .. } => Some(by),
            _ => None,
        })
        .collect();
    let [t1, t2] = ["t1", "t2"].map(|turn| Resolution::Reviewer(TurnKey::Id(turn.into())));
    assert_eq!(reviewed, [&t1, &t2], "{events:?}");
}

/// A child's end its CLI recorded in its parent's transcript, a delivered
/// notice, is re-emitted from a skipped span: nothing else would end the
/// child before the stale sweep.
#[tokio::test]
async fn an_oversized_backlog_keeps_its_child_ends() {
    let notice = serde_json::json!({"type": "user", "timestamp": "2026-11-30T18:04:29.468Z",
        "origin": {"kind": "task-notification", "producer": "session-task"},
        "message": {"role": "user", "content":
            "<task-notification>\n<task-id>a1</task-id>\n<status>completed</status>\n</task-notification>"}})
    .to_string()
        + "\n";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cc-big.jsonl");
    tokio::fs::write(&path, oversized_body(&[notice]))
        .await
        .unwrap();
    let (cursors, seen) = Default::default();
    let events = walk_once_with(
        &path,
        Duration::from_secs(3600),
        crate::source::claude_code::decode_cc_line,
        &cursors,
        &seen,
    )
    .await;
    let child = AgentId::from_parts("test", "agent-a1");
    assert!(
        events.iter().any(|(_, e)| matches!(e,
            AgentEvent::SessionEnd { agent_id, as_child: true } if *agent_id == child)),
        "{events:?}"
    );
}

/// A file of records is read whole when the walk first meets it, its events
/// sent as they decode, and registers nothing of its own.
#[tokio::test]
async fn a_records_file_registers_nothing_and_sends_what_it_records() {
    fn records(_p: &Path) -> PathKind {
        PathKind::Records
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.jsonl");
    let ended = "{\"subtype\":\"session_end\"}\n";
    tokio::fs::write(&path, format!("{{\"type\":\"started\"}}\n{ended}"))
        .await
        .unwrap();
    let decoders = SourceDecoders {
        classifier: records,
        ..t_decoders()
    };
    let (cursors, seen) = Default::default();
    let events = walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen).await;
    assert!(
        matches!(
            &events[..],
            [(Transport::Jsonl, AgentEvent::SessionEnd { .. })]
        ),
        "{events:?}"
    );
    assert_eq!(seen.lock().await.get(&path), None, "no claim");
}

/// A meta file its CLI writes after the transcript's first lines is read on a
/// later read of that transcript, once, and a re-registration resends none.
#[tokio::test]
async fn a_meta_file_is_read_once_its_registration_stands() {
    fn meta_file(_t: &str, s: &str, v: &serde_json::Value) -> Vec<AgentEvent> {
        vec![AgentEvent::ParentLink {
            agent_id: AgentId::from_parts(s, v["child"].as_str().unwrap_or("")),
            parent_id: AgentId::from_parts(s, "p"),
        }]
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-a1.jsonl");
    let decoders = SourceDecoders {
        decode_line: t_decode_lifecycle,
        meta_file: Some(crate::source::decoder::MetaFile {
            suffix: ".meta.json",
            has_one: |_| true,
            decode: meta_file,
        }),
        ..t_decoders()
    };
    let links = |events: &[(Transport, AgentEvent)]| {
        (events.iter())
            .filter(|(_, e)| matches!(e, AgentEvent::ParentLink { .. }))
            .count()
    };
    let append = |path: &Path, line: &str| {
        let mut f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        f.write_all(line.as_bytes()).unwrap();
    };
    let (cursors, seen) = Default::default();
    let window = Duration::from_secs(3600);
    tokio::fs::write(&path, "{\"type\":\"tool_use\"}\n")
        .await
        .unwrap();
    let first = walk_decoded(&path, window, decoders, &cursors, &seen).await;
    assert_eq!(links(&first), 0, "not written yet: {first:?}");
    tokio::fs::write(
        dir.path().join("agent-a1.meta.json"),
        "{\"child\":\"agent-a1\"}",
    )
    .await
    .unwrap();
    append(&path, "{\"type\":\"tool_use\"}\n");
    let second = walk_decoded(&path, window, decoders, &cursors, &seen).await;
    assert_eq!(links(&second), 1, "{second:?}");
    append(&path, "{\"type\":\"tool_use\"}\n");
    let third = walk_decoded(&path, window, decoders, &cursors, &seen).await;
    assert_eq!(links(&third), 0, "read once: {third:?}");
}

/// A FIFO where a meta file goes never holds the watcher waiting for a writer.
#[cfg(unix)]
#[tokio::test]
async fn a_fifo_for_a_meta_file_holds_no_walk() {
    let dir = tempfile::tempdir().unwrap();
    let (path, fifo) = (dir.path().join("a.jsonl"), dir.path().join("a.meta.json"));
    std::fs::write(&path, "{\"type\":\"tool_use\"}\n").unwrap();
    let made = std::process::Command::new("mkfifo").arg(&fifo).status();
    assert!(made.unwrap().success());
    let decoders = SourceDecoders {
        decode_line: t_decode_lifecycle,
        meta_file: Some(crate::source::decoder::MetaFile {
            suffix: ".meta.json",
            has_one: |_| true,
            decode: |_, _, _| Vec::new(),
        }),
        ..t_decoders()
    };
    let (cursors, seen) = Default::default();
    let walk = walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen);
    let walked = tokio::time::timeout(Duration::from_secs(5), walk).await;
    // Frees a reader that did wait, or the runtime's drop waits on it.
    let _ = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&fifo);
    assert!(walked.is_ok(), "the walk waits on the FIFO");
}

/// A meta file its CLI writes after the transcript's last line is read on a
/// later walk all the same, though the transcript holds nothing new.
#[tokio::test]
async fn a_meta_file_written_after_the_transcripts_last_line_is_read() {
    fn meta_file(_t: &str, s: &str, _v: &serde_json::Value) -> Vec<AgentEvent> {
        vec![AgentEvent::ParentLink {
            agent_id: AgentId::from_parts(s, "agent-a1"),
            parent_id: AgentId::from_parts(s, "p"),
        }]
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-a1.jsonl");
    let decoders = SourceDecoders {
        decode_line: t_decode_lifecycle,
        meta_file: Some(crate::source::decoder::MetaFile {
            suffix: ".meta.json",
            has_one: |_| true,
            decode: meta_file,
        }),
        ..t_decoders()
    };
    let links = |events: &[(Transport, AgentEvent)]| {
        (events.iter())
            .filter(|(_, e)| matches!(e, AgentEvent::ParentLink { .. }))
            .count()
    };
    let (cursors, seen) = Default::default();
    let window = Duration::from_secs(3600);
    tokio::fs::write(&path, "{\"type\":\"tool_use\"}\n")
        .await
        .unwrap();
    let first = walk_decoded(&path, window, decoders, &cursors, &seen).await;
    assert_eq!(links(&first), 0, "not written yet: {first:?}");
    tokio::fs::write(dir.path().join("agent-a1.meta.json"), "{}")
        .await
        .unwrap();
    let second = walk_decoded(&path, window, decoders, &cursors, &seen).await;
    assert_eq!(links(&second), 1, "{second:?}");
}

/// A meta file Claude Code's agent listing still reads, one of 1 MiB (`JRe` in
/// the 2.1.332 bundle), is read, though its adopt check refuses one past
/// 64 KiB; one whose value ends a byte past the cap is not.
#[tokio::test]
async fn a_meta_file_is_read_to_the_cap_claude_codes_agent_listing_reads_one_to() {
    fn meta_file(_t: &str, s: &str, _v: &serde_json::Value) -> Vec<AgentEvent> {
        vec![AgentEvent::ParentLink {
            agent_id: AgentId::from_parts(s, "agent-a1"),
            parent_id: AgentId::from_parts(s, "p"),
        }]
    }
    let decoders = SourceDecoders {
        decode_line: t_decode_lifecycle,
        meta_file: Some(crate::source::decoder::MetaFile {
            suffix: ".meta.json",
            has_one: |_| true,
            decode: meta_file,
        }),
        ..t_decoders()
    };
    let cap = crate::source::decoder::MetaFile::MAX_BYTES;
    assert_eq!(
        cap,
        1 << 20,
        "Claude Code's agent listing (`JRe`) caps one at 1 MiB"
    );
    for (len, read) in [(cap, true), (cap + 1, false)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-a1.jsonl");
        tokio::fs::write(&path, "{\"type\":\"tool_use\"}\n")
            .await
            .unwrap();
        let (open, close) = ("{\"pad\":\"", "\"}");
        let pad = "x".repeat(len - open.len() - close.len());
        tokio::fs::write(
            dir.path().join("agent-a1.meta.json"),
            format!("{open}{pad}{close}"),
        )
        .await
        .unwrap();
        let (cursors, seen) = Default::default();
        let events =
            walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen).await;
        let linked = (events.iter()).any(|(_, e)| matches!(e, AgentEvent::ParentLink { .. }));
        assert_eq!(linked, read, "{len} bytes");
    }
}

/// A Workflow journal over the pending cap claims no slot of its own, and the
/// rescan of its tail sends the agent ends it holds.
#[tokio::test]
async fn an_oversized_records_file_registers_nothing_and_keeps_its_child_ends() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.jsonl");
    let mut body = String::new();
    while body.len() <= MAX_PENDING + 4096 {
        body.push_str("{\"type\":\"started\",\"agentId\":\"a0\"}\n");
    }
    body.push_str("{\"type\":\"result\",\"agentId\":\"a1\"}\n");
    tokio::fs::write(&path, body).await.unwrap();
    let decoders = SourceDecoders {
        decode_line: decode_cc_line,
        classifier: crate::source::claude_code::classify_path,
        ..t_decoders()
    };
    let (cursors, seen) = Default::default();
    let events = walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen).await;
    let child = AgentId::from_parts("test", "agent-a1");
    assert!(
        matches!(&events[..], [(Transport::Jsonl, AgentEvent::SessionEnd { agent_id, as_child: true })]
            if *agent_id == child),
        "{events:?}"
    );
    assert_eq!(seen.lock().await.get(&path), None, "no claim");
}

/// A file of records is as old as the sessions it records: one last written
/// past the window is seeded at its end and sends nothing, one inside it is
/// read.
#[tokio::test]
async fn a_records_file_past_the_window_is_seeded_at_its_end_and_one_inside_is_read() {
    fn records(_p: &Path) -> PathKind {
        PathKind::Records
    }
    const WINDOW: Duration = Duration::from_secs(3600);
    // Wide enough that the walk's own clock read never crosses the bound.
    const MARGIN: Duration = Duration::from_secs(60);
    let body = "{\"subtype\":\"session_end\"}\n";
    for (age, read) in [(WINDOW + MARGIN, false), (WINDOW - MARGIN, true)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.jsonl");
        tokio::fs::write(&path, body).await.unwrap();
        let mtime = std::time::SystemTime::now() - age;
        std::fs::set_times(&path, std::fs::FileTimes::new().set_modified(mtime)).unwrap();
        let decoders = SourceDecoders {
            classifier: records,
            ..t_decoders()
        };
        let (cursors, seen) = Default::default();
        let events = walk_decoded(&path, WINDOW, decoders, &cursors, &seen).await;
        assert_eq!(events.is_empty(), !read, "{age:?}: {events:?}");
        let cursor = cursors.lock().await.get(&path).copied();
        assert_eq!(cursor, Some(body.len() as u64), "{age:?}");
    }
}

/// A fresh Workflow journal is read though its tail holds no turn: the
/// recency a session's transcript is judged by would seed it at its end and
/// drop the agent ends it records.
#[tokio::test]
async fn a_fresh_journal_is_read_though_its_tail_holds_no_turn() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.jsonl");
    let body =
        "{\"type\":\"started\",\"agentId\":\"a1\"}\n{\"type\":\"result\",\"agentId\":\"a1\"}\n";
    tokio::fs::write(&path, body).await.unwrap();
    let decoders = SourceDecoders {
        decode_line: decode_cc_line,
        activity_recency: cc_activity_recency,
        classifier: crate::source::claude_code::classify_path,
        ..t_decoders()
    };
    let (cursors, seen) = Default::default();
    let events = walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen).await;
    let child = AgentId::from_parts("test", "agent-a1");
    assert!(
        matches!(&events[..], [(Transport::Jsonl, AgentEvent::SessionEnd { agent_id, as_child: true })]
            if *agent_id == child),
        "{events:?}"
    );
}

/// An oversized transcript that registers reads its meta file too: a finished
/// child never appended again would otherwise never be paired with its call.
#[tokio::test]
async fn an_oversized_transcript_reads_its_meta_file() {
    fn meta_file(_t: &str, s: &str, _v: &serde_json::Value) -> Vec<AgentEvent> {
        vec![AgentEvent::ParentLink {
            agent_id: AgentId::from_parts(s, "agent-a1"),
            parent_id: AgentId::from_parts(s, "p"),
        }]
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent-a1.jsonl");
    tokio::fs::write(&path, oversized_body(&[])).await.unwrap();
    tokio::fs::write(dir.path().join("agent-a1.meta.json"), "{}")
        .await
        .unwrap();
    let decoders = SourceDecoders {
        meta_file: Some(crate::source::decoder::MetaFile {
            suffix: ".meta.json",
            has_one: |_| true,
            decode: meta_file,
        }),
        ..t_decoders()
    };
    let (cursors, seen) = Default::default();
    let events = walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen).await;
    assert!(
        (events.iter()).any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "{events:?}"
    );
    assert!(
        (events.iter()).any(|(_, e)| matches!(e, AgentEvent::ParentLink { .. })),
        "{events:?}"
    );
}

/// Nothing restores a model or a level the skip buried until the session's
/// next assistant line, so the window's last of each is re-emitted, even when
/// the last line names only one.
#[tokio::test]
async fn oversized_attach_re_emits_the_last_model_and_level() {
    let assistant = |model: &str, level: &str| {
        serde_json::json!({"type": "assistant", "perTurnEffort": level,
            "message": {"model": model, "content": []}})
        .to_string()
            + "\n"
    };
    let tail = [
        assistant("claude-opus-5-5", "xhigh"),
        assistant("<synthetic>", "max"),
    ];
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cc-big.jsonl");
    tokio::fs::write(&path, oversized_body(&tail))
        .await
        .unwrap();
    let (cursors, seen) = Default::default();
    let events = walk_once_with(
        &path,
        Duration::from_secs(3600),
        crate::source::claude_code::decode_cc_line,
        &cursors,
        &seen,
    )
    .await;
    let infos: Vec<_> = (events.iter())
        .filter_map(|(_, e)| match e {
            AgentEvent::ModelInfo { model, effort, .. } => Some((model.clone(), effort.clone())),
            _ => None,
        })
        .collect();
    let want = (Some("claude-opus-5-5".to_owned()), Some("max".to_owned()));
    assert_eq!(infos, [want], "{events:?}");
}

/// A copilot child writes into its root's file, so the window's last model can
/// be the child's while the root's lies further up.
#[tokio::test]
async fn oversized_attach_re_emits_each_agents_last_model() {
    let usage = |agent: Option<&str>, model: &str| {
        let mut line = serde_json::json!({"type": "session.usage_record", "id": model,
            "data": {"usage": {"model": model, "inputTokens": 1, "outputTokens": 1}}});
        if let Some(agent) = agent {
            line["agentId"] = agent.into();
        }
        line.to_string() + "\n"
    };
    let tail = [usage(None, "gpt-root"), usage(Some("child"), "gpt-child")];
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("65f8cef9-7dd8-46fa-9f6a-78cc95f68ab3");
    std::fs::create_dir(&session).unwrap();
    let path = session.join("events.jsonl");
    tokio::fs::write(&path, oversized_body(&tail))
        .await
        .unwrap();
    let (cursors, seen) = Default::default();
    let events = walk_once_with(
        &path,
        Duration::from_secs(3600),
        crate::source::copilot::decode_copilot_line,
        &cursors,
        &seen,
    )
    .await;
    let mut models: Vec<_> = (events.iter())
        .filter_map(|(_, e)| match e {
            AgentEvent::ModelInfo {
                agent_id, model, ..
            } => Some((*agent_id, model.clone())),
            _ => None,
        })
        .collect();
    models.sort_by(|a, b| a.1.cmp(&b.1));
    let [(child, child_model), (root, root_model)] = &models[..] else {
        panic!("one model per agent, got {events:?}");
    };
    assert_ne!(child, root);
    assert_eq!(
        (child_model.as_deref(), root_model.as_deref()),
        (Some("gpt-child"), Some("gpt-root"))
    );
}

/// The skip's start goes ahead of its turn's in-flight dispatch, so the
/// dispatch registers in that turn, whose keyed end takes it out of the turn's
/// requests while its subagent runs on.
#[tokio::test]
async fn oversized_attach_re_emits_a_turns_start_before_its_dispatch() {
    let started = serde_json::json!({"type": "event_msg",
        "payload": {"type": "task_started", "turn_id": "t2"}});
    let spawn = serde_json::json!({"type": "response_item", "payload": {
        "type": "function_call", "name": "spawn_agent", "arguments": "", "call_id": "call_s"}});
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-big.jsonl");
    let tail = [started.to_string() + "\n", spawn.to_string() + "\n"];
    tokio::fs::write(&path, oversized_body(&tail))
        .await
        .unwrap();
    let (cursors, seen) = Default::default();
    let events = walk_once_with(
        &path,
        Duration::from_secs(3600),
        crate::source::codex::decode_codex_line,
        &cursors,
        &seen,
    )
    .await;
    let at = |is: &dyn Fn(&AgentEvent) -> bool| events.iter().position(|(_, e)| is(e));
    let start = at(&|e| matches!(e, AgentEvent::TurnStart { .. })).expect("t2's start");
    let dispatch = at(
        &|e| matches!(e, AgentEvent::ToolUseStart { tool_use_id: Some(c), .. } if c == "call_s"),
    )
    .expect("the in-flight dispatch");
    assert!(start < dispatch, "{events:?}");

    let (mut r, mut scene) = (crate::Reducer::new(), crate::SceneState::uniform(4));
    let t0 = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let id = events[start].1.agent_id();
    // The walk registers its slot by its `test` deriver, while codex's decoder keys
    // these events by the rollout's own id.
    let registration = AgentEvent::SessionStart {
        agent_id: id,
        source: "test".into(),
        session_id: "s".into(),
        cwd: "/repo".into(),
        parent_id: None,
    };
    r.apply(&mut scene, registration, t0, Transport::Jsonl);
    for (from, ev) in events {
        r.apply(&mut scene, ev, t0, from);
    }
    let t2 = crate::state::TurnKey::Id("t2".into());
    assert_eq!(r.pending_in(&id, Some(&t2)), ["call_s"]);
    let end = AgentEvent::TurnEnd {
        agent_id: id,
        turn: Some(t2.clone()),
    };
    r.apply(&mut scene, end, t0, Transport::Jsonl);
    assert_eq!(
        r.pending_in(&id, Some(&t2)),
        Vec::<String>::new(),
        "t2's end takes its dispatch out of its requests"
    );
}

#[tokio::test]
async fn oversized_attach_matched_task_is_not_seeded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deleg-done.jsonl");
    let full = oversized_body(&[task_dispatch_line("tu_task"), task_result_line("tu_task")]);
    tokio::fs::write(&path, &full).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_omp(&path, Duration::from_secs(3600), &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "registration still fires, got {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::ToolUseStart { .. })),
        "a matched (returned) dispatch must not be seeded — and no other backlog event may leak from the scan, got {events:?}"
    );
}

#[tokio::test]
async fn pending_span_of_exactly_max_bytes_replays_instead_of_skipping() {
    let bash_line = serde_json::json!({
        "type": "message",
        "message": {
            "role": "assistant",
            "content": [
                { "type": "toolCall", "id": "tu_bash", "name": "bash",
                  "arguments": { "command": "ls" } }
            ]
        }
    })
    .to_string()
        + "\n";
    let target = MAX_PENDING;
    let pad_open = "{\"type\":\"assistant\",\"pad\":\"";
    let pad_close = "\"}\n";
    let pad_len = target - HEAD_LINE.len() - bash_line.len() - pad_open.len() - pad_close.len();
    let full = format!(
        "{HEAD_LINE}{pad_open}{}{pad_close}{bash_line}",
        "x".repeat(pad_len)
    );
    assert_eq!(
        full.len(),
        target,
        "fixture: exactly MAX_PENDING_BYTES pending"
    );

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("boundary.jsonl");
    tokio::fs::write(&path, &full).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let events = walk_omp(&path, Duration::from_secs(3600), &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::ToolUseStart { .. })),
        "an exactly-at-the-cap span must REPLAY (strict >) — the ordinary \
         tool activity must come through, got {events:?}"
    );
}

#[tokio::test]
async fn oversized_attach_seeds_dispatches_across_the_full_scan_window() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deleg-deep.jsonl");
    let mut tail = vec![task_dispatch_line("tu_deep")];
    tail.extend(std::iter::repeat_n(FILLER_LINE.to_string(), 200));
    tail.push(task_dispatch_line("tu_near"));
    let full = oversized_body(&tail);
    tokio::fs::write(&path, &full).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_omp(&path, Duration::from_secs(3600), &cursors, &seen).await;
    assert_eq!(
        task_start_tuids(&events),
        vec!["tu_deep".to_string(), "tu_near".to_string()],
        "both in-flight dispatches across the window must be seeded once, in file order"
    );
}

#[tokio::test]
async fn oversized_attach_ended_session_skips_task_scan() {
    // Pre-seeded KNOWN at the head: a recent ENDED file at FIRST sight is gated
    // by should_seed_at_eof and never reaches the oversized branch at all.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deleg-ended.jsonl");
    let full = oversized_body(&[task_dispatch_line("tu_task"), OMP_EXIT_LINE.to_string()]);
    tokio::fs::write(&path, &full).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::from([(
        path.clone(),
        HEAD_LINE.len() as u64,
    )])));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_omp(&path, Duration::from_secs(3600), &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionEnd { .. })),
        "the buried terminator must still emit SessionEnd, got {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::ToolUseStart { .. })),
        "an ended span must not seed Task starts, got {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "an ended span must not register either (ghost), got {events:?}"
    );
}

/// The oversized twin of a live read: a claimed path whose skipped append shows
/// life emits its first sight's registration again, renaming nothing.
#[tokio::test]
async fn a_claimed_paths_oversized_live_append_emits_its_registration_again() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("claimed-big.jsonl");
    tokio::fs::write(&path, HEAD_LINE).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    walk_omp(&path, Duration::from_secs(3600), &cursors, &seen).await;

    let full = oversized_body(&[task_dispatch_line("tu_task")]);
    tokio::fs::write(&path, &full).await.unwrap();
    let events = walk_omp(&path, Duration::from_secs(3600), &cursors, &seen).await;
    let registration: Vec<_> = (events.iter())
        .filter(|(_, e)| {
            matches!(
                e,
                AgentEvent::SessionStart { .. } | AgentEvent::Rename { .. }
            )
        })
        .collect();
    assert!(
        matches!(registration[..], [(_, AgentEvent::SessionStart { .. })]),
        "{events:?}"
    );
    assert_eq!(task_start_tuids(&events), ["tu_task"], "{events:?}");
}

#[tokio::test]
async fn oversized_attach_unregistered_skips_task_scan() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deleg-stale.jsonl");
    let full = oversized_body(&[task_dispatch_line("tu_task")]);
    tokio::fs::write(&path, &full).await.unwrap();
    backdate_one_hour(&path);
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_omp(&path, Duration::from_secs(60), &cursors, &seen).await;
    assert!(
        events.is_empty(),
        "a gated unregistered oversized file must emit NOTHING — no Task seeding without a slot, got {events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(full.len() as u64),
        "gated file must still be seeded at EOF"
    );
}

#[tokio::test]
async fn oversized_attach_dispatch_outside_window_is_missed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deleg-buried.jsonl");
    let mut full = String::from(HEAD_LINE);
    let dispatch = task_dispatch_line("tu_buried");
    full.push_str(&dispatch);
    let dispatch_end = full.len();
    while full.len() <= MAX_PENDING + 4096 {
        full.push_str(FILLER_LINE);
    }
    assert!(
        (full.len() - dispatch_end) as u64 > LOOK_BACK_BYTES,
        "the dispatch must sit deeper than the scan window"
    );
    tokio::fs::write(&path, &full).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_omp(&path, Duration::from_secs(3600), &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "registration still fires, got {events:?}"
    );
    assert!(
        task_start_tuids(&events).is_empty(),
        "a dispatch outside the tail window is consciously missed (bounded residual), got {events:?}"
    );
}

#[tokio::test]
async fn task_scan_handles_partial_first_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deleg-straddle.jsonl");
    let task_a = task_dispatch_line("tu_straddle");
    let task_b = task_dispatch_line("tu_inside");

    let mut full = String::from(HEAD_LINE);
    // Deep enough that suffix + window keeps the total > MAX_PENDING_BYTES.
    while full.len() < MAX_PENDING {
        full.push_str(FILLER_LINE);
    }
    let offset_a = full.len();
    full.push_str(&task_a);
    full.push_str(&task_b);
    let delta = task_a.len() / 2;
    let target_len = offset_a + delta + LOOK_BACK_BYTES as usize;
    let pad = target_len - full.len();
    assert!(pad > FILLER_LINE.len(), "padding must fit one JSON line");
    full.push_str("{\"type\":\"assistant\"}");
    full.push_str(&" ".repeat(pad - FILLER_LINE.len()));
    full.push('\n');
    assert_eq!(full.len(), target_len);
    let boundary = full.len() - LOOK_BACK_BYTES as usize;
    assert!(
        boundary > offset_a && boundary < offset_a + task_a.len(),
        "the window boundary must split the straddled dispatch mid-line"
    );
    tokio::fs::write(&path, &full).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_omp(&path, Duration::from_secs(3600), &cursors, &seen).await;
    assert_eq!(
        task_start_tuids(&events),
        vec!["tu_inside".to_string()],
        "the complete in-window dispatch seeds; the straddled fragment is skipped, got {events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(full.len() as u64),
        "cursor must land at EOF"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn walk_refuses_symlinked_entries() {
    let outside = tempfile::tempdir().unwrap();
    let foreign = outside.path().join("foreign.jsonl");
    std::fs::write(&foreign, "{\"type\":\"assistant\"}\n").unwrap();

    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real.jsonl");
    std::fs::write(&real, "{\"type\":\"assistant\"}\n").unwrap();
    std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();
    std::os::unix::fs::symlink(&foreign, root.path().join("link.jsonl")).unwrap();
    std::os::unix::fs::symlink(root.path(), root.path().join("loop")).unwrap();

    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(64);
    let source: Arc<str> = Arc::from("test");
    let live = Arc::new(Mutex::new(HashSet::new()));
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(3600),
        live: &live,
        follower: None,
    };
    let mut read = RootRead::default();
    scan_root(root.path(), t_decoders(), &ctx, &mut read).await;
    drop(tx);
    let events = drain_events(&mut rx);

    let real_id = AgentId::from_parts("test", &default_id_from_path(&real));
    assert!(
        events.iter().any(|(_, e)| matches!(
            e,
            AgentEvent::SessionStart { agent_id, .. } if *agent_id == real_id
        )),
        "the real transcript must still register, got {events:?}"
    );
    let foreign_id = AgentId::from_parts("test", &default_id_from_path(&foreign));
    assert!(
        !events.iter().any(|(_, e)| e.agent_id() == foreign_id),
        "a symlinked foreign transcript must emit nothing, got {events:?}"
    );
    assert!(
        cursors
            .lock()
            .await
            .keys()
            .all(|p| p.parent() == Some(root.path()) && !p.is_symlink()),
        "no symlinked or out-of-root path may be tracked: {:?}",
        cursors.lock().await.keys().collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn session_exit_parks_truncated_transcript_so_a_straggler_walk_cannot_resurrect() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.jsonl");
    std::fs::write(
        &path,
        "{\"type\":\"assistant\"}\n{\"type\":\"assistant\"}\n{\"type\":\"assistant\"}\n",
    )
    .unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let window = Duration::from_secs(3600);

    let events = walk_once(&path, window, &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. }))
    );

    std::fs::write(&path, "{\"type\":\"tool_use\"}\n{\"type\":\"tool_use\"}").unwrap();
    let new_len = std::fs::metadata(&path).unwrap().len();
    assert!(
        *cursors.lock().await.get(&path).unwrap() > new_len,
        "fixture: the file must be truncated below the cursor"
    );

    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
    let source: Arc<str> = Arc::from("test");
    let live = Arc::new(Mutex::new(HashSet::new()));
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window,
        live: &live,
        follower: None,
    };
    let id = default_id_from_path(&path);
    let decoders = SourceDecoders {
        decode_line: t_decode_lifecycle,
        ..t_decoders()
    };
    emit_session_exit(&id, decoders, &ctx).await;
    drop(tx);
    let exit_events = drain_events(&mut rx);
    assert!(
        matches!(
            exit_events.as_slice(),
            [(Transport::Jsonl, AgentEvent::SessionEnd { .. })]
        ),
        "the exit drain must emit only the terminator — no stale replay, no registration — got {exit_events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(new_len),
        "a truncated transcript must be PARKED at the new EOF, past its unterminated tail"
    );
    assert!(
        !seen.lock().await.contains_key(&path),
        "seen must be un-claimed so a genuine post-death append revives"
    );

    let events = walk_once(&path, window, &cursors, &seen).await;
    assert!(
        events.is_empty(),
        "a straggler walk after the exit must not resurrect, got {events:?}"
    );

    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"type\":\"assistant\"}\n")
        .unwrap();
    let events = walk_once(&path, window, &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "a post-exit append must re-register, got {events:?}"
    );
}

#[tokio::test]
async fn park_if_truncated_below_cursor_lands_exactly_at_new_eof() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.jsonl");
    std::fs::write(&path, vec![b'x'; 40]).unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::from([(path.clone(), 100u64)])));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let (tx, _rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
    let source: Arc<str> = Arc::from("test");
    let live = Arc::new(Mutex::new(HashSet::new()));
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(3600),
        live: &live,
        follower: None,
    };

    park_if_truncated_below_cursor(&path, &ctx).await;
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(40),
        "the park must land at the NEW EOF, not 0"
    );

    cursors.lock().await.insert(path.clone(), 10);
    park_if_truncated_below_cursor(&path, &ctx).await;
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(10),
        "a cursor at/below the file length must be untouched"
    );
}

#[tokio::test]
async fn scan_root_on_unreadable_root_latches_failure_and_emits_nothing() {
    // A file where the root should be: present, but not listable.
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("projects");
    std::fs::write(&bad, b"").unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
    let source: Arc<str> = Arc::from("test");
    let live = Arc::new(Mutex::new(HashSet::new()));
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(3600),
        live: &live,
        follower: None,
    };

    let mut read = RootRead::default();
    scan_root(&bad, t_decoders(), &ctx, &mut read).await;
    drop(tx);
    let events = drain_events(&mut rx);
    assert!(
        events.is_empty(),
        "an unreadable root discovers no sessions, got {events:?}"
    );
    assert!(
        !read.health.on_failure(),
        "scan_root's Err arm must have already latched the failure"
    );
}

#[tokio::test]
async fn scan_root_on_absent_root_is_healthy_and_emits_nothing() {
    let bad: PathBuf = std::env::temp_dir().join(format!("pixtuoid-no-such-{}", uuid_like()));
    assert!(!bad.exists(), "fixture: the bad root must not exist");
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
    let source: Arc<str> = Arc::from("test");
    let live = Arc::new(Mutex::new(HashSet::new()));
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(3600),
        live: &live,
        follower: None,
    };

    let mut read = RootRead::default();
    scan_root(&bad, t_decoders(), &ctx, &mut read).await;
    drop(tx);
    let events = drain_events(&mut rx);
    assert!(
        events.is_empty(),
        "an absent root discovers no sessions, got {events:?}"
    );
    assert!(
        read.health.on_failure(),
        "an absent root (an uninstalled CLI's) must not latch a failure"
    );
}

#[tokio::test]
async fn scan_root_recovers_after_a_failed_root_reports_success_once() {
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
    let source: Arc<str> = Arc::from("test");
    let live = Arc::new(Mutex::new(HashSet::new()));

    let good = tempfile::tempdir().unwrap();
    let real = good.path().join("real.jsonl");
    tokio::fs::write(&real, "{\"type\":\"assistant\",\"cwd\":\"/r\"}\n")
        .await
        .unwrap();

    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(3600),
        live: &live,
        follower: None,
    };

    let mut read = RootRead::default();
    let bad = good.path().join("projects");
    std::fs::write(&bad, b"").unwrap();
    scan_root(&bad, t_decoders(), &ctx, &mut read).await;
    assert!(rx.try_recv().is_err(), "the bad root emits nothing");
    let absent: PathBuf = std::env::temp_dir().join(format!("pixtuoid-no-such-{}", uuid_like()));
    scan_root(&absent, t_decoders(), &ctx, &mut read).await;
    assert!(
        !read.health.on_failure(),
        "an absent root is no recovery: the failure stays latched"
    );

    scan_root(good.path(), t_decoders(), &ctx, &mut read).await;
    drop(tx);
    let events = drain_events(&mut rx);
    let expected = AgentId::from_parts("test", &default_id_from_path(&real));
    assert!(
        events.iter().any(|(_, e)| matches!(
            e,
            AgentEvent::SessionStart { agent_id, .. } if *agent_id == expected
        )),
        "the recovered root must register the real transcript, got {events:?}"
    );
    assert!(
        !read.health.on_success(),
        "scan_root's Ok arm must have already reported the recovery"
    );
    assert!(
        read.health.on_failure(),
        "a failure after the consumed recovery must report again"
    );
}

#[tokio::test]
async fn walk_jsonl_recurses_into_a_subdirectory_and_registers_nested_transcripts() {
    let dir = tempfile::tempdir().unwrap();
    let day = dir.path().join("day");
    tokio::fs::create_dir_all(&day).await.unwrap();
    let nested = day.join("ses.jsonl");
    tokio::fs::write(&nested, "{\"type\":\"assistant\",\"cwd\":\"/r\"}\n")
        .await
        .unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_once(dir.path(), Duration::from_secs(3600), &cursors, &seen).await;
    let expected = AgentId::from_parts("test", &default_id_from_path(&nested));
    assert!(
        events.iter().any(|(_, e)| matches!(
            e,
            AgentEvent::SessionStart { agent_id, .. } if *agent_id == expected
        )),
        "the nested transcript must register through the directory recursion, got {events:?}"
    );
    assert!(
        cursors.lock().await.contains_key(&nested),
        "the nested transcript's cursor must be tracked"
    );
}

#[tokio::test]
async fn walk_jsonl_skips_a_non_jsonl_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("foo.txt");
    tokio::fs::write(&path, "{\"type\":\"assistant\",\"cwd\":\"/r\"}\n")
        .await
        .unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_once(&path, Duration::from_secs(3600), &cursors, &seen).await;
    assert!(
        events.is_empty(),
        "a non-.jsonl file must emit nothing, got {events:?}"
    );
    assert!(
        cursors.lock().await.is_empty(),
        "a non-.jsonl file must never be tracked"
    );
}

#[tokio::test]
async fn walk_jsonl_on_a_missing_path_is_a_silent_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ghost.jsonl");
    assert!(!path.exists(), "fixture: the path must not exist");
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_once(&path, Duration::from_secs(3600), &cursors, &seen).await;
    assert!(
        events.is_empty(),
        "a missing path must emit nothing, got {events:?}"
    );
    assert!(
        !cursors.lock().await.contains_key(&path),
        "a missing path must never be tracked"
    );
}

#[tokio::test]
async fn walk_jsonl_rereads_from_zero_when_known_file_truncated_below_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("resync.jsonl");
    tokio::fs::write(&path, "{\"type\":\"tool_use\"}\n")
        .await
        .unwrap();
    let file_len = tokio::fs::metadata(&path).await.unwrap().len();
    assert!(
        file_len < 999,
        "fixture: the file must be shorter than the seeded cursor"
    );

    // `seen` is pre-claimed so this takes the normal-walk truncation arm (the
    // first-sight gate is skipped for a known file).
    let cursors = Arc::new(Mutex::new(HashMap::from([(path.clone(), 999u64)])));
    let claimed = Sight::Claimed(Registration {
        start: first_sight_start(&path, "test", default_id_from_path, "/repo".into(), None),
        folder_unconfirmed: false,
        label: None,
        meta_read: false,
    });
    let seen = Arc::new(Mutex::new(HashMap::from([(path.clone(), claimed)])));

    let events = walk_once_with(
        &path,
        Duration::from_secs(3600),
        t_decode_lifecycle,
        &cursors,
        &seen,
    )
    .await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::ToolUseStart { .. })),
        "the rewritten line must be decoded this pass, got {events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(file_len),
        "the re-read advances the cursor to EOF"
    );
}

#[tokio::test]
async fn an_unterminated_last_record_is_held_back_by_the_watcher() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("held-back.jsonl");
    let body = task_dispatch_line("tu_done") + task_dispatch_line("tu_pending").trim_end();
    tokio::fs::write(&path, &body).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let watched = walk_once_with(
        &path,
        Duration::from_secs(3600),
        crate::source::omp::decode_omp_line,
        &cursors,
        &seen,
    )
    .await;
    assert_eq!(task_start_tuids(&watched), ["tu_done"]);
}

#[tokio::test]
async fn a_line_the_walker_skips_costs_only_itself() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("skipped.jsonl");
    let body = b"not json\n\xff\xfe\n{\"type\":\"tool_use\",\"cwd\":\"/r\"}\n";
    tokio::fs::write(&path, body).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_once_with(
        &path,
        Duration::from_secs(3600),
        t_decode_lifecycle,
        &cursors,
        &seen,
    )
    .await;
    let expected = AgentId::from_parts("test", &default_id_from_path(&path));
    assert!(
        events.iter().any(|(_, e)| matches!(
            e,
            AgentEvent::SessionStart { agent_id, .. } if *agent_id == expected
        )),
        "first sight still registers, got {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::ToolUseStart { .. })),
        "the line after the skipped ones still decodes, got {events:?}"
    );
    assert_eq!(
        cursors.lock().await.get(&path).copied(),
        Some(body.len() as u64),
        "the cursor advances to EOF past the skipped lines"
    );
}

fn oversized_body_bytes(tail_chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut full = oversized_body(&[]).into_bytes();
    for c in tail_chunks {
        full.extend_from_slice(c);
    }
    full
}

#[tokio::test]
async fn task_scan_skips_empty_and_non_utf8_lines_and_still_seeds_a_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deleg-garbage.jsonl");
    let full = oversized_body_bytes(&[
        b"\n".to_vec(),
        b"\xff\xfe garbage \xff\n".to_vec(),
        task_dispatch_line("tu_x").into_bytes(),
    ]);
    tokio::fs::write(&path, &full).await.unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));

    let events = walk_omp(&path, Duration::from_secs(3600), &cursors, &seen).await;
    assert_eq!(
        task_start_tuids(&events),
        vec!["tu_x".to_string()],
        "the garbage lines must be skipped and the valid dispatch still seed, got {events:?}"
    );
}

#[tokio::test]
async fn deleted_gated_file_walk_evicts_its_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gone.jsonl");
    let (cursors, seen) = gated_fixture(&path, "{\"type\":\"assistant\"}\n").await;
    assert!(cursors.lock().await.contains_key(&path));

    tokio::fs::remove_file(&path).await.unwrap();
    let events = walk_once(&path, Duration::from_secs(60), &cursors, &seen).await;
    assert!(
        events.is_empty(),
        "a deleted path emits nothing: {events:?}"
    );
    assert!(
        !cursors.lock().await.contains_key(&path),
        "the cursor entry of a deleted file must be evicted"
    );
}

#[tokio::test]
async fn deleted_registered_file_walk_evicts_cursor_and_claim() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gone-live.jsonl");
    tokio::fs::write(&path, "{\"type\":\"assistant\",\"cwd\":\"/r\"}\n")
        .await
        .unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let events = walk_once(&path, Duration::from_secs(60), &cursors, &seen).await;
    assert!(
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
        "fixture must register first, got {events:?}"
    );

    tokio::fs::remove_file(&path).await.unwrap();
    walk_once(&path, Duration::from_secs(60), &cursors, &seen).await;
    assert!(!cursors.lock().await.contains_key(&path));
    assert!(
        !seen.lock().await.contains_key(&path),
        "the first-sight claim of a deleted file must be evicted"
    );
}

#[tokio::test]
async fn revouch_pass_prunes_deleted_files_from_cursors() {
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("deleted.jsonl");
    let cursors: Arc<Mutex<HashMap<PathBuf, u64>>> = Arc::new(Mutex::new(HashMap::new()));
    cursors.lock().await.insert(gone.clone(), 42);
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let live: Arc<Mutex<HashSet<String>>> = Arc::new(Mutex::new(
        std::iter::once("someone-alive".to_string()).collect(),
    ));
    let (tx, _rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
    let source: Arc<str> = Arc::from("test");
    let decoders = t_decoders();
    let ctx = WatchCtx {
        source: &source,
        cursors: &cursors,
        seen: &seen,
        tx: &tx,
        window: Duration::from_secs(60),
        live: &live,
        follower: None,
    };
    revouch_gated_files(decoders, &ctx).await;
    assert!(
        !cursors.lock().await.contains_key(&gone),
        "a NotFound re-vouch candidate must be pruned from cursors"
    );
}

/// Property tests for the #223 probe ladder under INTERLEAVED rungs. The
/// properties are deliberately WEAKER than the implementation: a model that
/// mirrors the algorithm reproduces its bugs and passes with them.
mod ladder_props {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashSet;

    const IDS: [&str; 3] = ["s0", "s1", "s2"];
    const PIDS: [i32; 3] = [11, 22, 33];
    const SPAN: Duration = Duration::from_secs(60);

    fn snap_of(live: &[(usize, usize)]) -> ProbeSnapshot {
        let mut s = ProbeSnapshot::default();
        for (id, pid) in live {
            s.bind_pid(IDS[*id].to_string(), PIDS[*pid]);
        }
        s
    }

    #[derive(Debug, Clone)]
    enum Op {
        Fold {
            live: Vec<(usize, usize)>,
            advance_ms: u64,
        },
        PidDied(usize),
    }

    fn arb_live() -> impl Strategy<Value = Vec<(usize, usize)>> {
        proptest::collection::vec((0usize..3, 0usize..3), 0..4)
    }

    fn arb_ops() -> impl Strategy<Value = Vec<Op>> {
        // Deltas straddle the confirm boundary on BOTH sides, so a window can
        // open, age partway, and cross `min_span` mid-sequence.
        let advance = prop_oneof![Just(0u64), Just(30_000), Just(60_000), Just(120_000)];
        let fold =
            (arb_live(), advance).prop_map(|(live, advance_ms)| Op::Fold { live, advance_ms });
        let died = (0usize..3).prop_map(Op::PidDied);
        proptest::collection::vec(prop_oneof![3 => fold, 1 => died], 1..14)
    }

    proptest! {
        #[test]
        fn no_exit_is_confirmed_while_the_clock_stands_still(
            snaps in proptest::collection::vec(arb_live(), 1..14)
        ) {
            let mut ladder = ProbeLadder::new(SPAN);
            let t = Instant::now();
            for live in &snaps {
                let out = ladder.fold(&snap_of(live), t);
                prop_assert!(
                    out.exits.is_empty(),
                    "confirmed {:?} with zero elapsed time", out.exits
                );
            }
        }

        #[test]
        fn a_continuously_vouched_id_never_exits(
            others in proptest::collection::vec(arb_live(), 1..14)
        ) {
            let mut ladder = ProbeLadder::new(SPAN);
            let mut now = Instant::now();
            for (i, extra) in others.iter().enumerate() {
                now += SPAN * (i as u32 % 3 + 1);
                let mut live = vec![(0usize, 0usize)];
                live.extend(extra.iter().copied());
                let out = ladder.fold(&snap_of(&live), now);
                prop_assert!(
                    !out.exits.iter().any(|id| id == IDS[0]),
                    "a continuously vouched id was confirmed dead: {:?}", out.exits
                );
            }
        }

        #[test]
        fn no_id_exits_twice_without_a_re_vouch(ops in arb_ops()) {
            let mut ladder = ProbeLadder::new(SPAN);
            let mut now = Instant::now();
            let mut dead: HashSet<String> = HashSet::new();
            for op in &ops {
                match op {
                    Op::Fold { live, advance_ms } => {
                        now += Duration::from_millis(*advance_ms);
                        let snap = snap_of(live);
                        for id in snap.ids() {
                            dead.remove(id);
                        }
                        for id in ladder.fold(&snap, now).exits {
                            prop_assert!(
                                dead.insert(id.clone()),
                                "{id} exited twice without a re-vouch"
                            );
                        }
                    }
                    Op::PidDied(p) => {
                        for id in ladder.pid_died(PIDS[*p]) {
                            prop_assert!(
                                dead.insert(id.clone()),
                                "{id} exited twice without a re-vouch"
                            );
                        }
                    }
                }
            }
        }

        #[test]
        fn a_pid_death_never_ends_an_id_another_holder_keeps(ops in arb_ops()) {
            let mut ladder = ProbeLadder::new(SPAN);
            let mut now = Instant::now();
            // id → the pids its latest vouch named that have not died since.
            let mut holders: HashMap<String, HashSet<i32>> = HashMap::new();
            for op in &ops {
                match op {
                    Op::Fold { live, advance_ms } => {
                        now += Duration::from_millis(*advance_ms);
                        let snap = snap_of(live);
                        for id in snap.ids() {
                            holders.insert(id.clone(), snap.pids(id).into_iter().collect());
                        }
                        for id in ladder.fold(&snap, now).exits {
                            holders.remove(&id);
                        }
                    }
                    Op::PidDied(p) => {
                        let pid = PIDS[*p];
                        for id in ladder.pid_died(pid) {
                            let others: Vec<i32> = holders
                                .get(&id)
                                .into_iter()
                                .flatten()
                                .copied()
                                .filter(|&other| other != pid)
                                .collect();
                            prop_assert!(others.is_empty(), "{id} ended while {others:?} held it");
                        }
                        for pids in holders.values_mut() {
                            pids.remove(&pid);
                        }
                    }
                }
            }
        }
    }
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{nanos}-{:p}", &nanos)
}

/// Pins that `id_for` derives from `id_path(path)` rather than the raw path.
///
/// This arm CANNOT fail on Unix — the fold is identity there, so a
/// pass-through `id_for` returns the same string. It pins the shape; the
/// discriminating assertion is the `cfg(windows)` twin below, which runs in the
/// `windows-test` job (the same split as
/// `detect_parent_id_handles_backslash_paths`).
#[test]
fn folded_deriver_applies_the_id_path_fold() {
    fn echo(p: &std::path::Path) -> String {
        p.to_string_lossy().into_owned()
    }
    let d = super::folded::FoldedDeriver::new(echo);
    for raw in [
        "/Users/me/.claude/projects/repo/abc.jsonl",
        r"C:\Users\Me\.claude\Projects\Repo\ABC.jsonl",
    ] {
        assert_eq!(
            d.id_for(std::path::Path::new(raw)),
            crate::id::normalize_path_key(raw),
            "id_for must derive from the FOLDED path, not the raw one"
        );
    }
}

/// The discriminating half: on Windows the fold is not identity, so a
/// pass-through `id_for` would return the raw backslash/mixed-case form. Mirrors
/// `detect_parent_id_handles_backslash_paths`.
#[cfg(windows)]
#[test]
fn folded_deriver_folds_separators_and_case_on_windows() {
    fn echo(p: &std::path::Path) -> String {
        p.to_string_lossy().into_owned()
    }
    let d = super::folded::FoldedDeriver::new(echo);
    let id = d.id_for(std::path::Path::new(r"C:\Users\Me\Repo\ABC.jsonl"));
    assert!(
        !id.contains('\\') && id == id.to_lowercase(),
        "the Windows fold must normalize separators AND case, got {id:?}"
    );
}

#[derive(Debug, Clone, PartialEq)]
enum WatchCall {
    Watch(PathBuf, RecursiveMode),
    Refused(PathBuf),
    /// The watcher dropped, which ends its watch.
    Unwatch(PathBuf),
}

type WatchHook = Box<dyn FnOnce(&Path) + Send>;

/// A recording [`notify::Watcher`] factory. Its first `failures` watches fail,
/// each removing the watched dir first when `remove_on_fail`; a `refuse`d path
/// always fails; `on_watch` runs once, inside the first watch.
#[derive(Clone, Default)]
struct FakeWatcher {
    calls: Arc<std::sync::Mutex<Vec<WatchCall>>>,
    failures: Arc<std::sync::Mutex<usize>>,
    remove_on_fail: bool,
    refuse: Option<PathBuf>,
    on_watch: Arc<std::sync::Mutex<Option<WatchHook>>>,
}

impl FakeWatcher {
    fn calls(&self) -> Vec<WatchCall> {
        self.calls.lock().unwrap().clone()
    }

    fn attempts(&self, path: &Path) -> usize {
        self.calls()
            .iter()
            .filter(|c| matches!(c, WatchCall::Watch(p, _) | WatchCall::Refused(p) if p == path))
            .count()
    }

    /// The paths watched now.
    fn live(&self) -> Vec<PathBuf> {
        let mut live = Vec::new();
        for call in self.calls() {
            match call {
                WatchCall::Watch(path, _) => live.push(path),
                WatchCall::Unwatch(path) => {
                    let at = live.iter().position(|p| *p == path).unwrap();
                    live.remove(at);
                }
                WatchCall::Refused(_) => {}
            }
        }
        live
    }

    fn builder(&self) -> root_watch::BuildWatcher {
        let shared = self.shared_builder();
        Box::new(move || shared(Path::new("")))
    }

    fn shared_builder(&self) -> root_watch::BuildShared {
        let fake = self.clone();
        Box::new(move |_root: &Path| {
            Ok(Box::new(FakeInstance {
                fake: fake.clone(),
                watched: Vec::new(),
            }))
        })
    }
}

struct FakeInstance {
    fake: FakeWatcher,
    watched: Vec<PathBuf>,
}

impl Drop for FakeInstance {
    fn drop(&mut self) {
        let mut calls = self.fake.calls.lock().unwrap();
        calls.extend(self.watched.drain(..).map(WatchCall::Unwatch));
    }
}

impl notify::Watcher for FakeInstance {
    fn new<F: notify::EventHandler>(_: F, _: notify::Config) -> notify::Result<Self> {
        Ok(Self {
            fake: FakeWatcher::default(),
            watched: Vec::new(),
        })
    }

    fn watch(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
        if let Some(hook) = self.fake.on_watch.lock().unwrap().take() {
            hook(path);
        }
        let failing = {
            let mut failures = self.fake.failures.lock().unwrap();
            let failing = *failures > 0;
            *failures = failures.saturating_sub(1);
            failing
        };
        if failing || self.fake.refuse.as_deref() == Some(path) {
            if failing && self.fake.remove_on_fail {
                std::fs::remove_dir(path).unwrap();
            }
            let mut calls = self.fake.calls.lock().unwrap();
            calls.push(WatchCall::Refused(path.to_path_buf()));
            return Err(notify::Error::generic("fake watch failure"));
        }
        let mut calls = self.fake.calls.lock().unwrap();
        calls.push(WatchCall::Watch(path.to_path_buf(), mode));
        self.watched.push(path.to_path_buf());
        Ok(())
    }

    fn unwatch(&mut self, _: &Path) -> notify::Result<()> {
        unreachable!("a RootWatch drops a watcher rather than unwatching")
    }

    fn kind() -> notify::WatcherKind {
        notify::WatcherKind::NullWatcher
    }
}

/// A [`RootWatch`] on split fakes: `root_watcher` for the root, a fresh one
/// for the anchor.
fn fake_root_watch(
    root: &Path,
    root_watcher: &FakeWatcher,
) -> (RootWatch, FakeWatcher, tokio::sync::mpsc::Receiver<()>) {
    fake_root_watch_with(root, root_watcher, FakeWatcher::default())
}

fn fake_root_watch_with(
    root: &Path,
    root_watcher: &FakeWatcher,
    anchor: FakeWatcher,
) -> (RootWatch, FakeWatcher, tokio::sync::mpsc::Receiver<()>) {
    let (nudge, nudges) = Nudge::channel();
    let backend = root_watch::Backend::Split {
        root: root_watcher.builder(),
        anchor: anchor.builder(),
    };
    let watch =
        RootWatch::with_backend(root.to_path_buf(), RecursiveMode::Recursive, backend, nudge);
    (watch, anchor, nudges)
}

#[tokio::test]
async fn root_watch_follows_the_root_through_appearance_and_removal() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = a.join("b");
    let root = b.join("root");
    std::fs::create_dir(&a).unwrap();
    let root_fake = FakeWatcher::default();
    let (mut watch, anchor, _nudges) = fake_root_watch(&root, &root_fake);

    assert_eq!(
        watch.reconcile(Wake::Poll).await.unwrap(),
        Reconciled::Unchanged
    );
    assert_eq!(
        anchor.live(),
        vec![a.clone()],
        "an absent chain anchors at its deepest existing ancestor"
    );
    assert!(root_fake.live().is_empty());

    std::fs::create_dir_all(&root).unwrap();
    assert_eq!(
        watch.reconcile(Wake::Nudge).await.unwrap(),
        Reconciled::Attached
    );
    assert_eq!(
        anchor.live(),
        vec![b.clone()],
        "the chain appearing moves the anchor onto the root's parent"
    );
    assert_eq!(root_fake.live(), vec![root.clone()]);
    let calls = root_fake.calls().len() + anchor.calls().len();
    assert_eq!(
        watch.reconcile(Wake::Nudge).await.unwrap(),
        Reconciled::Unchanged
    );
    assert_eq!(root_fake.calls().len() + anchor.calls().len(), calls);

    std::fs::remove_dir(&root).unwrap();
    assert_eq!(
        watch.reconcile(Wake::Nudge).await.unwrap(),
        Reconciled::Detached
    );
    assert!(root_fake.live().is_empty(), "a removed root is detached");
    assert_eq!(
        anchor.live(),
        vec![b.clone()],
        "its parent stays the anchor"
    );

    std::fs::remove_dir(&b).unwrap();
    watch.reconcile(Wake::Nudge).await.unwrap();
    assert_eq!(
        anchor.live(),
        vec![a.clone()],
        "a removed anchor re-anchors one level up"
    );
}

/// inotify and Windows drop the watch of a deleted directory, so one deleted
/// and recreated between two reconciles must be watched afresh.
#[tokio::test]
async fn root_watch_reattaches_a_replaced_root_and_anchor() {
    let dir = tempfile::tempdir().unwrap();
    let parent = dir.path().join("parent");
    let root = parent.join("root");
    std::fs::create_dir_all(&root).unwrap();
    let root_fake = FakeWatcher::default();
    let (mut watch, anchor, _nudges) = fake_root_watch(&root, &root_fake);
    assert_eq!(
        watch.reconcile(Wake::Poll).await.unwrap(),
        Reconciled::Attached
    );

    std::fs::remove_dir(&root).unwrap();
    std::fs::create_dir(&root).unwrap();
    assert_eq!(
        watch.reconcile(Wake::Nudge).await.unwrap(),
        Reconciled::Attached
    );
    assert_eq!(
        root_fake.attempts(&root),
        2,
        "the recreated root is watched afresh"
    );
    assert_eq!(root_fake.live(), vec![root.clone()]);

    let anchored = anchor.attempts(&parent);
    std::fs::remove_dir_all(&parent).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    assert_eq!(
        watch.reconcile(Wake::Nudge).await.unwrap(),
        Reconciled::Attached
    );
    assert!(
        anchor.attempts(&parent) > anchored,
        "a recreated anchor is watched afresh"
    );
    assert_eq!(anchor.live(), vec![parent.clone()]);
}

/// A directory created while the anchor moves is under no watch yet, so the
/// reconcile re-reads until the anchor stays put.
#[tokio::test]
async fn root_watch_reanchors_past_a_dir_created_while_it_moved() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a");
    let b = a.join("b");
    std::fs::create_dir(&a).unwrap();
    let anchor = FakeWatcher::default();
    let mkdir = b.clone();
    *anchor.on_watch.lock().unwrap() = Some(Box::new(move |_| {
        std::fs::create_dir(&mkdir).unwrap();
    }));
    let (mut watch, anchor, _nudges) =
        fake_root_watch_with(&b.join("root"), &FakeWatcher::default(), anchor);
    watch.reconcile(Wake::Poll).await.unwrap();
    assert_eq!(anchor.live(), vec![b]);
}

#[tokio::test]
async fn root_watch_warns_a_failed_attach_once_and_retries_it_on_the_poll() {
    let (logs, _guard) = crate::test_capture::capture_warns();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let root_fake = FakeWatcher::default();
    *root_fake.failures.lock().unwrap() = 3;
    let (mut watch, _anchor, _nudges) = fake_root_watch(&root, &root_fake);

    assert!(
        watch.reconcile(Wake::Poll).await.is_err(),
        "a boot attach failure is the caller's"
    );
    for wake in [Wake::Poll, Wake::Nudge, Wake::Poll] {
        assert_eq!(watch.reconcile_logged(wake).await, Reconciled::Unchanged);
    }
    assert_eq!(
        root_fake.attempts(&root),
        3,
        "a nudge leaves the failed directory to the poll"
    );
    assert_eq!(
        watch.reconcile_logged(Wake::Poll).await,
        Reconciled::Attached
    );
    assert_eq!(
        logs.contents()
            .matches("watch root could not be attached")
            .count(),
        1,
        "a persistent failure warns once: {}",
        logs.contents()
    );
}

#[tokio::test]
async fn root_watch_keeps_the_root_when_its_anchor_cannot_be_watched() {
    let (logs, _guard) = crate::test_capture::capture_warns();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let anchor = FakeWatcher {
        refuse: Some(dir.path().to_path_buf()),
        ..FakeWatcher::default()
    };
    let root_fake = FakeWatcher::default();
    let (mut watch, anchor, _nudges) = fake_root_watch_with(&root, &root_fake, anchor);
    assert_eq!(
        watch.reconcile(Wake::Poll).await.unwrap(),
        Reconciled::Attached,
        "an anchor failure never fails the boot attach"
    );
    assert_eq!(root_fake.live(), vec![root.clone()]);
    assert_eq!(
        watch.reconcile_logged(Wake::Nudge).await,
        Reconciled::Unchanged
    );
    assert_eq!(anchor.attempts(dir.path()), 1, "only the poll retries it");
    watch.reconcile_logged(Wake::Poll).await;
    assert_eq!(anchor.attempts(dir.path()), 2);
    assert_eq!(
        logs.contents()
            .matches("watch anchor could not be attached")
            .count(),
        1,
        "a persistent failure warns once: {}",
        logs.contents()
    );
}

/// A shared watcher hosts both watches, the root's first.
#[tokio::test]
async fn root_watch_shares_one_watcher_root_first() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let fake = FakeWatcher::default();
    let (nudge, _nudges) = Nudge::channel();
    let backend = root_watch::Backend::Shared(fake.shared_builder());
    let mut watch = RootWatch::with_backend(root.clone(), RecursiveMode::Recursive, backend, nudge);
    assert_eq!(
        watch.reconcile(Wake::Poll).await.unwrap(),
        Reconciled::Attached
    );
    assert_eq!(
        fake.calls(),
        vec![
            WatchCall::Watch(root.clone(), RecursiveMode::Recursive),
            WatchCall::Watch(dir.path().to_path_buf(), RecursiveMode::NonRecursive),
        ]
    );
}

#[test]
fn routed_events_reach_the_root_only_from_inside_it() {
    use notify::EventHandler;
    use notify::event::{CreateKind, DataChange, ModifyKind, RenameMode};
    let root = PathBuf::from("/home/u/.claude/projects");
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (nudge, mut nudges) = Nudge::channel();
    let mut routed = root_watch::Routed {
        root: root.clone(),
        root_events: {
            let seen = seen.clone();
            move |res: notify::Result<notify::Event>| seen.lock().unwrap().push(res.unwrap().paths)
        },
        nudge,
    };
    let mut send = |kind, paths: &[&str]| {
        let mut event = notify::Event::new(kind);
        event.paths = paths.iter().map(PathBuf::from).collect();
        routed.handle_event(Ok(event));
        let nudged = nudges.try_recv().is_ok();
        (std::mem::take(&mut *seen.lock().unwrap()), nudged)
    };
    let inside = "/home/u/.claude/projects/p/s.jsonl";
    let beside = "/home/u/.claude/history.jsonl";
    let data = notify::EventKind::Modify(ModifyKind::Data(DataChange::Any));
    let create = notify::EventKind::Create(CreateKind::Any);
    assert_eq!(
        send(data, &[inside]),
        (vec![vec![PathBuf::from(inside)]], false)
    );
    assert_eq!(
        send(data, &[beside]),
        (vec![], false),
        "a file beside the root is no transcript"
    );
    assert_eq!(
        send(create, &["/home/u/.claude/projects"]),
        (vec![], true),
        "the root itself nudges"
    );
    assert_eq!(
        send(
            notify::EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            &[beside, inside]
        ),
        (vec![vec![PathBuf::from(inside)]], true)
    );
}

/// A lost-events notice reaches both watches whatever paths it names: an
/// inotify overflow names none, and one path doesn't clear the other watch
/// (notify's `docs/UPGRADING_V8_TO_V9.md:358-361` at `notify-9.0.0`).
#[test]
fn routed_lost_events_reach_the_root_and_nudge() {
    use notify::EventHandler;
    use notify::event::Flag;
    let lost = Arc::new(std::sync::Mutex::new(0));
    let (nudge, mut nudges) = Nudge::channel();
    let mut routed = root_watch::Routed {
        root: PathBuf::from("/home/u/.claude/projects"),
        root_events: {
            let lost = lost.clone();
            move |res: notify::Result<notify::Event>| match res {
                Ok(event) if !event.need_rescan() => {}
                _ => *lost.lock().unwrap() += 1,
            }
        },
        nudge,
    };
    let rescan = notify::Event::new(notify::EventKind::Other).set_flag(Flag::Rescan);
    for notice in [
        Ok(rescan.clone()),
        Ok(rescan.add_path(PathBuf::from("/home/u/.claude"))),
        Err(notify::Error::generic("lost events")),
    ] {
        routed.handle_event(notice);
        assert!(nudges.try_recv().is_ok(), "the anchor's side re-reads");
    }
    assert_eq!(*lost.lock().unwrap(), 3, "the root's side rescans");
}

#[test]
fn root_events_rescan_wherever_events_may_have_been_lost() {
    use notify::EventHandler;
    use notify::event::{DataChange, Flag, ModifyKind};
    let (paths, mut walks) = tokio::sync::mpsc::channel(1);
    let (rescan, mut rescans) = Nudge::channel();
    let mut events = RootEvents {
        paths,
        rescan,
        health: FailureLatch::default(),
        backpressure: FailureLatch::default(),
    };
    let written = PathBuf::from("/r/p/s.jsonl");
    let write = notify::EventKind::Modify(ModifyKind::Data(DataChange::Any));
    let wrote = |path: &str| Ok(notify::Event::new(write).add_path(PathBuf::from(path)));
    events.handle_event(wrote("/r/p/s.jsonl"));
    assert_eq!(walks.try_recv(), Ok(written));
    assert!(
        rescans.try_recv().is_err(),
        "a delivered write loses nothing"
    );
    // FSEvents names the directory whose events it dropped (notify 9.0.0
    // `fsevent.rs:1089-1104`).
    let rescan = notify::Event::new(notify::EventKind::Other).set_flag(Flag::Rescan);
    events.handle_event(Ok(rescan.add_path(PathBuf::from("/r/p"))));
    assert!(rescans.try_recv().is_ok(), "a rescan rescans");
    events.handle_event(Err(notify::Error::generic("a subtree went unwatched")));
    assert!(rescans.try_recv().is_ok(), "an error may hide lost events");
    events.handle_event(wrote("/r/p/s.jsonl"));
    events.handle_event(wrote("/r/p/t.jsonl"));
    assert!(
        rescans.try_recv().is_ok(),
        "a write the full channel drops is lost"
    );
}

#[tokio::test]
async fn root_watch_treats_a_root_removed_mid_attach_as_absent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("root");
    std::fs::create_dir(&root).unwrap();
    let root_fake = FakeWatcher {
        remove_on_fail: true,
        ..FakeWatcher::default()
    };
    *root_fake.failures.lock().unwrap() = 1;
    let (mut watch, _anchor, _nudges) = fake_root_watch(&root, &root_fake);
    assert_eq!(
        watch.reconcile(Wake::Poll).await.unwrap(),
        Reconciled::Unchanged
    );
    std::fs::create_dir(&root).unwrap();
    assert_eq!(
        watch.reconcile(Wake::Nudge).await.unwrap(),
        Reconciled::Attached,
        "the race left nothing to wait out"
    );
}

#[tokio::test]
async fn root_watch_never_anchors_a_filesystem_root() {
    let dir = tempfile::tempdir().unwrap();
    let top = dir.path().ancestors().last().unwrap();
    let root = top.join("pixtuoid-no-such-dir-7f3a").join("root");
    let root_fake = FakeWatcher::default();
    let (mut watch, anchor, _nudges) = fake_root_watch(&root, &root_fake);
    assert_eq!(
        watch.reconcile(Wake::Poll).await.unwrap(),
        Reconciled::Unchanged
    );
    assert!(anchor.calls().is_empty(), "anchored at {top:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn root_watch_fails_on_a_root_it_cannot_read() {
    let dir = tempfile::tempdir().unwrap();
    // A link to itself fails every user's stat; a mode never fails root's.
    let looped = dir.path().join("looped");
    std::os::unix::fs::symlink(&looped, &looped).unwrap();
    let root_fake = FakeWatcher::default();
    let (mut watch, _anchor, _nudges) = fake_root_watch(&looped.join("root"), &root_fake);
    let result = watch.reconcile(Wake::Poll).await;
    assert!(result.is_err(), "only NotFound reads as absent (#157)");
}

/// [`root_watch::watch_config`] admits no access event, so [`Nudge`] needn't
/// filter one.
#[test]
fn watch_config_admits_no_access_event() {
    assert!(
        !root_watch::watch_config()
            .event_kinds()
            .intersects(notify::EventKindMask::ALL_ACCESS)
    );
}

#[test]
fn nudge_wakes_only_on_a_change_to_which_directories_exist() {
    use notify::event::{CreateKind, DataChange, MetadataKind, ModifyKind, RemoveKind, RenameMode};
    let (nudge, mut nudges) = Nudge::channel();
    let woke = |kind: notify::EventKind, nudges: &mut tokio::sync::mpsc::Receiver<()>| {
        nudge.on_event(&Ok(notify::Event::new(kind)));
        nudges.try_recv().is_ok()
    };
    for quiet in [
        notify::EventKind::Modify(ModifyKind::Data(DataChange::Any)),
        notify::EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
        notify::EventKind::Modify(ModifyKind::Any),
    ] {
        assert!(!woke(quiet, &mut nudges), "{quiet:?} nudged");
    }
    for structural in [
        notify::EventKind::Create(CreateKind::Any),
        notify::EventKind::Remove(RemoveKind::Any),
        notify::EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
        notify::EventKind::Any,
        notify::EventKind::Other,
    ] {
        assert!(
            woke(structural, &mut nudges),
            "{structural:?} did not nudge"
        );
    }
    nudge.on_event(&Err(notify::Error::generic("lost events")));
    assert!(nudges.try_recv().is_ok(), "an error may hide a lost event");
    let rescan = notify::Event::new(notify::EventKind::Modify(ModifyKind::Data(DataChange::Any)))
        .set_flag(notify::event::Flag::Rescan);
    nudge.on_event(&Ok(rescan));
    assert!(
        nudges.try_recv().is_ok(),
        "a rescan nudges whatever its kind"
    );
}

#[cfg(target_os = "macos")]
mod follow {
    use super::*;

    fn follower() -> Follower {
        Follower::spawn(|_: notify::Result<notify::Event>| {}).unwrap()
    }

    /// A walk with the follower follows a first sight it admits, before the
    /// early return an empty file takes.
    #[tokio::test]
    async fn an_admitted_first_sight_is_followed_and_a_gated_one_is_not() {
        let follower = follower();
        let dir = tempfile::tempdir().unwrap();
        let fresh = dir.path().join("fresh.jsonl");
        std::fs::File::create(&fresh).unwrap();
        let old = dir.path().join("old.jsonl");
        std::fs::write(&old, "{}\n").unwrap();
        backdate_one_hour(&old);
        let (tx, _rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
        let source: Arc<str> = Arc::from("test");
        let cursors = Arc::new(Mutex::new(HashMap::new()));
        let seen = Arc::new(Mutex::new(HashMap::new()));
        let live = Arc::new(Mutex::new(HashSet::new()));
        let ctx = WatchCtx {
            source: &source,
            cursors: &cursors,
            seen: &seen,
            tx: &tx,
            window: Duration::from_secs(60),
            live: &live,
            follower: Some(&follower),
        };
        walk_jsonl(&fresh, t_decoders(), &ctx, false).await;
        walk_jsonl(&old, t_decoders(), &ctx, false).await;
        assert!(
            follower.follows(&fresh),
            "the admitted empty file is followed"
        );
        assert!(!follower.follows(&old), "the gated file is not");
    }

    /// Admitted and followed by an event-driven walk, an empty transcript's
    /// first line may land between the walk's stat and the knote: no note
    /// carries it, so the walk itself must read it.
    #[tokio::test]
    async fn a_write_that_beats_the_knote_is_read_by_the_walk_that_follows() {
        let follower = follower();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fresh.jsonl");
        std::fs::File::create(&path).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
        let source: Arc<str> = Arc::from("test");
        let cursors = Arc::new(Mutex::new(HashMap::new()));
        let seen = Arc::new(Mutex::new(HashMap::new()));
        let live = Arc::new(Mutex::new(HashSet::new()));
        let ctx = WatchCtx {
            source: &source,
            cursors: &cursors,
            seen: &seen,
            tx: &tx,
            window: Duration::from_secs(60),
            live: &live,
            follower: Some(&follower),
        };
        // `probe_admits` takes `live` after the walk's stat and before its
        // follow, so holding it parks the walk in that window.
        let parked = live.lock().await;
        let first_line = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .unwrap()
                .write_all(b"{}\n")
                .unwrap();
            drop(parked);
        };
        tokio::join!(walk_jsonl(&path, t_decoders(), &ctx, false), first_line);
        assert!(follower.follows(&path));
        assert!(
            drain_events(&mut rx)
                .iter()
                .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
            "the first line was left for a note that never comes"
        );
    }

    /// The same race on a head its filter cannot judge yet.
    #[tokio::test]
    async fn a_header_that_beats_an_undecided_files_knote_is_read_too() {
        static PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        // The writer's header lands as the walk judges the empty file.
        fn head(bytes: &[u8]) -> HeadVerdict {
            if bytes.is_empty() {
                std::fs::write(PATH.get().unwrap(), b"{}\n").unwrap();
                HeadVerdict::Undecided
            } else {
                HeadVerdict::Admits
            }
        }
        let follower = follower();
        let dir = tempfile::tempdir().unwrap();
        let path = PATH.get_or_init(|| dir.path().join("fresh.jsonl"));
        std::fs::File::create(path).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
        let source: Arc<str> = Arc::from("test");
        let cursors = Arc::new(Mutex::new(HashMap::new()));
        let seen = Arc::new(Mutex::new(HashMap::new()));
        let live = Arc::new(Mutex::new(HashSet::new()));
        let ctx = WatchCtx {
            source: &source,
            cursors: &cursors,
            seen: &seen,
            tx: &tx,
            window: Duration::from_secs(60),
            live: &live,
            follower: Some(&follower),
        };
        let decoders = SourceDecoders {
            head_filter: Some(head),
            ..t_decoders()
        };
        walk_jsonl(path, decoders, &ctx, false).await;
        assert!(follower.follows(path));
        assert!(
            drain_events(&mut rx)
                .iter()
                .any(|(_, e)| matches!(e, AgentEvent::SessionStart { .. })),
            "the header was left for a note that never comes"
        );
    }

    /// A scan admits every transcript in the initial window; following them
    /// all would hold an fd for each.
    #[tokio::test]
    async fn a_scan_admits_a_fresh_transcript_without_following_it() {
        let follower = follower();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fresh.jsonl");
        std::fs::write(&path, "{}\n").unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
        let source: Arc<str> = Arc::from("test");
        let cursors = Arc::new(Mutex::new(HashMap::new()));
        let seen = Arc::new(Mutex::new(HashMap::new()));
        let live = Arc::new(Mutex::new(HashSet::new()));
        let ctx = WatchCtx {
            source: &source,
            cursors: &cursors,
            seen: &seen,
            tx: &tx,
            window: Duration::from_secs(60),
            live: &live,
            follower: Some(&follower),
        };
        scan_root(dir.path(), t_decoders(), &ctx, &mut RootRead::default()).await;
        assert!(matches!(
            seen.lock().await.get(&path),
            Some(Sight::Claimed(_))
        ));
        assert!(!follower.follows(&path));
    }

    fn vouch_child(_root: &Path) -> Option<ProbeSnapshot> {
        Some(snap(&[("child", 1)]))
    }

    /// An ended transcript a live writer holds is a resume, which may write no
    /// start (omp's, `each_life`); the pass follows it on the probe's word.
    #[tokio::test]
    async fn a_pass_follows_an_ended_transcript_a_live_writer_holds() {
        let follower = follower();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("child.jsonl");
        std::fs::write(&path, "{}\n").unwrap();
        let watcher = JsonlWatcher::new(dir.path().to_path_buf(), "codex".into())
            .expect("a transcript source")
            .with_root_probe(vouch_child);
        let decoders = SourceDecoders {
            id_derive: super::folded::FoldedDeriver::new(stem_id),
            ..t_decoders()
        };
        let (tx, _rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(32);
        let source: Arc<str> = Arc::from("test");
        let cursors = Arc::new(Mutex::new(HashMap::from([(path.clone(), 3)])));
        let seen = Arc::new(Mutex::new(HashMap::from([(
            path.clone(),
            Sight::ended(None, None),
        )])));
        let live = Arc::new(Mutex::new(HashSet::new()));
        let ctx = WatchCtx {
            source: &source,
            cursors: &cursors,
            seen: &seen,
            tx: &tx,
            window: Duration::from_secs(60),
            live: &live,
            follower: Some(&follower),
        };
        let mut scan_state = ScanState::new(Duration::from_secs(60));
        watcher
            .run_scan_pass(&ctx, &mut scan_state, None, decoders)
            .await;
        assert!(follower.follows(&path));
    }
}

/// What a read tells the reducer about replay, [`AgentEvent::Backlog`].
mod backlog {
    use super::*;

    const WINDOW: Duration = Duration::from_secs(60);
    const USAGE: &str = "{\"type\":\"usage\",\"cwd\":\"/repo\"}\n";
    const TOOL: &str = "{\"type\":\"tool_use\"}\n";
    const WORK: &str = "{\"type\":\"usage\",\"cwd\":\"/repo\"}\n{\"type\":\"tool_use\"}\n";
    const END: &str = "{\"type\":\"system\",\"subtype\":\"session_end\"}\n";
    const TOOL_THEN_END: &str =
        "{\"type\":\"tool_use\"}\n{\"type\":\"system\",\"subtype\":\"session_end\"}\n";
    const END_THEN_TOOL: &str =
        "{\"type\":\"system\",\"subtype\":\"session_end\"}\n{\"type\":\"tool_use\"}\n";

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Sent {
        Start,
        Cwd,
        Rename,
        Hint,
        Usage,
        Tool,
        End,
        Opens,
        Closes,
    }
    use Sent::{Closes, Cwd, End, Hint, Opens, Rename, Start, Tool, Usage};

    fn sent(event: &AgentEvent) -> Sent {
        match event {
            AgentEvent::SessionStart { .. } => Start,
            AgentEvent::Cwd { .. } => Cwd,
            AgentEvent::Rename { .. } => Rename,
            AgentEvent::LabelHint { .. } => Hint,
            AgentEvent::Usage { .. } => Usage,
            AgentEvent::ToolUseStart { .. } => Tool,
            AgentEvent::SessionEnd { .. } => End,
            AgentEvent::Backlog {
                replaying: false, ..
            } => Opens,
            AgentEvent::Backlog {
                replaying: true, ..
            } => Closes,
            other => panic!("not asked of a read: {other:?}"),
        }
    }

    fn decoders() -> SourceDecoders {
        SourceDecoders {
            decode_line: t_decode_lifecycle,
            ..t_decoders()
        }
    }

    /// What befalls a transcript, or the watcher's memory of it, ahead of a read.
    #[derive(Clone, Copy)]
    enum Change {
        Append(&'static str),
        Rewrite(&'static str),
        /// `USAGE`, past the window: history to a first read.
        History,
        /// A line past the walk's pending cap.
        Oversized,
        /// A hook vouches for the session.
        Vouch,
    }
    use Change::{Append, History, Oversized, Rewrite, Vouch};

    /// The pass that reads it.
    #[derive(Clone, Copy)]
    enum Pass {
        /// A read of what no scan has listed: a boot's, or a new root's.
        Boot,
        Walk,
        Scan,
    }
    use Pass::{Boot, Scan, Walk};

    /// What befell the transcript or its watcher, the pass that reads it, and what that sends.
    type Step = (Change, Pass, &'static [Sent]);

    /// One transcript and the watcher's memory of it, across reads.
    struct Tail {
        dir: tempfile::TempDir,
        path: PathBuf,
        memory: Memory,
        read: Mutex<RootRead>,
    }

    struct Memory {
        cursors: Arc<Mutex<HashMap<PathBuf, u64>>>,
        seen: Arc<Mutex<HashMap<PathBuf, Sight>>>,
        live: Arc<Mutex<HashSet<String>>>,
    }

    impl Memory {
        fn new() -> Self {
            Self {
                cursors: Arc::new(Mutex::new(HashMap::new())),
                seen: Arc::new(Mutex::new(HashMap::new())),
                live: Arc::new(Mutex::new(HashSet::new())),
            }
        }

        async fn sends<F: AsyncFnOnce(&WatchCtx<'_>)>(&self, pass: F) -> Vec<AgentEvent> {
            let sent = super::collected(async |tx: &TaggedSender| {
                let source: Arc<str> = Arc::from("test");
                let ctx = WatchCtx {
                    source: &source,
                    cursors: &self.cursors,
                    seen: &self.seen,
                    tx,
                    window: WINDOW,
                    live: &self.live,
                    follower: None,
                };
                pass(&ctx).await;
            })
            .await;
            (sent.into_iter())
                .map(|(transport, event)| {
                    assert_eq!(transport, Transport::Jsonl);
                    event
                })
                .collect()
        }
    }

    impl Tail {
        fn new(body: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("t.jsonl");
            std::fs::write(&path, body).unwrap();
            Self {
                dir,
                path,
                memory: Memory::new(),
                read: Mutex::new(RootRead::default()),
            }
        }

        fn append(&self, body: &str) {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&self.path)
                .unwrap();
            file.write_all(body.as_bytes()).unwrap();
        }

        async fn suffer(&self, change: Change) {
            match change {
                Append(body) => self.append(body),
                Rewrite(body) => std::fs::write(&self.path, body).unwrap(),
                History => {
                    self.append(USAGE);
                    backdate_one_hour(&self.path);
                }
                Oversized => {
                    let cap = super::super::walk::MAX_PENDING_BYTES;
                    let pad = "x".repeat(usize::try_from(cap).unwrap());
                    self.append(&format!("{{\"cwd\":\"/repo\",\"pad\":\"{pad}\"}}\n"));
                }
                Vouch => {
                    let id = decoders().id_derive.id_for(&self.path);
                    self.memory.live.lock().await.insert(id);
                }
            }
        }

        async fn walk(&self, replaying: bool, decoders: SourceDecoders) -> Vec<AgentEvent> {
            let path = self.path.clone();
            self.memory
                .sends(async move |ctx: &WatchCtx<'_>| {
                    walk_jsonl(&path, decoders, ctx, replaying).await;
                })
                .await
        }

        async fn read(&self, pass: Pass) -> Vec<Sent> {
            let events = match pass {
                Boot => self.walk(true, decoders()).await,
                Walk => self.walk(false, decoders()).await,
                Scan => {
                    let root = self.dir.path().to_path_buf();
                    let read = &self.read;
                    (self.memory.sends(async move |ctx: &WatchCtx<'_>| {
                        scan_root(&root, decoders(), ctx, &mut *read.lock().await).await;
                    }))
                    .await
                }
            };
            events.iter().map(sent).collect()
        }
    }

    struct Root {
        _dir: tempfile::TempDir,
        root: PathBuf,
        memory: Memory,
        read: RootRead,
    }

    impl Root {
        fn absent() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("root");
            Self {
                _dir: dir,
                root,
                memory: Memory::new(),
                read: RootRead::default(),
            }
        }

        fn aside(&self) -> PathBuf {
            self.root.with_file_name("aside")
        }

        fn moved_aside(&self) {
            std::fs::rename(&self.root, self.aside()).unwrap();
        }

        fn moved_back_with(&self, name: &str) {
            std::fs::write(self.aside().join(name), WORK).unwrap();
            std::fs::rename(self.aside(), &self.root).unwrap();
        }

        fn replaced_by(&self, name: &str) {
            if self.root.exists() {
                std::fs::remove_dir_all(&self.root).unwrap();
            }
            std::fs::create_dir(&self.root).unwrap();
            self.session(name);
        }

        fn session(&self, name: &str) {
            std::fs::write(self.root.join(name), WORK).unwrap();
        }

        async fn scan(&mut self) -> Vec<Sent> {
            let Self {
                root, memory, read, ..
            } = self;
            let events = memory
                .sends(async move |ctx: &WatchCtx<'_>| {
                    scan_root(root, decoders(), ctx, read).await;
                })
                .await;
            events.iter().map(sent).collect()
        }
    }

    /// A scan replays any directory but `RootRead::last`.
    #[tokio::test]
    async fn a_scan_replays_a_root_the_last_scan_did_not_list() {
        const REPLAYED: &[Sent] = &[Start, Cwd, Rename, Closes, Usage, Tool, Opens];
        const LIVE: &[Sent] = &[Start, Cwd, Rename, Opens, Usage, Tool];
        let mut root = Root::absent();
        assert_eq!(root.scan().await, [], "absent");
        root.replaced_by("a.jsonl");
        assert_eq!(root.scan().await, REPLAYED, "appeared");
        root.session("b.jsonl");
        assert_eq!(
            root.scan().await,
            LIVE,
            "the directory the last scan listed"
        );
        root.replaced_by("c.jsonl");
        assert_eq!(root.scan().await, REPLAYED, "replaced");
        root.session("d.jsonl");
        assert_eq!(root.scan().await, LIVE, "replaced, then listed");
        root.moved_aside();
        assert_eq!(root.scan().await, [], "moved aside");
        root.moved_back_with("e.jsonl");
        assert_eq!(
            root.scan().await,
            REPLAYED,
            "moved back, the same directory"
        );
    }

    #[test]
    fn only_another_directorys_truncated_listing_clears_the_last() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let id = |d: &tempfile::TempDir| super::super::root_watch::dir_id(d.path()).unwrap();
        let mut read = RootRead::default();
        assert!(read.replays(id(&a), true), "truncated");
        assert!(
            read.replays(id(&a), false),
            "in full, after a truncated listing"
        );
        assert!(!read.replays(id(&a), false), "in full again");
        assert!(!read.replays(id(&a), true), "truncated, the same directory");
        assert!(
            !read.replays(id(&a), false),
            "in full, after its own truncated listing"
        );
        assert!(read.replays(id(&b), true), "another, truncated");
        assert!(
            read.replays(id(&a), false),
            "back in full, after another's truncated listing"
        );
    }

    #[test]
    fn a_root_still_truncated_never_reads_as_recovered() {
        let dir = tempfile::tempdir().unwrap();
        let id = || super::super::root_watch::dir_id(dir.path()).unwrap();
        let mut read = RootRead::default();
        assert!(
            read.health.on_failure(),
            "the first truncated listing warns"
        );
        assert!(!read.recovers(id().as_ref(), true), "truncated again");
        assert!(!read.health.on_failure(), "so it warns no more");
        assert!(!read.recovers(None, false), "an absent root");
        assert!(read.recovers(id().as_ref(), false), "listed in full");
    }

    #[tokio::test]
    async fn a_read_declares_around_what_it_replays() {
        let rows: [(&str, &[Step]); 11] = [
            (
                "an end alone on a gated path registers nothing",
                &[(History, Boot, &[]), (Append(END), Walk, &[Opens, End])],
            ),
            (
                "a replay that works and ends registers nothing",
                &[
                    (
                        Append(WORK),
                        Walk,
                        &[Start, Cwd, Rename, Opens, Usage, Tool],
                    ),
                    (Append(USAGE), Walk, &[Opens, Usage]),
                    (Rewrite(TOOL_THEN_END), Walk, &[Closes, Tool, End, Opens]),
                ],
            ),
            (
                "what predates the watch opens after its last event, and the next read is live",
                &[
                    (
                        Append(WORK),
                        Boot,
                        &[Start, Cwd, Rename, Closes, Usage, Tool, Opens],
                    ),
                    (Append(TOOL), Walk, &[Start, Cwd, Hint, Opens, Tool]),
                ],
            ),
            (
                "a session first seen later opens before its events",
                &[(
                    Append(WORK),
                    Walk,
                    &[Start, Cwd, Rename, Opens, Usage, Tool],
                )],
            ),
            (
                "a file gated as history declares nothing at its seed, which would fill the \
                 set with every transcript on disk, and opens at its first later read",
                &[
                    (History, Boot, &[]),
                    (Append(TOOL), Walk, &[Start, Rename, Opens, Tool]),
                ],
            ),
            (
                "a truncation replays between a close and an open",
                &[
                    (
                        Append(WORK),
                        Walk,
                        &[Start, Cwd, Rename, Opens, Usage, Tool],
                    ),
                    (
                        Rewrite(TOOL),
                        Walk,
                        &[Start, Cwd, Hint, Closes, Tool, Opens],
                    ),
                    (Append(TOOL), Walk, &[Start, Cwd, Hint, Opens, Tool]),
                ],
            ),
            (
                "a rewrite read after its truncation still replays",
                &[
                    (Append(USAGE), Walk, &[Start, Cwd, Rename, Opens, Usage]),
                    (Rewrite(""), Walk, &[]),
                    (Rewrite(USAGE), Walk, &[Closes, Usage, Opens]),
                ],
            ),
            (
                "a revouch replays between a close and an open",
                &[
                    (History, Scan, &[]),
                    (Vouch, Scan, &[Start, Cwd, Rename, Closes, Usage, Opens]),
                ],
            ),
            (
                "an ended session opens again on the append that revives it",
                &[
                    (Append(USAGE), Walk, &[Start, Cwd, Rename, Opens, Usage]),
                    (Append(END), Walk, &[Opens, End]),
                    (Append(TOOL), Walk, &[Start, Rename, Opens, Tool]),
                ],
            ),
            (
                "a life after its own end in one read opens again after it registers again",
                &[
                    (Append(USAGE), Walk, &[Start, Cwd, Rename, Opens, Usage]),
                    (
                        Append(END_THEN_TOOL),
                        Walk,
                        &[Opens, End, Start, Rename, Opens, Tool],
                    ),
                ],
            ),
            (
                "an oversized skip replays nothing and its next read opens",
                &[
                    (Oversized, Boot, &[Start, Rename]),
                    (Append(TOOL), Walk, &[Start, Hint, Opens, Tool]),
                ],
            ),
        ];
        for (row, reads) in rows {
            let tail = Tail::new("");
            for (read, (change, pass, want)) in reads.iter().enumerate() {
                tail.suffer(*change).await;
                assert_eq!(tail.read(*pass).await, *want, "{row}, read {read}");
            }
        }
    }

    fn parent_and_child(_t: &str, s: &str, _v: serde_json::Value) -> Vec<AgentEvent> {
        ["parent", "child"]
            .map(|key| AgentEvent::Usage {
                agent_id: AgentId::from_parts(s, key),
                fresh_tokens: 1,
                reading_id: None,
                copy_id: None,
            })
            .into()
    }

    /// copilot's transcripts carry their children's events, under ids no path
    /// derives.
    #[tokio::test]
    async fn every_agent_a_read_names_is_declared() {
        let tail = Tail::new(USAGE);
        let decoders = SourceDecoders {
            decode_line: parent_and_child,
            ..t_decoders()
        };
        let events = tail.walk(false, decoders).await;
        let opened: Vec<AgentId> = (events.iter())
            .filter(|e| matches!(e, AgentEvent::Backlog { .. }))
            .map(AgentEvent::agent_id)
            .collect();
        let mut both = ["parent", "child"].map(|key| AgentId::from_parts("test", key));
        both.sort();
        assert_eq!(opened, both);
    }
}

/// A life after its session's own end registers again before its events, in a
/// replay and in one live read: the reducer revives an exiting slot only on a
/// start, and omp's resume writes none.
#[tokio::test]
async fn a_life_after_its_own_end_registers_again_within_one_read() {
    const TOOL: &str = "{\"type\":\"message\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"toolCall\",\"id\":\"tu-1\",\"name\":\"bash\",\"arguments\":{}}]}}\n";
    let lifecycle = |events: &[(Transport, AgentEvent)]| -> Vec<&'static str> {
        (events.iter())
            .filter_map(|(_, e)| match e {
                AgentEvent::SessionStart { .. } => Some("start"),
                AgentEvent::SessionEnd { .. } => Some("end"),
                AgentEvent::ToolUseStart { .. } => Some("tool"),
                _ => None,
            })
            .collect()
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("resumed.jsonl");
    tokio::fs::write(&path, format!("{TOOL}{OMP_EXIT_LINE}{TOOL}"))
        .await
        .unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let window = Duration::from_secs(3600);

    let replay = walk_omp(&path, window, &cursors, &seen).await;
    assert_eq!(
        lifecycle(&replay),
        ["start", "tool", "end", "start", "tool"]
    );
    assert!(matches!(
        seen.lock().await.get(&path),
        Some(Sight::Claimed(_))
    ));

    let mut f = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut f, format!("{OMP_EXIT_LINE}{TOOL}").as_bytes())
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::flush(&mut f).await.unwrap();
    drop(f);
    let live = walk_omp(&path, window, &cursors, &seen).await;
    assert_eq!(lifecycle(&live), ["end", "start", "tool"]);
    assert!(matches!(
        seen.lock().await.get(&path),
        Some(Sight::Claimed(_))
    ));
}

/// A life after its own end on a claimed path takes its name from the
/// transcript's head, the one place omp keeps it.
#[tokio::test]
async fn a_claimed_paths_life_after_its_end_is_named_from_the_head() {
    const HEAD: &str =
        "{\"type\":\"title\",\"title\":\"Named\"}\n{\"type\":\"session\",\"cwd\":\"/repo/head\"}\n";
    const TOOL: &str = "{\"type\":\"message\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"toolCall\",\"id\":\"tu-1\",\"name\":\"bash\",\"arguments\":{}}]}}\n";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("claimed.jsonl");
    tokio::fs::write(&path, format!("{HEAD}{TOOL}"))
        .await
        .unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let decoders = SourceDecoders {
        decode_line: crate::source::omp::decode_omp_line,
        id_derive: super::folded::FoldedDeriver::new(crate::source::omp::omp_id_from_path),
        head_label: Some(crate::source::omp::omp_head_title),
        ..t_decoders()
    };
    let walk = || walk_decoded(&path, Duration::from_secs(3600), decoders, &cursors, &seen);
    walk().await;
    assert!(matches!(
        seen.lock().await.get(&path),
        Some(Sight::Claimed(_))
    ));

    let mut f = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut f, format!("{OMP_EXIT_LINE}{TOOL}").as_bytes())
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::flush(&mut f).await.unwrap();
    drop(f);
    let live = walk().await;
    let names: Vec<&str> = (live.iter())
        .filter_map(|(_, e)| match e {
            AgentEvent::Rename { label, .. } => Some(label.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names, ["om·Named"], "{live:?}");
}

/// A claimed path's re-registration hints the last name a read gave its own
/// session, never a child's.
#[tokio::test]
async fn a_claimed_paths_hint_carries_its_own_last_rename() {
    /// [`t_decode_lifecycle`], and a `rename` line naming the transcript's
    /// own session, or a child's when it says `child`.
    fn decode(t: &str, s: &str, v: serde_json::Value) -> Vec<AgentEvent> {
        let Some(label) = v.get("rename").and_then(|l| l.as_str()) else {
            return t_decode_lifecycle(t, s, v);
        };
        let session = if v.get("child").is_some() { "child" } else { t };
        vec![AgentEvent::Rename {
            agent_id: AgentId::from_parts(s, session),
            label: label.to_owned(),
        }]
    }
    const TOOL: &str = "{\"type\":\"tool_use\"}\n";
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.jsonl");
    std::fs::write(&path, "").unwrap();
    let cursors = Arc::new(Mutex::new(HashMap::new()));
    let seen = Arc::new(Mutex::new(HashMap::new()));
    let mut hints = Vec::new();
    for named in [
        "",
        "{\"rename\":\"Draft\"}\n{\"rename\":\"Fix login\"}\n",
        "{\"rename\":\"Sisko\",\"child\":true}\n",
        "",
    ] {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(format!("{named}{TOOL}").as_bytes()).unwrap();
        drop(file);
        let read = walk_once_with(&path, Duration::from_secs(3600), decode, &cursors, &seen).await;
        hints.push(
            (read.into_iter())
                .filter_map(|(_, e)| match e {
                    AgentEvent::LabelHint { label, .. } => Some(label),
                    _ => None,
                })
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(
        hints,
        [
            vec![],
            vec!["Fix login"],
            vec!["Fix login"],
            vec!["Fix login"]
        ]
    );
}
