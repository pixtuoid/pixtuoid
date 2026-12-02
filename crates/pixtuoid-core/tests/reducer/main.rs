mod activity;
mod child_ledger;
mod display;
mod lifecycle;
mod liveness;
mod snapshot;
mod tasks;
mod today;

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use pixtuoid_core::AgentId;
use pixtuoid_core::source::{AgentEvent, RequestKeys, Transport};
use pixtuoid_core::state::SceneState;
use pixtuoid_core::state::reducer::Reducer;

/// The suppression tests' source: its subagents' hooks arrive under the
/// parent's key, naming no child.
const UNNAMED_CHILD_HOOKS: &str = "kimi";

fn start(reducer: &mut Reducer, scene: &mut SceneState, id: AgentId) {
    start_at(reducer, scene, id, SystemTime::now());
}

fn start_as(reducer: &mut Reducer, scene: &mut SceneState, id: AgentId, source: &str) {
    start_as_at(reducer, scene, id, source, SystemTime::now());
}

/// [`start`] at `at`, for a test whose other events run at fixed instants:
/// the wall clock would make its verdict turn on the date.
fn start_at(reducer: &mut Reducer, scene: &mut SceneState, id: AgentId, at: SystemTime) {
    start_as_at(reducer, scene, id, "claude-code", at);
}

fn start_as_at(
    reducer: &mut Reducer,
    scene: &mut SceneState,
    id: AgentId,
    source: &str,
    at: SystemTime,
) {
    reducer.apply(
        scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: source.into(),
            session_id: "abc".into(),
            cwd: PathBuf::from("/"),
            parent_id: None,
        },
        at,
        Transport::Hook,
    );
}

/// A claude-code background child's end: its run's notice on its root's
/// transcript, as CC writes one for an idle root
/// (`claude_code/fixtures/subagent-hermetic`).
fn cc_notice(r: &mut Reducer, scene: &mut SceneState, sid: &str, agent: &str, at: SystemTime) {
    let text = format!(
        "<task-notification>\n<task-id>{agent}</task-id>\n<status>completed</status>\n\
         </task-notification>"
    );
    let line = serde_json::json!({"type": "user", "timestamp": "2026-11-30T18:04:29.468Z",
        "origin": {"kind": "task-notification", "producer": "session-task"},
        "message": {"role": "user", "content": text}});
    let transcript = format!("/p/{sid}.jsonl");
    let decode = pixtuoid_core::source::claude_code::decode_cc_line;
    for ev in decode(&transcript, "claude-code", line) {
        r.apply(scene, ev, at, Transport::Jsonl);
    }
}

const HOOK_AND_TRANSCRIPT: &str = "omp";

/// The b1 tests' source: claude-code's caps, but a Task's drain arms b1.
const DRAIN_INFERRED: &str = "omp";

fn delegating_pair(
    r: &mut Reducer,
    scene: &mut SceneState,
    slug: &str,
    t0: SystemTime,
) -> (AgentId, AgentId) {
    delegating_pair_on(r, scene, slug, t0, DRAIN_INFERRED)
}

fn delegating_pair_on(
    r: &mut Reducer,
    scene: &mut SceneState,
    slug: &str,
    t0: SystemTime,
    source: &str,
) -> (AgentId, AgentId) {
    let parent = AgentId::from_parts(source, &format!("/p/{slug}.jsonl"));
    let child = AgentId::from_parts(source, &format!("/p/{slug}/subagents/agent-1.jsonl"));
    r.apply(
        scene,
        AgentEvent::SessionStart {
            agent_id: parent,
            source: source.into(),
            session_id: "p".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    r.apply(
        scene,
        AgentEvent::SessionStart {
            agent_id: child,
            source: source.into(),
            session_id: "c".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(parent),
        },
        t0 + Duration::from_millis(100),
        Transport::Jsonl,
    );
    (parent, child)
}

/// The `Identity` a hook decoder leads its activity with: a hook's one claim on
/// a session short of its start.
fn identity(r: &mut Reducer, scene: &mut SceneState, id: AgentId, source: &str, at: SystemTime) {
    r.apply(
        scene,
        AgentEvent::Identity {
            agent_id: id,
            source: source.into(),
            session_id: "s".into(),
            cwd: Some(PathBuf::from("/repo")),
            pid: None,
        },
        at,
        Transport::Hook,
    );
}

fn tool_use_start(
    r: &mut Reducer,
    scene: &mut SceneState,
    id: AgentId,
    tool_use_id: Option<&str>,
    detail: Option<&str>,
    at: SystemTime,
    tp: Transport,
) {
    r.apply(
        scene,
        AgentEvent::tool_use_start(id, tool_use_id.map(Into::into), detail.map(Into::into)),
        at,
        tp,
    );
}

fn tool_use_end(
    r: &mut Reducer,
    scene: &mut SceneState,
    id: AgentId,
    tool_use_id: Option<&str>,
    at: SystemTime,
    tp: Transport,
) {
    r.apply(
        scene,
        AgentEvent::ToolUseEnd {
            agent_id: id,
            tool_use_id: tool_use_id.map(Into::into),
        },
        at,
        tp,
    );
}

fn turn_end(r: &mut Reducer, scene: &mut SceneState, id: AgentId, at: SystemTime, tp: Transport) {
    r.apply(
        scene,
        AgentEvent::TurnEnd {
            agent_id: id,
            turn: None,
        },
        at,
        tp,
    );
}

fn turn_start_event(id: AgentId, k: &str) -> AgentEvent {
    AgentEvent::TurnStart {
        agent_id: id,
        turn: pixtuoid_core::state::TurnKey::Id(k.into()),
    }
}

fn keyed_turn_end_event(id: AgentId, k: &str) -> AgentEvent {
    AgentEvent::TurnEnd {
        agent_id: id,
        turn: Some(pixtuoid_core::state::TurnKey::Id(k.into())),
    }
}

fn user_action_request(
    r: &mut Reducer,
    scene: &mut SceneState,
    id: AgentId,
    reason: &str,
    at: SystemTime,
    tp: Transport,
) {
    r.apply(
        scene,
        AgentEvent::user_action_request(id, Some(reason.into()), RequestKeys::default()),
        at,
        tp,
    );
}

/// `user_action_request` with the wire-named gated call id (#951 approval rounds).
fn user_action_request_for(
    r: &mut Reducer,
    scene: &mut SceneState,
    id: AgentId,
    reason: &str,
    tool_use_id: Option<&str>,
    at: SystemTime,
    tp: Transport,
) {
    let mut keys = RequestKeys::default();
    keys.tool_use_id = tool_use_id.map(Into::into);
    r.apply(
        scene,
        AgentEvent::user_action_request(id, Some(reason.into()), keys),
        at,
        tp,
    );
}

fn proof_of_life(
    r: &mut Reducer,
    scene: &mut SceneState,
    id: AgentId,
    at: SystemTime,
    tp: Transport,
) {
    r.apply(scene, AgentEvent::ProofOfLife { agent_id: id }, at, tp);
}

fn sess_end(
    r: &mut Reducer,
    scene: &mut SceneState,
    id: AgentId,
    as_child: bool,
    at: SystemTime,
    tp: Transport,
) {
    r.apply(
        scene,
        AgentEvent::SessionEnd {
            agent_id: id,
            as_child,
        },
        at,
        tp,
    );
}
