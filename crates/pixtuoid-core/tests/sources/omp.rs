//! omp's bridge-extension rounds and its transcripts' own behaviour, recorded from
//! real `omp` runs with the extension installed (#951). Conformance skips them (`OUTSIDE_CONFORMANCE`): the
//! hook decoder derives its keys through
//! the watcher's `normalize_path_key` FOLD — platform-dependent on Windows,
//! where omp's stems carry case — while the conformance goldens are
//! deliberately platform-invariant.

use std::time::{Duration, SystemTime};

use pixtuoid_core::AgentId;
use pixtuoid_core::harness::HOOK_PAYLOADS;
use pixtuoid_core::harness::{Drive, Fold, Reach, WireLine};
use pixtuoid_core::id::normalize_path_key;
use pixtuoid_core::source::AgentEvent;
use pixtuoid_core::source::omp::omp_id_from_path;
use pixtuoid_core::state::ActivityState;
use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;

const SRC: &str = "omp";

fn transcript(scenario: &str) -> std::path::PathBuf {
    pixtuoid_core::harness::transcript_in(SRC, &super::captures::scenario_dir(SRC, scenario))
        .unwrap_or_else(|found| panic!("one {SRC} transcript, found {found:?}"))
}

fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)
}

/// Past the exit grace of a walkout that started at [`t0`].
fn walked_out() -> SystemTime {
    t0() + EXIT_GRACE_WINDOW + Duration::from_secs(1)
}

fn parsed(line: &str) -> serde_json::Value {
    serde_json::from_str(line).expect("valid json")
}

/// A raw path's session key through the decoder's own fold — the ONE way an
/// expectation may be spelled here (a literal holds on Unix and reds only in
/// `windows-test`).
fn folded_key(raw: &str) -> String {
    omp_id_from_path(std::path::Path::new(&normalize_path_key(raw)))
}

/// The hook payloads of the capture at `capture`, under `tests/sources`.
fn lines_at(capture: &str) -> Vec<WireLine> {
    super::captures::fixture_lines(
        &super::captures::sources_root()
            .join(capture)
            .join(HOOK_PAYLOADS),
    )
}

fn lines(scenario: &str) -> Vec<WireLine> {
    lines_at(&format!("omp/fixtures/{scenario}"))
}

fn events_at(capture: &str) -> Vec<AgentEvent> {
    let d = Drive::hooks().lines(lines_at(capture));
    d.assert_clean(capture);
    d.events
}

fn events(scenario: &str) -> Vec<AgentEvent> {
    events_at(&format!("omp/fixtures/{scenario}"))
}

/// The session `new-session-hermetic`'s switch names, by `key`: `sessionFile`
/// the one it starts, `previousSessionFile` the one it leaves.
fn switched(key: &str) -> AgentId {
    let raw: Vec<serde_json::Value> = lines("new-session-hermetic")
        .iter()
        .map(|l| parsed(l.as_str()))
        .collect();
    let switch = raw
        .iter()
        .find(|v| v["type"] == "session_switch")
        .expect("the round switches sessions");
    AgentId::from_parts("omp", &folded_key(switch[key].as_str().expect("named")))
}

/// The issue's empty-session criterion: a session that shuts down before any
/// assistant message writes no `session_exit`, so the bridge's
/// `session_shutdown` is the only end signal, and it must remove the slot on
/// the exit grace, not the stale sweep. `/new`'s session is that one: the
/// round quits before prompting it.
#[test]
fn an_empty_session_round_registers_then_leaves_on_the_exit_grace() {
    let id = switched("sessionFile");
    let mut fold = Fold::default();
    fold.feed(&Drive::hooks(), lines("new-session-hermetic"), t0());
    fold.driven().assert_clean("new-session-hermetic");
    assert!(
        fold.driven()
            .scene
            .agents
            .get(&id)
            .is_some_and(|s| s.exiting_at.is_some()),
        "the bridge shutdown must start the walkout"
    );
    fold.tick(walked_out());
    assert!(
        !fold.finish().scene.agents.contains_key(&id),
        "an empty session leaves on the exit grace, not the stale sweep"
    );
}

/// `omp --resume` in a fresh process fires `session_start` on the SAME
/// stem-keyed id the earlier life used — the ended session walks back in
/// through ordinary parentless re-registration.
#[test]
fn a_resumed_session_re_registers_after_its_earlier_end() {
    let lines = lines("resume-hermetic");
    let resumed = lines
        .iter()
        .rposition(|l| parsed(l.as_str())["type"] == "session_start")
        .filter(|&at| at > 0)
        .expect("the resume fires its own session_start");
    let (hooks, mut fold) = (Drive::hooks(), Fold::default());

    // First life: the recorded round up to the resume; let the slot leave.
    fold.feed(&hooks, &lines[..resumed], t0());
    let id = fold.driven().events[0].agent_id();
    fold.tick(walked_out());
    assert!(
        !fold.driven().scene.agents.contains_key(&id),
        "first life left"
    );

    // Second life: the resume's start must register the SAME id again.
    fold.feed(&hooks, &lines[resumed..=resumed], walked_out());
    let d = fold.finish();
    d.assert_clean("resume-hermetic");
    let restart = d
        .events
        .iter()
        .rfind(|e| matches!(e, AgentEvent::SessionStart { .. }))
        .expect("the resume's start");
    assert_eq!(restart.agent_id(), id, "the resume keys on the same file");
    assert!(
        d.scene.agents.contains_key(&id),
        "a resume's session_start re-registers the ended id"
    );
}

/// A task run under the bridge: the parent AND the in-process child each fire
/// their own lifecycle, the child keyed by the NESTED file so both transports
/// mint one id, parent-linked by path, both payloads carrying the ONE omp
/// `_pid` on the wire.
#[test]
fn a_task_round_is_two_linked_lifecycles_under_one_pid() {
    const TASK: &str = "omp/fixtures/subagent-hermetic";
    let evs = events_at(TASK);
    let starts: Vec<&AgentEvent> = evs
        .iter()
        .filter(|e| matches!(e, AgentEvent::SessionStart { .. }))
        .collect();
    let [
        AgentEvent::SessionStart {
            agent_id: parent,
            session_id: parent_key,
            parent_id: None,
            ..
        },
        AgentEvent::SessionStart {
            agent_id: child,
            session_id: child_key,
            parent_id: Some(linked),
            ..
        },
    ] = starts.as_slice()
    else {
        panic!("expected a parentless start then a linked child start: {starts:?}");
    };
    assert_eq!(linked, parent, "the child links to the parent by path");
    let raw: Vec<serde_json::Value> = lines_at(TASK).iter().map(|l| parsed(l.as_str())).collect();
    let files: Vec<&str> = raw
        .iter()
        .filter(|v| v["type"] == "session_start")
        .filter_map(|v| v["sessionFile"].as_str())
        .collect();
    let [root_file, child_file] = files[..] else {
        panic!("two session_start payloads, each naming its file: {files:?}");
    };
    assert!(
        child_file.starts_with(root_file.trim_end_matches(".jsonl")),
        "the child's file nests under the root's: {child_file} vs {root_file}"
    );
    assert_eq!(
        *child_key,
        folded_key(child_file),
        "the child keys on the nested stem chain, same as the transcript side"
    );
    assert!(
        child_key.starts_with(&**parent_key),
        "the chain nests under the parent's own key: {child_key} vs {parent_key}"
    );
    assert_eq!(*child, AgentId::from_parts("omp", child_key));
    let stem = std::path::Path::new(child_file)
        .file_stem()
        .and_then(|s| s.to_str())
        .expect("a named file");
    assert!(
        child_key
            .rsplit('/')
            .next()
            .is_some_and(|last| last.eq_ignore_ascii_case(stem)),
        "the chain ends on the nested task file's stem: {child_key}"
    );

    let ends: std::collections::BTreeSet<(AgentId, bool)> = evs
        .iter()
        .filter_map(|e| match e {
            AgentEvent::SessionEnd { agent_id, as_child } => Some((*agent_id, *as_child)),
            _ => None,
        })
        .collect();
    assert_eq!(
        ends,
        [(*parent, false), (*child, true)].into(),
        "the root ends as a root, the nested child as a child"
    );

    let pids: std::collections::BTreeSet<i64> = raw
        .iter()
        .map(|v| v["_pid"].as_i64().expect("the extension stamps _pid"))
        .collect();
    assert_eq!(pids.len(), 1, "extensions run in-process: one pid");
}

/// A task returns once its child is spawned, and the child works on past that
/// return (`packages/coding-agent/src/task/index.ts:1238-1245` at v19.6.0). Fed
/// in the order the round wrote its transcripts, every call the child makes
/// after its dispatch returned lands on a live child.
#[test]
fn a_task_child_works_on_past_the_dispatch_that_spawned_it() {
    let dir = super::captures::scenario_dir(SRC, "subagent-hermetic");
    let files = pixtuoid_core::harness::transcripts_in(SRC, &dir);
    let drives: Vec<Drive> = files
        .iter()
        .map(|t| {
            Drive::transcript_at(SRC, t)
                .expect("omp has a line decoder")
                .registering()
        })
        .collect();
    // Each line by the stamp omp wrote it at; the stampless title slot heads
    // its file.
    let mut written: Vec<(String, usize, WireLine)> = Vec::new();
    for (file, t) in files.iter().enumerate() {
        for line in super::captures::fixture_lines(t) {
            let stamp = parsed(line.as_str())["timestamp"]
                .as_str()
                .map(str::to_owned);
            written.push((stamp.unwrap_or_default(), file, line));
        }
    }
    written.sort_by(|a, b| a.0.cmp(&b.0));
    let (mut fold, mut dispatch, mut returned, mut late_calls) = (Fold::default(), None, false, 0);
    for (_, file, line) in &written {
        let v = parsed(line.as_str());
        let child_file = files[*file].parent() != Some(dir.as_path());
        let calls: Vec<&serde_json::Value> = match v["message"]["role"].as_str() {
            Some("assistant") => (v["message"]["content"].as_array().into_iter().flatten())
                .filter(|b| b["type"] == "toolCall")
                .collect(),
            _ => Vec::new(),
        };
        if let Some(task) = calls.iter().find(|b| b["name"] == "task") {
            dispatch = Some(task["id"].clone());
        }
        fold.feed(&drives[*file], std::slice::from_ref(line), t0());
        returned |= v["message"]["role"] == "toolResult"
            && dispatch.as_ref() == Some(&v["message"]["toolCallId"]);
        if !(child_file && !calls.is_empty() && returned) {
            continue;
        }
        late_calls += 1;
        let (child, _) = fold.driven().linked_child().expect("the child linked");
        let slot = fold.driven().scene.agents.get(&child);
        assert!(
            slot.is_some_and(
                |s| s.exiting_at.is_none() && matches!(s.state, ActivityState::Running { .. })
            ),
            "the child's call after its dispatch returned runs on a live child: {slot:?}"
        );
    }
    fold.driven().assert_clean("subagent-hermetic");
    assert!(
        late_calls > 0,
        "no child call after its dispatch returned, so this recording proves nothing"
    );
}

/// The omp module doc's load-bearing claim, pinned hermetically per recorded
/// round: BOTH transports mint one folded AgentId. An approval round's wait
/// and its resume come from the transcript alone, and its call counts ONCE
/// through a real `Reducer`.
#[test]
pub(super) fn each_bridge_round_coalesces_both_transports_onto_one_id() {
    for scenario in [
        "approve-hermetic",
        "permission-hermetic",
        "tool-run-hermetic",
    ] {
        let transcript = transcript(scenario);
        let tpath = normalize_path_key(&transcript.to_string_lossy());
        let (hooks, hook_lines) = (Drive::hooks(), lines(scenario));
        let hook_events = events(scenario);
        let id = hook_events[0].agent_id();
        assert_eq!(
            id,
            AgentId::from_parts("omp", &folded_key(&tpath)),
            "{scenario}: the hook id must be the transcript file's own folded key"
        );

        let transcript_drive =
            Drive::transcript_at("omp", &transcript).expect("omp has a line decoder");
        let jsonl_lines = super::captures::fixture_lines(&transcript);
        let jsonl = transcript_drive.lines(&jsonl_lines);
        jsonl.assert_clean(scenario);
        for ev in &jsonl.events {
            assert_eq!(ev.agent_id(), id, "{scenario}: transcript half split");
        }
        for ev in &hook_events {
            assert_eq!(ev.agent_id(), id, "{scenario}: hook half split");
        }

        // The recorded order: the bridge's start, the transcript, then its
        // shutdown. An approval round's transcript is cut past its outcome,
        // which must have lifted the wait it raised.
        let approval = scenario != "tool-run-hermetic";
        let outcome = jsonl_lines
            .iter()
            .position(|l| parsed(l.as_str())["customType"] == "tool_approval_resolved")
            .map_or(0, |at| at + 1);
        assert_eq!(outcome > 0, approval, "{scenario}: its approval outcome");
        let tail = hook_lines.len().saturating_sub(1);
        let mut fold = Fold::default();
        fold.feed(&hooks, &hook_lines[..tail], t0());
        fold.feed(&transcript_drive, &jsonl_lines[..outcome], t0());
        if approval {
            assert!(
                fold.driven().reached().contains(&Reach::RequiresAction),
                "{scenario}: the transcript's request raised no wait"
            );
            assert!(
                !matches!(
                    fold.driven().scene.agents[&id].state,
                    ActivityState::RequiresAction { .. }
                ),
                "{scenario}: its outcome left the wait standing"
            );
        }
        fold.feed(&transcript_drive, &jsonl_lines[outcome..], t0());
        fold.feed(&hooks, &hook_lines[tail..], t0());
        if approval {
            // One gated bash call per round.
            let count = fold
                .finish()
                .scene
                .agents
                .get(&id)
                .expect("the round's slot survives to the shutdown walkout")
                .tool_call_count;
            assert_eq!(count, 1, "{scenario}: the approval round re-counted");
        }
    }
}

/// The transcript `scenario` recorded, as the watcher reads it: its drive,
/// registering as first sight does, and its lines.
fn transcript_of(scenario: &str) -> (Drive, Vec<WireLine>) {
    let t = transcript(scenario);
    let drive = Drive::transcript_at("omp", &t)
        .expect("omp has a line decoder")
        .registering();
    (drive, super::captures::fixture_lines(&t))
}

fn waits(fold: &Fold) -> bool {
    fold.driven()
        .scene
        .agents
        .values()
        .any(|s| matches!(s.state, ActivityState::RequiresAction { .. }))
}

/// bash hands a Codex-style patch to the edit tool under its own call id,
/// which asks again (`packages/coding-agent/src/tools/bash.ts:1893-1903` at
/// v19.1.0): the call waits once per request, its first approval between
/// them.
#[test]
fn a_re_asked_call_waits_twice() {
    const SCENARIO: &str = "re-ask-hermetic";
    let (drive, lines) = transcript_of(SCENARIO);
    let requested: std::collections::BTreeSet<String> = lines
        .iter()
        .map(|l| parsed(l.as_str()))
        .filter(|v| v["customType"] == "tool_approval_requested")
        .map(|v| v["data"]["toolCallId"].as_str().expect("named").to_owned())
        .collect();
    assert_eq!(requested.len(), 1, "one call asks: {requested:?}");
    let (mut fold, mut raised, mut answered, mut waiting) = (Fold::default(), 0, 0, false);
    for line in &lines {
        // Each approval lands before the call's toolResult, which would end
        // the wait too.
        let approval = parsed(line.as_str())["customType"] == "tool_approval_resolved";
        assert!(!approval || waiting, "an approval answers a standing wait");
        fold.feed(&drive, std::slice::from_ref(line), t0());
        let now = waits(&fold);
        assert!(!(approval && now), "its approval lifted the wait");
        answered += usize::from(approval);
        raised += usize::from(now && !waiting);
        waiting = now;
    }
    fold.driven().assert_clean(SCENARIO);
    assert_eq!(raised, 2, "each of the call's requests waits");
    assert_eq!(answered, 2, "each of the call's requests is approved");
    assert!(!waiting, "its last approval lifted the wait");
}

/// An eval cell's tool call waits on its own approval, naming the eval call
/// that dispatched it: once approved, the slot shows the eval it runs under.
#[test]
fn a_nested_approval_leaves_its_parent_shown() {
    const SCENARIO: &str = "nested-approve-hermetic";
    let (drive, lines) = transcript_of(SCENARIO);
    let raw: Vec<serde_json::Value> = lines.iter().map(|l| parsed(l.as_str())).collect();
    let asked = raw
        .iter()
        .position(|v| {
            v["customType"] == "tool_approval_requested"
                && v["data"]["parentToolCallId"].is_string()
        })
        .expect("a nested call asks");
    let (call, parent) = (
        raw[asked]["data"]["toolCallId"].as_str().expect("named"),
        raw[asked]["data"]["parentToolCallId"]
            .as_str()
            .expect("named"),
    );
    let approved = raw
        .iter()
        .position(|v| {
            v["customType"] == "tool_approval_resolved"
                && v["data"]["toolCallId"] == call
                && v["data"]["approved"] == true
        })
        .expect("the nested call's approval");
    let mut fold = Fold::default();
    fold.feed(&drive, &lines[..=asked], t0());
    assert!(waits(&fold), "the nested call's request waits");
    fold.feed(&drive, &lines[asked + 1..=approved], t0());
    let d = fold.finish();
    d.assert_clean(SCENARIO);
    assert!(
        d.events.iter().any(|e| matches!(
            e,
            AgentEvent::UserActionRequest {
                tool_use_id: Some(c),
                parent_tool_use_id: Some(p),
                ..
            } if c == call && p == parent
        )),
        "the request names the call that dispatched its own"
    );
    let shown: Vec<Option<&str>> = d
        .scene
        .agents
        .values()
        .map(|s| match &s.state {
            ActivityState::Running { item: Some(item) } => item.tool_use_id.as_deref(),
            _ => None,
        })
        .collect();
    assert_eq!(shown, [Some(parent)], "the eval runs on");
}

/// A real in-TUI `/new`: the switch fires with the NEW session already
/// current, and the decoder turns it into End(previous) + Start(current) —
/// the previous slot leaves without waiting for the stale sweep.
#[test]
fn a_recorded_switch_ends_the_previous_session_and_starts_the_current() {
    let evs = events("new-session-hermetic");
    let prev_id = switched("previousSessionFile");
    let cur_id = switched("sessionFile");
    let kinds: Vec<String> = evs
        .iter()
        .map(|e| match e {
            AgentEvent::SessionStart { agent_id, .. } if *agent_id == prev_id => "start-prev",
            AgentEvent::SessionStart { agent_id, .. } if *agent_id == cur_id => "start-cur",
            AgentEvent::SessionEnd { agent_id, .. } if *agent_id == prev_id => "end-prev",
            AgentEvent::SessionEnd { agent_id, .. } if *agent_id == cur_id => "end-cur",
            // The pid carrier behind each session arm
            // (`decode_omp_hook_payload`'s doc owns the story).
            AgentEvent::Identity { agent_id, .. } if *agent_id == cur_id => "identity-cur",
            AgentEvent::Identity { agent_id, .. } if *agent_id == prev_id => "identity-prev",
            other => panic!("unexpected event in the switch round: {other:?}"),
        })
        .map(str::to_string)
        .collect();
    assert_eq!(
        kinds,
        [
            "start-prev",
            "identity-prev",
            "end-prev",
            "start-cur",
            "identity-cur",
            "end-cur",
        ],
        "the switch decodes as End(previous) + Start(current), each session arm trailing its Identity"
    );
}

/// A prune or a compaction rewrites the session file shorter, and the watcher
/// re-reads it from its top: the usage it had read, a side call's too, counts
/// nothing again.
#[test]
fn a_rewritten_sessions_re_read_counts_no_reading_twice() {
    let mut side_calls = 0;
    // approve's TUI run names its session, and the title's spend is a side call.
    for scenario in ["tool-run-hermetic", "approve-hermetic"] {
        let t = transcript(scenario);
        let lines = super::captures::fixture_lines(&t);
        let mut expected = 0;
        for v in lines.iter().map(|l| parsed(l.as_str())) {
            let usage = match v["type"].as_str() {
                Some("message") if v["message"]["role"] == "assistant" => &v["message"]["usage"],
                Some("model_usage") => {
                    side_calls += 1;
                    &v["usage"]
                }
                _ => continue,
            };
            expected += ["input", "cacheWrite", "output"]
                .iter()
                .filter_map(|k| usage[k].as_u64())
                .sum::<u64>();
        }
        assert!(
            expected > 0,
            "{scenario}: no recorded usage here, so this recording proves nothing"
        );
        let d = Drive::transcript_at("omp", &t)
            .expect("omp has a line decoder")
            .registering()
            .lines(lines.iter().chain(&lines));
        let meter: u64 = d.scene.agents.values().map(|a| a.tokens_used).sum();
        assert_eq!(meter, expected, "{scenario}");
    }
    assert!(
        side_calls > 0,
        "no recorded side call, so its arm is unproven"
    );
}
