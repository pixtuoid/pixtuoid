//! Claude Code subagent lifecycle (parallels the sibling `codex` module), its
//! wire the hermetic tier's recordings, `claude_code/fixtures/subagent*-hermetic/`
//! and `workflow-hermetic/`: each child ends on its CLI's record of its run.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use pixtuoid_core::AgentId;
use pixtuoid_core::harness::{Drive, FileKind, Fold, WireBody, WireLine};
use pixtuoid_core::source::AgentEvent;
use pixtuoid_core::source::claude_code::SOURCE_NAME as SRC;

/// The watcher's first sight of a transcript, before any line of it decodes.
const FIRST_SIGHT: [WireLine; 0] = [];

fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)
}

/// The subagent's own transcript lands after its parent's `Agent` dispatch,
/// and the watcher's first sight derives its parent from the `/subagents/`
/// path; the parent's `SessionEnd` then takes it out too.
#[test]
fn cc_subagent_links_renames_and_cascades_on_parent_exit() {
    let children = recorded("subagent-hermetic").children;
    let [child_transcript] = &children[..] else {
        panic!("one child's transcript: {children:?}");
    };
    let child_lines = super::captures::fixture_lines(child_transcript);
    let named = child_lines
        .iter()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l.as_str()).ok())
        .find_map(|v| v["attributionAgent"].as_str().map(str::to_owned))
        .expect("the child names its agent");
    let hook_lines = super::captures::fixture_lines(&recorded_hooks());
    let wire: Vec<serde_json::Value> = hook_lines
        .iter()
        .map(|l| serde_json::from_str(l.as_str()).expect("valid hook json"))
        .collect();
    let at = |event: &str| {
        wire.iter()
            .position(|v| v["hook_event_name"] == event)
            .unwrap_or_else(|| panic!("the recording has a {event}"))
    };
    let (start, dispatch, end) = (at("SessionStart"), at("PreToolUse"), at("SessionEnd"));
    let (hooks, mut fold) = (Drive::hooks(), Fold::default());
    fold.feed(&hooks, &hook_lines[start..=dispatch], t0());
    let root = fold
        .driven()
        .root()
        .expect("the recording starts a session");

    fold.feed(&child_drive(), child_lines, t0());
    let child = fold
        .driven()
        .linked_child()
        .expect("the nested transcript registers a linked child")
        .0;
    let slot = &fold.driven().scene.agents[&child];
    assert_eq!(
        slot.parent_id,
        Some(root),
        "subagent linked to its parent via the /subagents/ path"
    );
    assert_eq!(
        &*slot.label, named,
        "attributionAgent renames the subagent sprite"
    );
    assert!(slot.exiting_at.is_none(), "and nothing has ended it yet");

    fold.feed(&hooks, &hook_lines[end..=end], t0());
    let d = fold.finish();
    d.assert_clean("claude-code subagent lifecycle");
    assert!(d.scene.agents[&root].exiting_at.is_some(), "parent exiting");
    assert!(
        d.scene.agents[&child].exiting_at.is_some(),
        "CC subagent cascades out with its parent"
    );
}

/// The recording's hook payloads, which every re-record re-keys, so each id
/// is read off them.
fn recorded_hooks() -> PathBuf {
    super::captures::scenario_dir(SRC, "subagent-hermetic")
        .join(pixtuoid_core::harness::HOOK_PAYLOADS)
}

/// The recording's `events` payloads, in file order.
fn recorded_lines(events: &[&str]) -> Vec<WireLine> {
    super::captures::fixture_lines(&recorded_hooks())
        .into_iter()
        .filter(|l| {
            serde_json::from_str::<serde_json::Value>(l.as_str()).expect("valid hook json")
                ["hook_event_name"]
                .as_str()
                .is_some_and(|e| events.contains(&e))
        })
        .collect()
}

/// The child the recording's SubagentStart registers, as its hooks key it.
fn hook_child() -> AgentId {
    Drive::hooks()
        .lines(recorded_lines(&["SubagentStart"]))
        .linked_child()
        .expect("SubagentStart registers a linked child")
        .0
}

/// A recording's transcripts: its root's, and each subagent's, nested under
/// its root's session as the watcher finds it.
struct Recorded {
    root: PathBuf,
    children: Vec<PathBuf>,
    /// Records its CLI writes of the children (a Workflow's journal).
    records: Vec<PathBuf>,
}

fn recorded(scenario: &str) -> Recorded {
    let dir = super::captures::scenario_dir(SRC, scenario);
    let (children, roots): (Vec<_>, Vec<_>) = (pixtuoid_core::harness::transcripts_in(SRC, &dir))
        .into_iter()
        .partition(|t| is_child(t));
    let records = (pixtuoid_core::harness::capture_files_under(SRC, &dir).into_iter())
        .filter(|f| Drive::transcript_at(SRC, f).is_some_and(|d| d.kind() == FileKind::Records))
        .collect();
    let [root] = &roots[..] else {
        panic!("{scenario}: one root's transcript: {roots:?}");
    };
    Recorded {
        root: root.clone(),
        children,
        records,
    }
}

/// Whether a file is a subagent's transcript: a session's whose path names a
/// parent.
fn is_child(file: &std::path::Path) -> bool {
    drive(file).kind() == FileKind::Session
        && pixtuoid_core::harness::detect_parent_id(file, SRC).is_some()
}

fn drive(transcript: &std::path::Path) -> Drive {
    Drive::transcript_at(SRC, transcript).expect("claude-code has a line decoder")
}

/// The recording's child transcript, read as the watcher reads it.
fn child_drive() -> Drive {
    let children = recorded("subagent-hermetic").children;
    let [child] = &children[..] else {
        panic!("one child's transcript: {children:?}");
    };
    drive(child).seeded()
}

/// The agent a transcript keys.
fn keyed(transcript: &std::path::Path) -> AgentId {
    AgentId::from_parts(
        SRC,
        &pixtuoid_core::source::claude_code::cc_id_from_path(transcript),
    )
}

/// Whether each child's transcript among `files`, transcripts and records read
/// in order, left its child exiting; `None` for a child no slot holds.
fn children_exiting(files: &[&std::path::Path]) -> Vec<Option<bool>> {
    let mut fold = Fold::default();
    for t in files {
        let body = WireBody::read_recorded(t).expect("a committed recording");
        fold.feed_body(&drive(t).seeded(), &body, t0());
    }
    let d = fold.finish();
    d.assert_clean("claude-code transcripts");
    let is_root = |f: &&&std::path::Path| drive(f).kind() == FileKind::Session && !is_child(f);
    for root in files.iter().filter(is_root) {
        if let Some(slot) = d.scene.agents.get(&keyed(root)) {
            assert!(slot.exiting_at.is_none(), "a root has no transcript end");
        }
    }
    (files.iter().filter(|t| is_child(t)))
        .map(|t| {
            d.scene
                .agents
                .get(&keyed(t))
                .map(|s| s.exiting_at.is_some())
        })
        .collect()
}

/// A background child (CC's default) leaves on its run's notice, which its
/// idle root takes as a `user` row CC stamps for its own task.
#[test]
fn a_background_child_leaves_on_its_notice() {
    let r = recorded("subagent-hermetic");
    let [child] = &r.children[..] else {
        panic!("one child: {:?}", r.children);
    };
    let live = children_exiting(&[child]);
    assert!(
        live == [Some(false)],
        "the child's own lines end nothing: {live:?}"
    );
    let left = children_exiting(&[child, &r.root]);
    assert!(left == [Some(true)], "{left:?}");
}

/// A busy root takes its child's notice mid-turn, as a `queued_command`
/// attachment its own step's end delivers, and the child leaves on it.
#[test]
fn a_busy_parents_child_leaves_on_the_notice_it_takes_mid_turn() {
    let r = recorded("subagent-busy-parent-hermetic");
    let root = std::fs::read_to_string(&r.root).expect("a committed recording");
    assert!(
        root.lines().any(|l| l.contains("\"queued_command\"")),
        "the notice rides an attachment here"
    );
    let mut transcripts: Vec<&std::path::Path> = r.children.iter().map(PathBuf::as_path).collect();
    transcripts.push(&r.root);
    let left = children_exiting(&transcripts);
    assert!(left == [Some(true)], "{left:?}");
}

/// A foreground child, past the stop the seed's hook blocked, leaves with the
/// call that ran it, which its meta file names beside its transcript.
#[test]
fn a_foreground_child_leaves_with_the_call_that_ran_it() {
    let r = recorded("subagent-stop-hook-fg-hermetic");
    let [child] = &r.children[..] else {
        panic!("one child: {:?}", r.children);
    };
    assert!(
        pixtuoid_core::harness::meta_file_of(SRC, child).is_some_and(|m| m.is_file()),
        "its meta file is recorded beside it"
    );
    let live = children_exiting(&[child]);
    assert!(live == [Some(false)], "{live:?}");
    let left = children_exiting(&[child, &r.root]);
    assert!(left == [Some(true)], "{left:?}");
}

/// Esc while a foreground child streams fires no hook that names it; the
/// root's transcript ends the call that ran it, which ends the child.
#[test]
fn an_interrupted_foreground_child_leaves_with_the_call_that_ran_it() {
    let r = recorded("subagent-interrupt-hermetic");
    let [child] = &r.children[..] else {
        panic!("one child: {:?}", r.children);
    };
    let left = children_exiting(&[child, &r.root]);
    assert!(left == [Some(true)], "{left:?}");
}

/// Each recording whose seed's hook blocks its child's first stop holds the
/// child calling on past it, a call after a reply that calls nothing: what
/// `captures::no_child_calls_after_its_own_end` fails a decoder that ends the
/// child at that stop on. A re-record whose block missed would hold no such
/// call, and the scenario would test nothing.
#[test]
fn each_blocked_stop_is_recorded_as_a_call_after_the_childs_reply() {
    for scenario in [
        "subagent-stop-hook-hermetic",
        "subagent-stop-hook-fg-hermetic",
        "workflow-hermetic",
    ] {
        let r = recorded(scenario);
        let [child] = &r.children[..] else {
            panic!("{scenario}: one child: {:?}", r.children);
        };
        let calls: Vec<bool> = (super::captures::fixture_lines(child).iter())
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l.as_str()).ok())
            .filter(|v| v["type"] == "assistant")
            .map(|v| {
                (v["message"]["content"].as_array().into_iter().flatten())
                    .any(|block| block["type"] == "tool_use")
            })
            .collect();
        assert!(
            calls.windows(2).any(|w| !w[0] && w[1]),
            "{scenario}: no call after a reply: {calls:?}"
        );
    }
}

/// A Workflow run's agent, past the stop the seed's hook blocked, leaves on
/// its run's journal record of its result.
#[test]
fn a_workflow_agent_leaves_on_its_journal_result() {
    let r = recorded("workflow-hermetic");
    let [child] = &r.children[..] else {
        panic!("one agent: {:?}", r.children);
    };
    let [journal] = &r.records[..] else {
        panic!("one journal: {:?}", r.records);
    };
    let live = children_exiting(&[child, &r.root]);
    assert!(live == [Some(false)], "{live:?}");
    let left = children_exiting(&[child, &r.root, journal]);
    assert!(left == [Some(true)], "{left:?}");
}

/// The JSONL-registered child and its hook's start coalesce on one slot, which
/// its notice exits.
#[test]
fn a_jsonl_registered_child_exits_on_its_notice_with_no_twin() {
    let child = hook_child();
    let (hooks, mut fold) = (Drive::hooks(), Fold::default());
    fold.feed(&hooks, recorded_lines(&["SessionStart"]), t0());
    fold.feed(&child_drive(), FIRST_SIGHT, t0());
    assert!(
        fold.driven().scene.agents.contains_key(&child),
        "JSONL registered it"
    );
    fold.feed(&hooks, recorded_lines(&["SubagentStart"]), t0());
    let root = recorded("subagent-hermetic").root;
    let body = WireBody::read_recorded(&root).expect("a committed recording");
    fold.feed_body(&drive(&root).seeded(), &body, t0());
    let d = fold.finish();
    d.assert_clean("claude-code JSONL-registered subagent");
    assert!(
        d.scene
            .agents
            .get(&child)
            .expect("the hook events must coalesce onto the JSONL slot, not mint a twin")
            .exiting_at
            .is_some(),
        "its notice must exit the JSONL-registered subagent slot"
    );
    let bare = recorded_lines(&["SubagentStart"])
        .iter()
        .find_map(|l| {
            let v: serde_json::Value = serde_json::from_str(l.as_str()).expect("valid hook json");
            v["agent_id"].as_str().map(str::to_owned)
        })
        .expect("SubagentStart names its agent");
    assert!(
        !d.scene
            .agents
            .contains_key(&AgentId::from_parts(SRC, &bare)),
        "no bare-keyed phantom twin"
    );
}

/// #242: the child's start reordered after its notice registers nothing.
#[test]
fn a_childs_start_reordered_after_its_notice_does_not_mint_a_phantom() {
    let root = recorded("subagent-hermetic").root;
    let (hooks, mut fold) = (Drive::hooks(), Fold::default());
    fold.feed(&hooks, recorded_lines(&["SessionStart"]), t0());
    let body = WireBody::read_recorded(&root).expect("a committed recording");
    fold.feed_body(&drive(&root), &body, t0());
    let start = recorded_lines(&["SubagentStart"]);
    // Applied TWICE: the gate must not consume the tombstone.
    fold.feed(&hooks, start.iter().chain(&start), t0());
    let d = fold.finish();
    d.assert_clean("claude-code reordered subagent start");
    assert!(
        !d.scene.agents.contains_key(&hook_child()),
        "a SubagentStart reordered after its own notice must not register"
    );
    let parent = d
        .scene
        .agents
        .get(&d.root().expect("the recording starts a session"))
        .expect("parent untouched");
    assert!(
        parent.exiting_at.is_none(),
        "the child's tombstone must not affect the parent"
    );
}

#[test]
fn cc_hook_first_subagent_coalesces_with_later_jsonl_session_start() {
    let (hooks, mut fold) = (Drive::hooks(), Fold::default());
    fold.feed(
        &hooks,
        recorded_lines(&["SessionStart", "SubagentStart"]),
        t0(),
    );
    let (child, root) = fold
        .driven()
        .linked_child()
        .expect("SubagentStart registers a linked child");
    assert!(
        fold.driven().scene.agents.contains_key(&child),
        "hook registered it"
    );
    let count_before = fold.driven().scene.agents.len();

    fold.feed(&child_drive(), FIRST_SIGHT, t0());
    let d = fold.finish();
    d.assert_clean("claude-code hook-first subagent");
    assert_eq!(
        d.scene.agents.len(),
        count_before,
        "the JSONL SessionStart must coalesce (no twin sprite)"
    );
    assert_eq!(
        d.scene.agents[&child].parent_id,
        Some(root),
        "parent link survives the duplicate"
    );
}

/// The background child's own Read lands on the child, never the root, and the
/// child is the root's (#1701).
#[test]
fn a_recorded_background_childs_tools_land_on_the_child() {
    let lines = super::captures::fixture_lines(&recorded_hooks());
    let d = Drive::hooks().lines(lines);
    d.assert_clean("claude-code delegation hooks");
    let (child, root) = d.linked_child().expect("the run spawns a child");
    let tools_on = |id: AgentId| {
        d.events
            .iter()
            .filter(|e| {
                matches!(e, AgentEvent::ToolUseStart { agent_id, detail, .. }
                if *agent_id == id && !detail.as_ref().is_some_and(|t| t.is_task()))
            })
            .count()
    };
    assert_eq!(
        (tools_on(root), tools_on(child)),
        (0, 1),
        "root's tools, then the child's"
    );
    assert!(
        d.events
            .iter()
            .any(|e| matches!(e, AgentEvent::SessionEnd { agent_id, .. } if *agent_id == root)),
        "the root's SessionStart and SessionEnd keep the session's own id"
    );
}

/// One message writes a line per content block, each with the whole message's
/// usage: in this recording, the thinking and the tool call of one reply.
#[test]
fn the_meter_is_the_sum_per_message_of_a_recorded_run() {
    let dir = super::captures::scenario_dir(SRC, "tool-run-hermetic");
    let transcript = pixtuoid_core::harness::transcript_in(SRC, &dir)
        .unwrap_or_else(|found| panic!("one recorded transcript, found {found:?}"));
    let body = WireBody::read_recorded(&transcript).expect("a committed recording");
    let text = std::str::from_utf8(body.as_bytes()).expect("a recording is UTF-8");

    let mut per_line = 0;
    let mut per_message = std::collections::BTreeMap::new();
    for line in text.lines() {
        let v: serde_json::Value = serde_json::from_str(line).expect("recorded JSON");
        if v["type"] != "assistant" {
            continue;
        }
        let fresh: u64 = [
            "input_tokens",
            "cache_creation_input_tokens",
            "output_tokens",
        ]
        .iter()
        .filter_map(|field| v["message"]["usage"][field].as_u64())
        .sum();
        let id = v["message"]["id"].as_str().expect("a recorded message id");
        assert!(!id.is_empty(), "the strip keeps what a decoder reads");
        per_line += fresh;
        per_message.insert(id.to_owned(), fresh);
    }
    let per_message: u64 = per_message.values().sum();
    assert!(
        per_message < per_line,
        "no message spans two lines here, so this recording proves nothing"
    );

    let driven = Drive::transcript_at(SRC, &transcript)
        .expect("a transcript source")
        .seeded()
        .body(&body);
    driven.assert_clean("claude-code tool run");
    let meter: u64 = driven.scene.agents.values().map(|a| a.tokens_used).sum();
    assert_eq!(meter, per_message);
}

/// A session that saves no transcript names its model in its hooks alone, its
/// `SessionStart`'s and then its switch's, which the slot follows.
#[test]
fn a_recorded_session_with_no_transcript_follows_its_switch() {
    let hooks = super::captures::scenario_dir(SRC, "model-switch-hermetic")
        .join(pixtuoid_core::harness::HOOK_PAYLOADS);
    let lines = super::captures::fixture_lines(&hooks);
    let named = |event: &str, key: &str| -> String {
        lines
            .iter()
            .map(|l| {
                serde_json::from_str::<serde_json::Value>(l.as_str()).expect("valid hook json")
            })
            .find(|v| v["hook_event_name"] == event)
            .and_then(|v| v[key].as_str().map(str::to_owned))
            .unwrap_or_else(|| panic!("the recording's {event} names its {key}"))
    };
    let (started, switched) = (
        named("SessionStart", "model"),
        named("PostModelSwitch", "to_model"),
    );
    assert_ne!(
        started, switched,
        "precondition: the switch changes the model"
    );
    let driven = Drive::hooks().lines(lines);
    driven.assert_clean("claude-code model switch");
    let models: Vec<_> = driven
        .scene
        .agents
        .values()
        .map(|a| a.model.as_deref())
        .collect();
    assert_eq!(models, [Some(switched.as_str())]);
}
