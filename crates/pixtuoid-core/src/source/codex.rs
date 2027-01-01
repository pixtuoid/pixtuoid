//! Codex CLI source. Watches the Codex session transcript
//! (`~/.codex/sessions/**/rollout-<ts>-<UUID>.jsonl`) via `JsonlWatcher` for
//! the lifecycle signals the shared hook socket lacks: the turns, the calls'
//! starts, and the ends no `PostToolUse` reports.
//!
//! Coalescing: a root's hook `session_id` (a child's: its `agent_id`) ==
//! session_meta.id == filename UUID (verified), so both transports merge onto
//! one sprite.

use std::path::{Path, PathBuf};

use crate::source::decoder::DecodeResult as Result;
use serde_json::{Map, Value};

use crate::AgentId;
use crate::source::decoder::{
    HEAD_BYTES, HeadVerdict, Hook, Tools, asked, every_path_a_session, generic_tool_detail,
    hook_identity, hook_tool_id_key, hook_tool_name, non_empty, required,
};
use crate::source::registry::{
    Brackets, ChildEndInference, FocusChannel, HookDecoding, SourceCaps, SourceDescriptor,
    SourceKind, ToolIdKey, Transcript,
};
use crate::source::{AgentEvent, RequestKeys, Resolution};
use crate::state::TurnKey;

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::CodexSource;

/// The Codex source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "codex";

/// <https://github.com/openai/codex/tree/rust-v0.180.0/codex-rs/core/src/tools/handlers>, as its
/// rollout names them, since none of its hooks starts a call.
const TOOLS: Tools = Tools {
    // Each awaits its answer
    // (`codex-rs/core/src/tools/handlers/request_plugin_install.rs:256-263`,
    // `codex-rs/core/src/tools/handlers/request_user_input.rs:80-86`), and the
    // rollout leaves out the event that says so
    // (`codex-rs/rollout/src/policy.rs:227-228`), all at rust-v0.180.0.
    asking: &["request_plugin_install", "request_user_input"],
    // `multi_agent_v1`'s.
    dispatch: &["spawn_agent"],
    edit: &["apply_patch"],
    read: &[],
    search: &[],
    shell: &[CODE_MODE_TOOL, "exec_command", "write_stdin"],
    targets: &[],
};

pub(crate) const DESCRIPTOR: SourceDescriptor = SourceDescriptor {
    name: SOURCE_NAME,
    display_name: "Codex CLI",
    label_prefix: "cx",
    verified_version: "0.180.0",
    version_probe: Some(&["codex", "--version"]),
    home_env: Some(HOME_ENV),
    kind: SourceKind::Agent {
        transcript: Some(Transcript {
            line_decoder: decode_codex_line,
            // The rollout filename's trailing UUID (the stem also has a timestamp).
            id_from_path: codex_id_from_path,
            classifier: every_path_a_session,
            head_filter: Some(codex_head),
            meta_file: None,
            cwd_extractor: extract_codex_cwd,
            parent_extractor: Some(extract_codex_parent),
            #[cfg(feature = "native")]
            native: native::TRANSCRIPT,
        }),
        hook: Some(HookDecoding::Shared {
            tool_id_key: ToolIdKey::ToolUse,
            // Its arms and why: `decode_codex_hook_custom`.
            extend: decode_codex_hook_custom,
            cross_fired: None,
        }),
        caps: SourceCaps {
            // A kill or crash fires no `SessionEnd`, which is teardown-only (#710),
            // and the open-fd probe enumerates nothing off macOS/Linux (`fd_probe`).
            exits_can_go_unseen: true,
            // Core runs `UserPromptSubmit` on every user input, whichever frontend
            // drives it (`codex-rs/core/src/hook_runtime.rs:709-741` at rust-v0.172.0),
            // and the rollout opens each turn with `task_started`
            // (`codex/fixtures/two-turn-hermetic`) for a session no hook reaches.
            re_registers_each_turn: true,
            delegations_are_hook_silent: false,
            // `spawn_agent` returns at launch
            // (`codex-rs/core/src/tools/handlers/multi_agents/spawn.rs:217-220`),
            // a blocking hook continues a child's turn past its SubagentStop
            // (`codex-rs/core/src/session/turn.rs:852-894`), and its rollout's
            // turn end follows the hooks (`codex-rs/core/src/tasks/mod.rs:1059-1097`).
            // Codex's own status reads a completed turn as the child done and
            // its next start as it running again, but keeps an interrupted
            // child unfinished (`codex-rs/core/src/agent/status.rs:6-31`); a
            // `TurnEnd` carries no reason, so that child leaves until its next
            // start brings it back. An ephemeral child writes no rollout
            // (`codex-rs/exec/src/cli.rs:63-65`, its config its parent's,
            // `codex-rs/core/src/agent/child_config.rs:144-146`), so it ends with
            // its root or the short idle reap; all at rust-v0.172.0.
            child_end_inference: ChildEndInference::OwnTurnEnd,
            brackets_turns: Some(Brackets::OneStream),
            // An asking call holds alone (`codex-rs/core/src/tools/parallel.rs:347-358`)
            // the lock its model response's direct calls share
            // (`codex-rs/core/src/session/turn.rs:2107-2111`) or the one for calls
            // cells make during it
            // (`codex-rs/core/src/tools/code_mode/delegate.rs:208-218`), and a
            // call's pre-use hook fires inside its lock
            // (`codex-rs/core/src/tools/registry.rs:950`). A cell holds the first
            // alone too (`codex-rs/tools/src/tool_executor.rs:135-137`), and
            // neither its call, a `wait` nor the response ends while a question is
            // open (`codex-rs/core/src/tools/code_mode/execute_handler.rs:153`,
            // `codex-rs/core/src/tools/code_mode/wait_handler.rs:212`,
            // `codex-rs/core/src/session/turn.rs:4163-4181`). Only a cell that
            // yielded breaks this: it can ask after the model went on, or have a
            // call on another lock than a question's. The default mode refuses
            // every question unless a feature is on
            // (`codex-rs/tools/src/tool_config.rs:6-15`), and a failed call fires
            // no `PostToolUse` (`codex-rs/core/src/tools/registry.rs:1132-1136`);
            // all at rust-v0.180.0.
            asking_calls_run_alone: true,
        },
        tools: &TOOLS,
        focus: FocusChannel::TranscriptProbe,
    },
    #[cfg(feature = "native")]
    native: native::NATIVE,
};

/// Trailing canonical UUID (`8-4-4-4-12`) of a `rollout-<ts>-<UUID>.jsonl`
/// filename. Equals the hook payload's `session_id`, so hook and JSONL events
/// coalesce. Falls back to the full stem if no trailing UUID is present.
pub(crate) fn codex_id_from_path(path: &Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    // `.get()` (not `&stem[..]`): this runs on every file under the watched
    // tree, and a byte split landing mid-codepoint would panic.
    let tail = stem.get(stem.len().saturating_sub(36)..).unwrap_or("");
    if is_uuid(tail) {
        tail.to_string()
    } else {
        stem.to_string()
    }
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, &c)| match i {
            8 | 13 | 18 | 23 => c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// The `session_meta` field naming a child rollout's parent.
const PARENT_THREAD_ID: &str = "parent_thread_id";

/// The field naming the turn on codex's rollout payloads and hooks.
const TURN_ID: &str = "turn_id";

/// Codex's source-specific hook arms: [`decode_call_hook`]'s, around a call
/// and a stop, `SubagentStart`, which changes the event's SUBJECT to a child's
/// AgentId, and `UserPromptSubmit`, which names its turn; every other session
/// event falls through to the shared arms, a child's under its own id.
pub(crate) fn decode_codex_hook_custom(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    use crate::source::decoder::{shared_hook_arms, subagent_fired, subagent_id, subagent_start};
    use crate::source::registry::descriptor_for;
    let call_hook = |kind| decode_call_hook(hook, kind).map(Some);
    match hook.event {
        // The subagent owns a SEPARATE rollout (filename UUID == this payload's
        // `agent_id`, as `codex/fixtures/subagent-hermetic`
        // records). Keying the child on `agent_id` coalesces with that
        // rollout and joins the parent's scope tree (cascade / liveness /
        // readiness).
        "SubagentStart" => subagent_start(hook, str::to_owned).map(Some),
        // A prompt names its turn
        // (`codex-rs/core/src/hook_runtime.rs:800-802` at rust-v0.180.0), and
        // can arrive before the watcher reads the earlier turn's end, which then
        // can't end a child mid-turn, nor a wait the new turn runs.
        "UserPromptSubmit" => {
            let evs = match subagent_fired(hook, str::to_owned)? {
                None => shared_hook_arms(hook, descriptor_for(SOURCE_NAME))?,
                child => child,
            };
            let agent_id = AgentId::from_parts(SOURCE_NAME, fired_by(hook)?);
            let named =
                turn_of(hook.obj, hook.event).map(|turn| AgentEvent::TurnNamed { agent_id, turn });
            Ok(evs.map(|evs| evs.into_iter().chain(named).collect()))
        }
        // A child's `Stop`, which names its child
        // (`codex-rs/hooks/src/schema.rs:607-623` at rust-v0.172.0); its turn's
        // end in its own rollout ends it (`ChildEndInference::OwnTurnEnd`).
        "SubagentStop" => subagent_id(hook)
            .and_then(|_| decode_call_hook(hook, CallHook::Stop))
            .map(Some),
        "PreToolUse" => call_hook(CallHook::PreToolUse),
        "PostToolUse" => call_hook(CallHook::PostToolUse),
        "PermissionRequest" => call_hook(CallHook::PermissionRequest),
        "Stop" => call_hook(CallHook::Stop),
        // A child's other events name it in `agent_id` beside the root's
        // `session_id`; a root's name none (`codex-rs/hooks/src/schema.rs:280-286`,
        // `codex-rs/core/src/hook_runtime.rs:1089-1108` at rust-v0.172.0).
        _ => subagent_fired(hook, str::to_owned),
    }
}

/// The hooks [`decode_call_hook`] decodes, so it has an arm for each and for
/// no other.
#[derive(Clone, Copy)]
enum CallHook {
    PreToolUse,
    PostToolUse,
    PermissionRequest,
    Stop,
}

/// The session that fired `hook`: the subagent it names, else the root.
fn fired_by<'a>(hook: &Hook<'a>) -> Result<&'a str> {
    match non_empty(hook.obj, crate::source::decoder::SUBAGENT_ID) {
        Some(child) => Ok(child),
        None => hook.session(),
    }
}

/// The hooks around a call and a stop, on the session that fired one. `PreToolUse`
/// fires only for a tool with a pre-use payload, and `PostToolUse` only on a
/// success whose tool has a post-use payload (`codex-rs/core/src/tools/registry.rs:1178`,
/// `:142-149`, `:1030-1037` at rust-v0.172.0), so the rollout's call is the
/// item, and its output the one end of a call no `PostToolUse` reports.
fn decode_call_hook(hook: &Hook<'_>, kind: CallHook) -> Result<Vec<AgentEvent>> {
    let (obj, event) = (hook.obj, hook.event);
    let session_id = fired_by(hook)?;
    let agent_id = AgentId::from_parts(SOURCE_NAME, session_id);
    let turn = turn_of(obj, event);
    let identity = || hook_identity(agent_id, SOURCE_NAME, session_id, obj);
    let tool_id_key = hook_tool_id_key(crate::source::registry::descriptor_for(SOURCE_NAME));
    let call =
        || required(SOURCE_NAME, event, tool_id_key, |k| non_empty(obj, k)).map(str::to_owned);
    let tool_name = || hook_tool_name(obj, SOURCE_NAME, event);
    Ok(match kind {
        CallHook::PreToolUse => {
            let mut evs = vec![identity()];
            if let Some(tool_use_id) = call() {
                let tool_name = tool_name();
                // Not the rollout's call: a code-mode cell's nested one never reaches it.
                let wait = tool_name.as_deref().and_then(|tool| {
                    let keys = RequestKeys {
                        turn: turn.clone(),
                        ..RequestKeys::ended_by(Some(&tool_use_id))
                    };
                    asked(SOURCE_NAME, agent_id, tool, keys, None)
                });
                evs.push(AgentEvent::ToolUsePending {
                    agent_id,
                    tool_use_id,
                    tool_name,
                    turn,
                    // A patch codex takes out of a shell command: no `PostToolUse`
                    // reports it failed, and the rollout holds the command alone
                    // (`codex-rs/hooks/src/schema.rs:300-302` at rust-v0.180.0).
                    parent_tool_use_id: non_empty(obj, "parent_tool_use_id").map(str::to_owned),
                });
                evs.extend(wait);
            }
            evs
        }
        CallHook::PostToolUse => {
            let ran = call().map(|c| AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id: Some(c),
            });
            [identity()].into_iter().chain(ran).collect()
        }
        // The rollout never persists an approval (`codex-rs/rollout/src/policy.rs:225-256`),
        // so this is its only signal. A `write_stdin` prompt names its own call
        // (`codex-rs/core/src/tools/approvals.rs:223-249`), which no `PreToolUse`
        // announces. The hook runs before codex picks who decides, and doesn't
        // say who (`:628-650`), all at rust-v0.180.0.
        CallHook::PermissionRequest => vec![
            identity(),
            AgentEvent::user_action_request(
                agent_id,
                Some("permission".into()),
                RequestKeys {
                    tool_use_id: obj
                        .get("tool_input")
                        .and_then(Value::as_object)
                        .and_then(|input| non_empty(input, "approval_id"))
                        .map(str::to_owned),
                    tool_name: tool_name(),
                    turn,
                    reviewer_may_decide: true,
                    ..RequestKeys::default()
                },
            ),
        ],
        // A stop, a root's `Stop` or a child's `SubagentStop`
        // (`codex-rs/core/src/hook_runtime.rs:383-421`), runs only with no
        // follow-up pending, yet a blocking hook continues the turn
        // (`codex-rs/core/src/session/turn.rs:852-894` at rust-v0.172.0): it
        // answers the turn's requests, and ends nothing.
        CallHook::Stop => turn
            .map(|turn| AgentEvent::UserActionResolved {
                agent_id,
                by: Resolution::Turn(turn),
            })
            .into_iter()
            .collect(),
    })
}

/// The turn a hook or rollout payload names; codex stamps every one, a hook's
/// by its schema (`codex-rs/hooks/src/schema.rs:1111-1181`) and a rollout
/// bracket's from the same `sub_id` (`codex-rs/core/src/session/mod.rs:2730-2738`,
/// `codex-rs/core/src/tasks/mod.rs:1059-1097`), at rust-v0.172.0, so a missing
/// one is drift.
fn turn_of(obj: &Map<String, Value>, event: &str) -> Option<TurnKey> {
    required(SOURCE_NAME, event, TURN_ID, |k| non_empty(obj, k)).map(|t| TurnKey::Id(t.into()))
}

/// `payload.cwd`, on the head `session_meta` and each `turn_context`.
pub(crate) fn extract_codex_cwd(v: &Value) -> Option<PathBuf> {
    non_empty(v.get("payload")?.as_object()?, "cwd").map(PathBuf::from)
}

/// A thread-spawned child's rollout names its parent on the head
/// `session_meta` line, beside the cwd
/// (`codex-rs/protocol/src/protocol.rs:3262` at rust-v0.163.0); its flat path
/// names none.
pub(crate) fn extract_codex_parent(v: &Value) -> Option<String> {
    v.get("payload")?
        .get(PARENT_THREAD_ID)?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The name codex saves its own reviewer's sessions under
/// (`codex-rs/ext/guardian-reviewer/src/session.rs:8`,
/// `codex-rs/core/src/thread_manager.rs:3381-3391` at rust-v0.180.0).
const REVIEWER: &str = "guardian";

/// Refuses the rollout of codex's own reviewer, a model that decides approvals:
/// it names the session it reviews as its parent, which delegated nothing to it.
fn codex_head(head: &[u8]) -> HeadVerdict {
    let Some(first) = crate::source::admit::records(head).flatten().next() else {
        // A first line that fills the head is taken for a session's: it saves the
        // tools an app-server client passed, however many
        // (`codex-rs/core/src/session/session.rs:1264-1268`), and a reviewer starts
        // with none (`codex-rs/core/src/thread_manager.rs:567`,
        // `codex-rs/core/src/codex_delegate.rs:167`, all at rust-v0.180.0). Only a
        // policy prompt as long, saved there too, would let one in.
        return if head.len() < HEAD_BYTES {
            HeadVerdict::Undecided
        } else {
            HeadVerdict::Admits
        };
    };
    let source = &first["payload"]["source"];
    if source["subagent"]["other"] == REVIEWER {
        HeadVerdict::Refuses
    } else {
        HeadVerdict::Admits
    }
}

pub(crate) const EVENT_MSG: &str = "event_msg";
pub(crate) const RESPONSE_ITEM: &str = "response_item";
pub(crate) const TURN_CONTEXT: &str = "turn_context";

/// The rollout inners, grouped BY BEHAVIOUR: each group is the matcher (the
/// arms below guard on `contains`).
const EM_TURN_START: &[&str] = &["task_started"];
const EM_TURN_END: &[&str] = &["task_complete", "turn_aborted"];
const EM_TOKENS: &[&str] = &["token_count"];
const EM_SETTINGS: &[&str] = &["thread_settings_applied"];

const RI_TOOL_START: &[&str] = &["function_call", "custom_tool_call"];
const RI_CALL_OUTPUT: &str = "function_call_output";
const RI_CUSTOM_OUTPUT: &str = "custom_tool_call_output";
const RI_CALL_END: &[&str] = &[RI_CALL_OUTPUT, RI_CUSTOM_OUTPUT];
/// The call an output answers. Optional on a `function_call_output`, which
/// codex also writes for a host-delivered output that answers no call
/// (`codex-rs/protocol/src/models.rs:1151-1153` at `rust-v0.163.0`), and
/// required on a `custom_tool_call_output` (`:1195`).
const CALL_ID: &str = "call_id";

/// Decode one rollout line: the turns' brackets and the items, each keyed by
/// the wire's own id.
pub(crate) fn decode_codex_line(transcript_path: &str, source: &str, v: Value) -> Vec<AgentEvent> {
    let agent_id = AgentId::from_parts(source, &codex_id_from_path(Path::new(transcript_path)));
    let Some(obj) = v.as_object() else {
        return vec![];
    };
    let outer = obj.get("type").and_then(|s| s.as_str()).unwrap_or("");
    let payload = obj.get("payload").and_then(|p| p.as_object());
    let inner = payload
        .and_then(|p| p.get("type"))
        .and_then(|s| s.as_str())
        .unwrap_or("");

    // The turns ride the rollout, which is complete and in order; their keys
    // are `sub_id` (`codex-rs/core/src/tasks/mod.rs:848-850` at rust-v0.164.0).
    let turn = || payload.and_then(|p| turn_of(p, inner));
    match (outer, inner) {
        (EVENT_MSG, i) if EM_TURN_START.contains(&i) => turn()
            .map(|turn| AgentEvent::TurnStart { agent_id, turn })
            .into_iter()
            .collect(),
        // `custom_tool_call` is the SAME item under codex's custom-tool API and is
        // what a modern session serializes — `a_custom_tool_call_is_a_tool_call`.
        (RESPONSE_ITEM, i) if RI_TOOL_START.contains(&i) => {
            vec![codex_tool_start(agent_id, i, payload)]
        }
        // A call's output ends it, answering a request that holds it: a
        // refused call gets no `PostToolUse`, so this is its only end.
        (RESPONSE_ITEM, i) if RI_CALL_END.contains(&i) => {
            let read = |k| payload.and_then(|p| non_empty(p, k));
            let call = if i == RI_CUSTOM_OUTPUT {
                required(SOURCE_NAME, i, CALL_ID, read)
            } else {
                read(CALL_ID)
            };
            call.map(|c| AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id: Some(c.to_owned()),
            })
            .into_iter()
            .collect()
        }
        (EVENT_MSG, i) if EM_TURN_END.contains(&i) => vec![match turn() {
            Some(turn) => AgentEvent::keyed_turn_end(agent_id, turn),
            None => AgentEvent::turn_end(agent_id),
        }],
        // `last_token_usage` is the reading; the cumulative twin
        // `total_token_usage` only names it, since the reducer accumulates
        // deltas and summing a running total would double-count. codex's
        // `input_tokens` INCLUDES the cached share, so fresh input
        // = input − cached, saturating because upstream reporting quirks must
        // not wrap. `output_tokens` already holds `reasoning_output_tokens` (both:
        // https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/codex-api/src/sse/responses.rs#L905-L931).
        (EVENT_MSG, i) if EM_TOKENS.contains(&i) => {
            let last = payload
                .and_then(|p| p.get("info"))
                .and_then(|i| i.get("last_token_usage"))
                .and_then(|u| u.as_object());
            let fresh = last.map_or(0, |u| {
                let field = |k: &str| u.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
                field("input_tokens")
                    .saturating_sub(field("cached_input_tokens"))
                    .saturating_add(field("output_tokens"))
            });
            if fresh > 0 {
                // A `token_count` can resend its reading, and each new reading adds
                // to the running total (`codex-rs/protocol/src/protocol.rs:2534` at
                // rust-v0.166.0), so that total names it.
                let total = payload
                    .and_then(|p| p.get("info"))
                    .and_then(|i| i.get("total_token_usage"))
                    .and_then(|u| u.get("total_tokens"))
                    .and_then(Value::as_u64)
                    .filter(|total| *total > 0);
                vec![AgentEvent::Usage {
                    agent_id,
                    fresh_tokens: fresh,
                    reading_id: total.map(|total| total.to_string()),
                    copy_id: None,
                }]
            } else {
                vec![]
            }
        }
        // Where Codex itself takes a thread's folder from
        // (https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/state/src/extract.rs#L175-L184),
        // the last one: a resume elsewhere writes one and no second
        // `session_meta` (`core/src/session/mod.rs:2075-2093` and
        // `rollout/src/recorder.rs:1043-1064` there), and a fork's own follows
        // the lines it copied from its parent (`core/src/session/mod.rs:2140-2149`).
        (EVENT_MSG, i) if EM_SETTINGS.contains(&i) => {
            required(SOURCE_NAME, i, "thread_settings", |k| {
                payload?.get(k)?.as_object()
            })
            .and_then(|settings| required(SOURCE_NAME, i, "cwd", |k| non_empty(settings, k)))
            .map(|cwd| AgentEvent::Cwd {
                agent_id,
                cwd: cwd.into(),
            })
            .into_iter()
            .collect()
        }
        // `turn_context` opens every turn carrying the model and, on reasoning
        // turns only, the effort — both RAW verbatim, last-seen-wins, so a
        // mid-session switch tracks. Absent effort ≠ downgrade: the reducer
        // only refreshes on Some.
        (TURN_CONTEXT, _) => {
            let field = |key| payload.and_then(|p| p.get(key));
            let model = field("model").and_then(Value::as_str);
            let effort = field("effort").and_then(Value::as_str);
            // Codex's own reviewer decides under both
            // (`codex-rs/ext/guardian-reviewer/src/routing.rs:63-71` at rust-v0.180.0).
            let reviewed = field("approvals_reviewer").is_some_and(|r| r == "auto_review")
                && field("approval_policy")
                    .is_some_and(|p| p == "on-request" || p.get("granular").is_some());
            let turn = reviewed
                .then(|| payload.and_then(|p| turn_of(p, TURN_CONTEXT)))
                .flatten();
            let decided = turn.map(|turn| AgentEvent::UserActionResolved {
                agent_id,
                by: Resolution::Reviewer(turn),
            });
            (AgentEvent::model_info(agent_id, model, effort).into_iter())
                .chain(decided)
                .collect()
        }
        _ => vec![],
    }
}

/// codex's code-mode tool: a JavaScript cell whose nested calls run inside it,
/// so the cell is the item (`codex-rs/code-mode-protocol/src/lib.rs:54` at
/// rust-v0.164.0).
const CODE_MODE_TOOL: &str = "exec";

/// Where a code-mode cell finds its nested tools, each named by a JavaScript
/// identifier (`codex-rs/code-mode-protocol/src/description.rs:25` at
/// rust-v0.164.0).
const CELL_TOOLS: &str = "tools.";

fn codex_tool_start(
    agent_id: AgentId,
    inner: &str,
    payload: Option<&Map<String, Value>>,
) -> AgentEvent {
    let field = |k: &str| payload.and_then(|p| p.get(k)).and_then(Value::as_str);
    let name = required(SOURCE_NAME, inner, "name", field).unwrap_or_default();
    let tool_use_id = required(SOURCE_NAME, inner, CALL_ID, |k| {
        payload.and_then(|p| non_empty(p, k))
    })
    .map(str::to_owned);
    AgentEvent::ToolUseStart {
        agent_id,
        tool_use_id,
        detail: Some(match name {
            CODE_MODE_TOOL => {
                generic_tool_detail(SOURCE_NAME, name, field("input").and_then(cell_tool))
            }
            _ => generic_tool_detail(SOURCE_NAME, name, None),
        }),
        copy_id: None,
    }
}

/// The first nested tool a code-mode cell calls by name, the informative part
/// of its source.
fn cell_tool(source: &str) -> Option<&str> {
    let mut rest = source;
    while let Some((_, after)) = rest.split_once(CELL_TOOLS) {
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
            .unwrap_or(after.len());
        if let Some(name) = after.get(..end).filter(|n| !n.is_empty()) {
            return Some(name);
        }
        rest = after;
    }
    None
}

/// The Codex home dir, matching codex's own precedence, `find_codex_home`
/// (<https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/utils/home-dir/src/lib.rs#L13-L63>):
/// `CODEX_HOME` when set, else `<home>/.codex`, the home being `dirs::home_dir`'s, so
/// [`dirs_home_dir`](crate::platform::dirs_home_dir).
/// The installer reads Codex's `config.toml` through here too, so the watched
/// sessions root and the plugin state it reads can never disagree.
///
/// Not mirrored: upstream `canonicalize`s the ENV value (`#L43-L49`; the default
/// branch it leaves alone) — the inverse scoping of [`super::grok::grok_home`]'s.
/// Unobservable for an absolute value, for the same reason; a relative one
/// resolves against each process's own cwd, which `warn_if_relative_override`
/// warns of.
///
/// # Errors
///
/// Upstream's own: [`CodexHomeUnresolved::NotADirectory`] for a set `CODEX_HOME`
/// that is no directory (`#L24-L51`), and [`CodexHomeUnresolved::NoHome`] with
/// neither (`#L2`, `#L53-L58`).
pub fn codex_home() -> std::result::Result<PathBuf, CodexHomeUnresolved> {
    resolve_codex_home(
        crate::platform::path_env(HOME_ENV)
            .map(|d| crate::platform::warn_if_relative_override(HOME_ENV, d)),
        crate::platform::dirs_home_dir(),
    )
}

/// The variable that moves [`codex_home`], so the one its errors name.
pub const HOME_ENV: &str = "CODEX_HOME";

/// The variables [`codex_home`] resolves from on this platform, any one
/// enough, so the ones an unresolved-home error names.
pub fn codex_home_inputs() -> Vec<&'static str> {
    [HOME_ENV]
        .into_iter()
        .chain(crate::platform::DIRS_HOME_VAR)
        .collect()
}

/// Why [`codex_home`] names none: each is an error of codex's own.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.reason())]
pub enum CodexHomeUnresolved {
    /// No `CODEX_HOME`, and no home.
    NoHome,
    /// The set `CODEX_HOME`, which is no directory.
    NotADirectory(PathBuf),
}

impl CodexHomeUnresolved {
    /// Why a lookup under Codex's home names no path.
    pub(crate) fn reason(&self) -> &'static str {
        static NOT_A_DIRECTORY: std::sync::LazyLock<String> =
            std::sync::LazyLock::new(|| format!("{HOME_ENV} is no directory"));
        match self {
            Self::NoHome => crate::platform::NO_HOME,
            Self::NotADirectory(_) => &NOT_A_DIRECTORY,
        }
    }
}

/// Pure precedence core, separated so it's unit-testable without env mutation.
fn resolve_codex_home(
    codex_home_env: Option<PathBuf>,
    home: Option<PathBuf>,
) -> std::result::Result<PathBuf, CodexHomeUnresolved> {
    match codex_home_env {
        Some(p) if p.is_dir() => Ok(p),
        Some(p) => Err(CodexHomeUnresolved::NotADirectory(p)),
        None => Ok(home.ok_or(CodexHomeUnresolved::NoHome)?.join(".codex")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::decoder::{test_decode, test_hook};

    #[test]
    fn codex_home_uses_env_when_it_points_at_an_existing_dir() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            resolve_codex_home(Some(tmp.path().to_path_buf()), None),
            Ok(tmp.path().to_path_buf())
        );
    }

    #[test]
    fn codex_home_is_dot_codex_when_env_unset() {
        let home = Some(PathBuf::from("/home/u"));
        let expected = Ok(PathBuf::from("/home/u").join(".codex"));
        assert_eq!(resolve_codex_home(None, home), expected);
        assert_eq!(
            resolve_codex_home(None, None),
            Err(CodexHomeUnresolved::NoHome)
        );
    }

    #[test]
    fn a_set_codex_home_that_is_no_dir_is_not_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing");
        let home = Some(PathBuf::from("/home/u"));
        assert_eq!(
            resolve_codex_home(Some(missing.clone()), home),
            Err(CodexHomeUnresolved::NotADirectory(missing))
        );
    }

    #[cfg(windows)]
    #[test]
    fn codex_s_default_home_is_the_known_profile_whatever_userprofile_says() {
        let spoof = tempfile::tempdir().unwrap();
        temp_env::with_vars(
            [
                ("CODEX_HOME", None),
                ("USERPROFILE", Some(spoof.path().as_os_str())),
            ],
            || {
                let profile = crate::platform::dirs_home_dir().expect("Windows profile folder");
                assert_eq!(codex_home(), Ok(profile.join(".codex")));
                assert!(codex_home().is_ok_and(|home| !home.starts_with(spoof.path())));
            },
        );
    }
    use serde_json::json;

    /// Every name in a behaviour group reaches a real arm, and one outside them
    /// reaches none.
    #[test]
    fn each_rollout_inner_reaches_an_arm() {
        let drive = |outer: &str, inner: &str| {
            let v = json!({
                "type": outer,
                "payload": {"type": inner, "turn_id": "t1", "cwd": "/r",
                            "name": "bash", "call_id": "c1", "arguments": "{}",
                            "model": "gpt-5.6-sol", "effort": "xhigh",
                            "info": {"last_token_usage": {"input_tokens": 1}},
                            "thread_settings": {"cwd": "/r"}},
            });
            !decode_codex_line("/p/rollout-2026-07-10-abc.jsonl", "codex", v).is_empty()
        };
        for inner in [EM_TURN_START, EM_TURN_END, EM_TOKENS, EM_SETTINGS].concat() {
            assert!(
                drive(EVENT_MSG, inner),
                "event_msg/{inner} must reach an arm"
            );
        }
        for inner in [RI_TOOL_START, RI_CALL_END].concat() {
            assert!(
                drive(RESPONSE_ITEM, inner),
                "response_item/{inner} must reach an arm",
            );
        }
        assert!(
            drive(TURN_CONTEXT, "anything"),
            "turn_context matches on `_`"
        );
        assert!(
            !drive(EVENT_MSG, "turn_paused"),
            "an unread inner reaches none"
        );
        assert!(
            !drive("session_meta", "task_started"),
            "an unread outer reaches none"
        );
    }

    #[test]
    fn turn_context_surfaces_model_and_effort_verbatim() {
        let v = serde_json::json!({
            "type": "turn_context",
            "payload": {"turn_id": "t1", "cwd": "/r", "model": "gpt-5.6-sol", "effort": "xhigh"}
        });
        let evs = decode_codex_line("/p/rollout-2026-07-10-abc.jsonl", "codex", v);
        assert!(
            evs.iter().any(
                |e| matches!(e, AgentEvent::ModelInfo { model: Some(m), effort: Some(f), .. }
                if m == "gpt-5.6-sol" && f == "xhigh")
            ),
            "turn_context must surface model+effort, got {evs:?}"
        );
        let v = serde_json::json!({
            "type": "turn_context",
            "payload": {"turn_id": "t2", "cwd": "/r", "model": "gpt-5.5"}
        });
        let evs = decode_codex_line("/p/rollout-2026-07-10-abc.jsonl", "codex", v);
        assert!(
            evs.iter().any(|e| matches!(e, AgentEvent::ModelInfo { model: Some(m), effort: None, .. } if m == "gpt-5.5")),
            "got {evs:?}"
        );
        let v = serde_json::json!({"type": "turn_context", "payload": {"turn_id": "t3"}});
        assert!(decode_codex_line("/p/rollout-2026-07-10-abc.jsonl", "codex", v).is_empty());
    }

    #[test]
    fn is_uuid_requires_length_dashes_and_hex() {
        assert!(is_uuid("0196fdb2-99d1-7db2-9ded-93a4a0d4a90e"));
        for bad in [
            "",
            "abc",
            "0196fdb299d17db29ded93a4a0d4a90e",
            "0196fdb2-99d1-7db2-9ded-93a4a0d4a90ez",
            "0196fdb2x99d1-7db2-9ded-93a4a0d4a90e",
            "0196fdb2-99d1-7db2-9ded-93a4a0d4a90g",
        ] {
            assert!(!is_uuid(bad), "{bad:?} must not read as a UUID");
        }
    }

    #[test]
    fn subagent_hooks_with_empty_ids_are_err_not_fallthrough() {
        // A child's stop keys on the child alone, so only a start reads the root.
        let event = "SubagentStart";
        let no_session = json!({"hook_event_name": event, "agent_id": "child"});
        let mut err = None;
        let logs = crate::test_capture::capture_logs(|| {
            err = test_decode(SOURCE_NAME, &no_session).err();
        });
        assert!(
            matches!(
                &err,
                Some(crate::source::decoder::DecodeError::Missing {
                    context: Some(context),
                    field: "session_id",
                    ..
                }) if context == event
            ),
            "{event} without session_id must Err naming it in {event}, got {err:?}"
        );
        let fields = [("event", event), ("field", "session_id")];
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &fields
            ),
            "{fields:?} in\n{logs}"
        );
        for event in ["SubagentStart", "SubagentStop"] {
            let empty_child = json!({"hook_event_name": event, "session_id": "s", "agent_id": ""});
            let decoded = test_decode(SOURCE_NAME, &empty_child);
            assert!(
                matches!(
                    decoded,
                    Err(crate::source::decoder::DecodeError::Missing {
                        field: crate::source::decoder::SUBAGENT_ID,
                        ..
                    })
                ),
                "{event} with empty agent_id must err naming it, got {decoded:?}"
            );
        }
    }

    /// A start a child fires itself names its root only to parent it, so one
    /// without its root still registers the child, unparented and
    /// breadcrumbed.
    #[test]
    fn a_child_fired_start_without_its_root_registers_and_breadcrumbs() {
        let v = json!({"hook_event_name": "UserPromptSubmit", "agent_id": "c"});
        let mut evs = None;
        let logs = crate::test_capture::capture_logs(|| {
            evs = Some(test_decode(SOURCE_NAME, &v).expect("decodes"));
        });
        let evs = evs.expect("ran");
        assert!(
            evs.iter().any(|e| matches!(e,
                AgentEvent::SessionStart { agent_id, parent_id: None, .. }
                    if *agent_id == AgentId::from_parts(SOURCE_NAME, "c"))),
            "{evs:?}"
        );
        let fields = [("event", "UserPromptSubmit"), ("field", "session_id")];
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &fields
            ),
            "{fields:?} in\n{logs}"
        );
    }

    #[test]
    fn a_roots_session_events_fall_through_to_shared_arms() {
        for event in ["SessionStart", "SessionEnd"] {
            let v = json!({"hook_event_name": event, "session_id": "s"});
            assert!(
                matches!(
                    decode_codex_hook_custom(&test_hook(SOURCE_NAME, &v)),
                    Ok(None)
                ),
                "{event}"
            );
        }
    }

    const ROOT: &str = "01a14e36-774b-7a43-a766-5159e4eb32f6";
    const CHILD: &str = "01a14e36-77e4-7220-8c8e-4b2d4c31dd41";

    /// Line shapes from a 0.163.0 `codex exec` whose root spawned a child,
    /// sanitized of its paths.
    fn hook(event: &str, child: bool, extra: Value) -> Vec<AgentEvent> {
        let mut v = json!({
            "session_id": ROOT, "turn_id": "01a14e36-7827-7f92-a603-b700dc3aa71c",
            "transcript_path": "/h/.codex/sessions/rollout.jsonl", "cwd": "/repo",
            "hook_event_name": event, "model": "gpt-5.5",
            "permission_mode": "bypassPermissions", "_pixtuoid_source": SOURCE_NAME,
        });
        if child {
            v["agent_id"] = json!(CHILD);
            v["agent_type"] = json!("default");
        }
        for (k, x) in extra.as_object().expect("an object") {
            v[k] = x.clone();
        }
        crate::source::decoder::decode_hook_payload(v).expect("decodes")
    }

    #[test]
    fn a_childs_own_events_land_on_the_child() {
        let child = AgentId::from_parts(SOURCE_NAME, CHILD);
        let root = AgentId::from_parts(SOURCE_NAME, ROOT);
        let tool = json!({"tool_name": "Bash", "tool_input": {"command": "cat NOTE.txt"},
                          "tool_use_id": "call_nNP7xMfvOrkUQWwa", "tool_response": "pong"});
        for event in ["PreToolUse", "PostToolUse"] {
            let evs = hook(event, true, tool.clone());
            assert!(!evs.is_empty(), "{event}");
            assert!(
                evs.iter().all(|e| e.agent_id() == child),
                "{event}: {evs:?}"
            );
            assert!(
                evs.iter()
                    .any(|e| matches!(e, AgentEvent::Identity { session_id, .. }
                    if session_id == CHILD)),
                "{event}: the Identity must name the child's session: {evs:?}"
            );
            let evs = hook(event, false, tool.clone());
            assert!(evs.iter().all(|e| e.agent_id() == root), "{event}: {evs:?}");
        }
    }

    #[test]
    fn a_childs_prompt_starts_it_under_its_root_on_its_model() {
        let evs = hook("UserPromptSubmit", true, json!({"prompt": "CHILD-TASK"}));
        let [
            AgentEvent::SessionStart {
                agent_id,
                parent_id,
                ..
            },
            AgentEvent::ModelHint {
                agent_id: hinted, ..
            },
            ..,
        ] = &evs[..]
        else {
            panic!("a SessionStart and its model: {evs:?}");
        };
        assert_eq!(*agent_id, AgentId::from_parts(SOURCE_NAME, CHILD));
        assert_eq!(hinted, agent_id);
        assert_eq!(*parent_id, Some(AgentId::from_parts(SOURCE_NAME, ROOT)));
        let evs = hook("UserPromptSubmit", false, json!({"prompt": "go"}));
        assert!(
            matches!(
                &evs[..],
                [
                    AgentEvent::SessionStart {
                        parent_id: None,
                        ..
                    },
                    AgentEvent::ModelHint { .. },
                    AgentEvent::TurnNamed { .. }
                ]
            ),
            "{evs:?}"
        );
    }

    #[test]
    fn a_prompt_names_its_threads_turn() {
        const TURN: &str = "01a14e36-7827-7f92-a603-b700dc3aa71c";
        for (child, thread) in [(true, CHILD), (false, ROOT)] {
            let evs = hook("UserPromptSubmit", child, json!({"prompt": "go"}));
            let named: Vec<_> = evs
                .iter()
                .filter_map(|e| match e {
                    AgentEvent::TurnNamed { agent_id, turn } => Some((*agent_id, turn.clone())),
                    _ => None,
                })
                .collect();
            let thread = AgentId::from_parts(SOURCE_NAME, thread);
            assert_eq!(named, [(thread, TurnKey::Id(TURN.into()))], "{evs:?}");
        }
        let logs = crate::test_capture::capture_logs(|| {
            let unnamed = hook("UserPromptSubmit", true, json!({"turn_id": ""}));
            assert!(
                matches!(
                    &unnamed[..],
                    [
                        AgentEvent::SessionStart { .. },
                        AgentEvent::ModelHint { .. }
                    ]
                ),
                "a prompt naming no turn still starts its child: {unnamed:?}"
            );
        });
        let fields = [("event", "UserPromptSubmit"), ("field", TURN_ID)];
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &fields
            ),
            "{fields:?}\n{logs}"
        );
    }

    /// A blocking hook continues a child's turn past its `SubagentStop`, so
    /// the stop only answers that turn's requests.
    #[test]
    fn a_childs_subagent_stop_answers_its_turn_and_ends_nothing() {
        const TURN: &str = "01a14e36-7827-7f92-a603-b700dc3aa71c";
        let evs = hook("SubagentStop", true, json!({"stop_hook_active": false}));
        let child = AgentId::from_parts(SOURCE_NAME, CHILD);
        assert!(
            matches!(&evs[..], [AgentEvent::UserActionResolved {
                agent_id, by: Resolution::Turn(TurnKey::Id(t)) }]
                if *agent_id == child && &**t == TURN),
            "{evs:?}"
        );
    }

    #[test]
    fn a_spawn_agent_call_is_a_task_on_the_rollout_and_only_pending_on_the_hook() {
        const CALL: &str = "call_Fxnld0qmszdIwSfB";
        let spawn = json!({"tool_name": "spawn_agent", "tool_use_id": CALL,
                           "tool_input": {"message": "CHILD-TASK"}});
        for child in [false, true] {
            let evs = hook("PreToolUse", child, spawn.clone());
            assert!(
                matches!(&evs[..], [AgentEvent::Identity { .. }, AgentEvent::ToolUsePending {
                    tool_use_id, tool_name, .. }]
                    if tool_use_id == CALL && tool_name.as_deref() == Some("spawn_agent")),
                "child={child}: {evs:?}"
            );
        }
        let line = json!({"type": "response_item", "payload": {"type": "function_call",
            "name": "spawn_agent", "namespace": "multi_agent_v1",
            "arguments": "{\"message\":\"CHILD-TASK\"}", "call_id": CALL}});
        let evs = decode_codex_line("/p/rollout-2026-10-18T01-52-34-x.jsonl", "codex", line);
        assert!(
            matches!(&evs[..], [AgentEvent::ToolUseStart {
                tool_use_id: Some(c), detail: Some(d), .. }] if c == CALL && d.is_task()),
            "{evs:?}"
        );
    }

    #[test]
    fn an_asking_tool_waits_on_the_call_its_pre_use_names() {
        const TURN: &str = "01a14e36-7827-7f92-a603-b700dc3aa71c";
        for tool in ["request_plugin_install", "request_user_input"] {
            let call = json!({"tool_name": tool, "tool_use_id": "exec-1"});
            let evs = hook("PreToolUse", false, call);
            assert!(
                matches!(&evs[..], [AgentEvent::Identity { .. }, AgentEvent::ToolUsePending { .. },
                    AgentEvent::UserActionRequest {
                        tool_use_id: Some(c), turn: Some(TurnKey::Id(t)), .. }]
                    if c == "exec-1" && &**t == TURN),
                "{tool}: {evs:?}"
            );
        }
    }

    #[test]
    fn a_pre_use_a_permission_request_and_a_stop_carry_their_keys() {
        const TURN: &str = "01a14e36-7827-7f92-a603-b700dc3aa71c";
        let turn = Some(TurnKey::Id(TURN.into()));
        let tool = json!({"tool_name": "Bash", "tool_input": {"command": "rm NOTE.txt"},
                          "tool_use_id": "call_P60"});
        let pre = hook("PreToolUse", false, tool);
        assert!(
            matches!(&pre[..], [AgentEvent::Identity { .. }, AgentEvent::ToolUsePending {
                tool_use_id, tool_name, turn: t, .. }]
                if tool_use_id == "call_P60" && tool_name.as_deref() == Some("Bash") && *t == turn),
            "{pre:?}"
        );
        let stop = hook("Stop", false, json!({"stop_hook_active": false}));
        assert!(
            matches!(&stop[..], [AgentEvent::UserActionResolved {
                by: Resolution::Turn(t), .. }] if Some(t) == turn.as_ref()),
            "{stop:?}"
        );
        let asked = hook(
            "PermissionRequest",
            false,
            json!({"tool_name": "Bash", "tool_input": {"command": "rm NOTE.txt"}}),
        );
        assert!(
            matches!(&asked[..], [AgentEvent::Identity { .. }, AgentEvent::UserActionRequest {
                tool_use_id: None, tool_name: Some(n), turn: t, .. }]
                if n == "Bash" && *t == turn),
            "{asked:?}"
        );
        let stdin = hook(
            "PermissionRequest",
            false,
            json!({"tool_name": "write_stdin",
                   "tool_input": {"chars": "y\n", "approval_id": "call_stdin"}}),
        );
        assert!(
            matches!(&stdin[..], [_, AgentEvent::UserActionRequest {
                tool_use_id: Some(c), .. }] if c == "call_stdin"),
            "a write_stdin prompt names its own call: {stdin:?}"
        );
    }

    /// One office reading codex's hooks and rollout lines in the order given.
    struct Office {
        reducer: crate::Reducer,
        scene: crate::SceneState,
    }

    impl Office {
        fn new() -> Self {
            let mut office = Self {
                reducer: crate::Reducer::new(),
                scene: crate::SceneState::uniform(4),
            };
            office.hook("SessionStart", false, json!({"source": "startup"}));
            office
        }

        fn apply(&mut self, events: Vec<AgentEvent>, from: crate::Transport) {
            for event in events {
                let now = std::time::SystemTime::UNIX_EPOCH;
                self.reducer.apply(&mut self.scene, event, now, from);
            }
        }

        fn hook(&mut self, event: &str, child: bool, extra: Value) {
            self.apply(hook(event, child, extra), crate::Transport::Hook);
        }

        fn line(&mut self, thread: &str, outer: &str, payload: Value) {
            let path = format!("/x/rollout-1-{thread}.jsonl");
            let line = json!({"type": outer, "payload": payload});
            let read = decode_codex_line(&path, SOURCE_NAME, line);
            self.apply(read, crate::Transport::Jsonl);
        }

        fn starts_turn(&mut self, thread: &str, turn: &str) {
            let payload = json!({"type": "task_started", TURN_ID: turn});
            self.line(thread, EVENT_MSG, payload);
        }

        fn turn_context(&mut self, thread: &str, turn: &str, policy: &Value, reviewer: &str) {
            let payload = json!({TURN_ID: turn, "cwd": "/repo", "model": "gpt-5.5",
                                 "approval_policy": policy, "approvals_reviewer": reviewer});
            self.line(thread, TURN_CONTEXT, payload);
        }

        fn ends_turn(&mut self, thread: &str, turn: &str) {
            let payload = json!({"type": "turn_aborted", TURN_ID: turn});
            self.line(thread, EVENT_MSG, payload);
        }

        fn prompts(&mut self, turn: &str) {
            let prompt = json!({TURN_ID: turn, "prompt": "go"});
            self.hook("UserPromptSubmit", false, prompt);
        }

        fn pre_uses(&mut self, call: &str, turn: &str) {
            let payload = json!({TURN_ID: turn, "tool_use_id": call, "tool_name": "Bash",
                                 "tool_input": {"command": "git push"}});
            self.hook("PreToolUse", false, payload);
        }

        fn post_uses(&mut self, call: &str, turn: &str) {
            let payload = json!({TURN_ID: turn, "tool_use_id": call, "tool_name": "Bash",
                                 "tool_input": {"command": "git push"}, "tool_response": "ok"});
            self.hook("PostToolUse", false, payload);
        }

        fn requests_approval(&mut self, child: bool, turn: &str) {
            let gated = json!({TURN_ID: turn, "tool_name": "Bash",
                               "tool_input": {"command": "git push"}});
            self.hook("PermissionRequest", child, gated);
        }

        fn asks(&self, thread: &str) -> bool {
            let id = AgentId::from_parts(SOURCE_NAME, thread);
            let state = &self.scene.agents[&id].state;
            matches!(state, crate::ActivityState::RequiresAction { .. })
        }
    }

    #[test]
    fn a_turn_codexs_own_reviewer_decides_never_asks_for_the_user() {
        let granular = json!({"granular": {"sandbox_approval": true, "rules": true,
                                           "mcp_elicitations": true}});
        for (policy, reviewer, asks) in [
            (json!("on-request"), "user", true),
            (json!("untrusted"), "auto_review", true),
            (json!("on-request"), "auto_review", false),
            (granular, "auto_review", false),
        ] {
            let mut office = Office::new();
            office.starts_turn(ROOT, "t1");
            office.turn_context(ROOT, "t1", &policy, reviewer);
            office.requests_approval(false, "t1");
            assert_eq!(office.asks(ROOT), asks, "{policy} decided by {reviewer}");
        }
    }

    /// A patch codex takes out of a shell command is a call of its own, whose
    /// failure no hook and no line reports.
    #[test]
    fn a_patch_taken_out_of_a_command_ends_with_that_command() {
        for ended_by_hook in [false, true] {
            let mut office = Office::new();
            office.starts_turn(ROOT, "t1");
            office.pre_uses("call_1", "t1");
            let patch = json!({TURN_ID: "t1", "tool_name": "apply_patch",
                               "tool_use_id": "inner", "parent_tool_use_id": "call_1",
                               "tool_input": {"command": "*** Begin Patch"}});
            office.hook("PreToolUse", false, patch);
            let asks = json!({TURN_ID: "t1", "tool_name": "apply_patch",
                              "tool_input": {"command": "*** Begin Patch"}});
            office.hook("PermissionRequest", false, asks);
            office.pre_uses("call_2", "t1");
            office.post_uses("call_2", "t1");
            assert!(
                office.asks(ROOT),
                "another command's end answered the patch's"
            );
            if ended_by_hook {
                office.post_uses("call_1", "t1");
            } else {
                let refused = json!({"type": RI_CALL_OUTPUT, CALL_ID: "call_1",
                                     "output": "patch rejected by user"});
                office.line(ROOT, "response_item", refused);
            }
            assert!(!office.asks(ROOT), "ended by its hook: {ended_by_hook}");
        }
    }

    /// The hook lands anywhere among its turn's lines, which keep their order.
    #[test]
    fn codexs_own_reviewer_answers_its_turn_whenever_the_hook_lands() {
        for lands in 0..3 {
            let mut office = Office::new();
            for at in 0..3 {
                if at == lands {
                    office.requests_approval(false, "t1");
                }
                match at {
                    0 => office.starts_turn(ROOT, "t1"),
                    1 => office.turn_context(ROOT, "t1", &json!("on-request"), "auto_review"),
                    _ => {}
                }
            }
            assert!(!office.asks(ROOT), "after {lands} lines");
        }
    }

    /// A turn whose line is unread may be one the user decides, whether its hook
    /// lands before or after the line of the turn ahead of it.
    #[test]
    fn codexs_own_reviewer_decides_no_later_turn() {
        let on_request = json!("on-request");
        for hook_ahead in [false, true] {
            let mut office = Office::new();
            office.starts_turn(ROOT, "t1");
            if hook_ahead {
                office.requests_approval(false, "t2");
            }
            office.turn_context(ROOT, "t1", &on_request, "auto_review");
            office.starts_turn(ROOT, "t2");
            if !hook_ahead {
                office.requests_approval(false, "t2");
            }
            assert!(office.asks(ROOT), "t2's line is unread: {hook_ahead}");
            office.turn_context(ROOT, "t2", &on_request, "user");
            assert!(office.asks(ROOT), "the user decides t2: {hook_ahead}");
        }
    }

    /// A cell outlives its turn, and what it asks then still names that turn.
    #[test]
    fn codexs_own_reviewer_decides_a_turn_past_its_end() {
        let on_request = json!("on-request");
        let mut office = Office::new();
        for turn in ["t1", "t2"] {
            office.starts_turn(ROOT, turn);
            office.turn_context(ROOT, turn, &on_request, "auto_review");
        }
        office.requests_approval(false, "t1");
        assert!(!office.asks(ROOT));
    }

    /// A cell `t1` started asks during `t2`, whose own rollout lines land around
    /// the hooks, with `t2`'s prompt or with none: `t2`'s end ends the wait and
    /// the call, and `t2`'s reviewer decides neither.
    #[test]
    fn a_wait_past_its_turn_goes_with_the_turn_it_runs_in() {
        let on_request = json!("on-request");
        for (prompted, hooks_ahead) in [(true, false), (true, true), (false, false), (false, true)]
        {
            let case = format!("prompted: {prompted}, hooks ahead: {hooks_ahead}");
            let mut office = Office::new();
            office.starts_turn(ROOT, "t0");
            office.ends_turn(ROOT, "t0");
            office.starts_turn(ROOT, "t1");
            office.turn_context(ROOT, "t1", &on_request, "user");
            office.ends_turn(ROOT, "t1");
            if prompted {
                office.prompts("t2");
            }
            if !hooks_ahead {
                office.starts_turn(ROOT, "t2");
            }
            office.pre_uses("exec-1", "t1");
            office.requests_approval(false, "t1");
            office.ends_turn(ROOT, "t0");
            assert!(office.asks(ROOT), "a replay of t0's end, {case}");
            if hooks_ahead {
                office.starts_turn(ROOT, "t2");
            }
            office.turn_context(ROOT, "t2", &on_request, "auto_review");
            assert!(office.asks(ROOT), "t2 still runs, {case}");
            office.ends_turn(ROOT, "t2");
            assert!(!office.asks(ROOT), "t2 is over, {case}");
            let root = AgentId::from_parts(SOURCE_NAME, ROOT);
            for turn in ["t1", "t2"] {
                let key = crate::state::TurnKey::Id(turn.into());
                let left = office.reducer.pending_in(&root, Some(&key));
                assert_eq!(left, [""; 0], "{turn}'s calls, {case}");
            }
        }
    }

    /// A turn's first hooks can come before the watcher reads the end of the
    /// turn before: a cell's as soon as a queued prompt's turn starts, or the
    /// own ones of a turn no prompt started.
    #[test]
    fn an_earlier_turns_end_read_late_ends_no_later_wait() {
        for (before, prompted, named) in
            [("t1", true, "t1"), ("t2", true, "t1"), ("t2", false, "t3")]
        {
            let case = format!("{before} before, prompted: {prompted}, the hooks name {named}");
            let mut office = Office::new();
            office.starts_turn(ROOT, "t1");
            if before == "t2" {
                office.ends_turn(ROOT, "t1");
                office.starts_turn(ROOT, "t2");
            }
            if prompted {
                office.prompts("t3");
            }
            office.pre_uses("exec-1", named);
            office.requests_approval(false, named);
            office.ends_turn(ROOT, before);
            assert!(office.asks(ROOT), "its end, {case}");
            office.starts_turn(ROOT, "t3");
            assert!(office.asks(ROOT), "t3's start, {case}");
            office.ends_turn(ROOT, "t3");
            assert!(!office.asks(ROOT), "t3's end, {case}");
        }
    }

    /// Two waits of the turn running, one of them a cell's an earlier turn
    /// started: answering one leaves the other, the running turn's start read
    /// before both or, with no prompt to name it, between them.
    #[test]
    fn a_cells_wait_and_its_running_turns_own_stand_together() {
        let waits = [("exec-1", "t1"), ("call-2", "t2")];
        for order in [[0, 1], [1, 0]] {
            for (answers, prompted) in [
                ([0, 1], true),
                ([1, 0], true),
                ([0, 1], false),
                ([1, 0], false),
            ] {
                let case = format!("raised {order:?}, prompted: {prompted}");
                let mut office = Office::new();
                office.starts_turn(ROOT, "t1");
                office.ends_turn(ROOT, "t1");
                if prompted {
                    office.prompts("t2");
                    office.starts_turn(ROOT, "t2");
                }
                for (call, turn) in order.map(|i: usize| waits[i]) {
                    office.pre_uses(call, turn);
                    office.requests_approval(false, turn);
                    office.starts_turn(ROOT, "t2");
                }
                let [first, last] = answers.map(|i: usize| waits[i]);
                office.post_uses(first.0, first.1);
                assert!(office.asks(ROOT), "{last:?} waits, {case}");
                office.post_uses(last.0, last.1);
                assert!(!office.asks(ROOT), "both ran, {case}");
            }
        }
    }

    /// Two turns' waits, both raised before either turn's line is read: each
    /// line answers its own turn's.
    #[test]
    fn codexs_own_reviewer_answers_each_turns_own_wait() {
        let on_request = json!("on-request");
        for order in [["t1", "t2"], ["t2", "t1"]] {
            let mut office = Office::new();
            office.starts_turn(ROOT, "t1");
            office.prompts("t2");
            for turn in order {
                office.pre_uses(&format!("call-{turn}"), turn);
                office.requests_approval(false, turn);
            }
            office.turn_context(ROOT, "t1", &on_request, "auto_review");
            assert!(office.asks(ROOT), "t2's line is unread, raised {order:?}");
            office.ends_turn(ROOT, "t1");
            office.starts_turn(ROOT, "t2");
            office.turn_context(ROOT, "t2", &on_request, "auto_review");
            assert!(!office.asks(ROOT), "both are read, raised {order:?}");
        }
    }

    /// `t2`'s `Stop` hook can keep `t2` going, and the cell `t1` started waits
    /// on, whether `t2` asks too, before or after it: until the cell's call or
    /// `t2` ends.
    #[test]
    fn a_stop_answers_no_wait_of_an_earlier_turns_cell() {
        let (cell, own) = (("exec-1", "t1"), ("call-2", "t2"));
        let calls = [&[cell][..], &[cell, own], &[own, cell]];
        for (asks, runs) in calls
            .into_iter()
            .flat_map(|asks| [(asks, true), (asks, false)])
        {
            let mut office = Office::new();
            office.starts_turn(ROOT, "t1");
            office.ends_turn(ROOT, "t1");
            office.prompts("t2");
            office.starts_turn(ROOT, "t2");
            for (call, turn) in asks {
                office.pre_uses(call, turn);
                office.requests_approval(false, turn);
            }
            office.hook("Stop", false, json!({TURN_ID: "t2"}));
            assert!(office.asks(ROOT), "the cell waits, raised {asks:?}");
            if runs {
                office.post_uses(cell.0, cell.1);
            } else {
                office.ends_turn(ROOT, "t2");
            }
            assert!(
                !office.asks(ROOT),
                "the cell's call ran: {runs}, raised {asks:?}"
            );
        }
    }

    /// A cell's command that asks nothing, seen before or after the running
    /// turn's own approval, holds no wait.
    #[test]
    fn a_running_turns_answer_waits_for_no_cells_command() {
        for cell_first in [true, false] {
            let mut office = Office::new();
            office.starts_turn(ROOT, "t1");
            office.ends_turn(ROOT, "t1");
            office.prompts("t2");
            office.starts_turn(ROOT, "t2");
            if cell_first {
                office.pre_uses("exec-1", "t1");
            }
            office.pre_uses("call-2", "t2");
            office.requests_approval(false, "t2");
            if !cell_first {
                office.pre_uses("exec-1", "t1");
            }
            office.post_uses("call-2", "t2");
            assert!(
                !office.asks(ROOT),
                "answered, the cell's first: {cell_first}"
            );
        }
    }

    /// A question asks the user whoever decides its turn's approvals, one that
    /// stands beside an approval included, and its answer leaves none.
    #[test]
    fn codexs_own_reviewer_answers_no_question() {
        let asked = json!({TURN_ID: "t1", "tool_use_id": "q1",
                           "tool_name": "request_user_input", "tool_input": {}});
        for order in [
            ["line", "question", "approval"],
            ["question", "approval", "line"],
            ["approval", "question", "line"],
        ] {
            let mut office = Office::new();
            office.starts_turn(ROOT, "t1");
            office.pre_uses("call-1", "t1");
            for step in order {
                match step {
                    "line" => office.turn_context(ROOT, "t1", &json!("on-request"), "auto_review"),
                    "question" => office.hook("PreToolUse", false, asked.clone()),
                    _ => office.requests_approval(false, "t1"),
                }
            }
            assert!(office.asks(ROOT), "{order:?}");
            office.hook("PostToolUse", false, asked.clone());
            assert!(!office.asks(ROOT), "answered: {order:?}");
        }
    }

    /// A child's hook names its root's `session_id`, but its own turn and
    /// thread, whose rollout has its own line.
    #[test]
    fn a_child_goes_by_whether_codexs_own_reviewer_decides_its_own_turn() {
        let on_request = json!("on-request");
        for (root, child) in [("user", "auto_review"), ("auto_review", "user")] {
            let mut office = Office::new();
            let prompt = json!({TURN_ID: "c1", "prompt": "CHILD-TASK"});
            office.hook("UserPromptSubmit", true, prompt);
            for (thread, turn, reviewer) in [(ROOT, "t1", root), (CHILD, "c1", child)] {
                office.starts_turn(thread, turn);
                office.turn_context(thread, turn, &on_request, reviewer);
            }
            office.requests_approval(true, "c1");
            assert_eq!(office.asks(CHILD), child == "user", "the child's {child}");
            assert!(!office.asks(ROOT), "the root asked for nothing");
        }
    }

    #[test]
    fn a_hook_missing_its_keys_breadcrumbs_and_decodes_what_it_can() {
        let logs = crate::test_capture::capture_logs(|| {
            let mut v = json!({"hook_event_name": "Stop", "session_id": ROOT,
                               "_pixtuoid_source": SOURCE_NAME});
            assert!(
                crate::source::decoder::decode_hook_payload(v.clone())
                    .expect("decodes")
                    .is_empty()
            );
            v["hook_event_name"] = json!("PreToolUse");
            v["turn_id"] = json!("t");
            assert!(matches!(
                &crate::source::decoder::decode_hook_payload(v).expect("decodes")[..],
                [AgentEvent::Identity { .. }]
            ));
        });
        for (event, field) in [("Stop", TURN_ID), ("PreToolUse", "tool_use_id")] {
            let fields = [("event", event), ("field", field)];
            assert!(
                crate::source::drift::breadcrumbed(
                    &logs,
                    SOURCE_NAME,
                    crate::source::drift::DriftKind::MissingField,
                    &fields
                ),
                "{fields:?}\n{logs}"
            );
        }
    }

    #[test]
    fn session_end_hook_decodes_to_a_clean_session_end() {
        let payload = json!({
            "hook_event_name": "SessionEnd",
            "session_id": "019e7762-9ded-7e33-be41-946ecf105bf4",
            "cwd": "/repo",
            "reason": "other",
            "_pixtuoid_source": SOURCE_NAME,
        });
        assert!(matches!(
            decode_codex_hook_custom(&test_hook(SOURCE_NAME, &payload)),
            Ok(None)
        ));
        let events = crate::source::decoder::decode_hook_payload(payload).unwrap();
        let expected = AgentId::from_parts(SOURCE_NAME, "019e7762-9ded-7e33-be41-946ecf105bf4");
        assert!(
            matches!(
                events.as_slice(),
                [AgentEvent::SessionEnd { agent_id, as_child: false }] if *agent_id == expected
            ),
            "SessionEnd must decode to exactly one clean SessionEnd for the \
             rollout-coalesced id, got {events:?}"
        );
    }

    fn ev(line: Value) -> Vec<AgentEvent> {
        decode_codex_line(
            "/x/rollout-1-019e7762-9ded-7e33-be41-946ecf105bf4.jsonl",
            SOURCE_NAME,
            line,
        )
    }

    #[test]
    fn task_started_opens_its_turn() {
        let out = ev(json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}));
        assert!(
            matches!(out.as_slice(), [
                AgentEvent::TurnStart { turn: TurnKey::Id(t), .. },
            ] if &**t == "t"),
            "{out:?}"
        );
    }

    /// codex's serde aliases are read-only
    /// (<https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/protocol/src/protocol.rs#L1623-L1633>),
    /// so a rollout never carries them.
    #[test]
    fn a_turn_alias_codex_never_writes_decodes_to_nothing() {
        for t in ["turn_started", "turn_complete"] {
            let out = ev(json!({"type":"event_msg","payload":{"type":t,"turn_id":"t"}}));
            assert!(out.is_empty(), "{t}");
        }
    }

    /// Captured off codex 2026-08: a real rollout serializes its tool calls as
    /// `custom_tool_call`, never the `function_call` the composed fixture used, so
    /// reading only the latter let four tool calls decode to nothing while the
    /// turn still showed Running from `task_started`.
    #[test]
    fn a_custom_tool_call_is_a_tool_call() {
        let out = ev(json!({"type":"response_item","payload":{
            "type":"custom_tool_call","call_id":"call_x","name":"apply_patch","input":"*** Begin"}}));
        assert!(
            matches!(out.as_slice(), [AgentEvent::ToolUseStart {
                tool_use_id: Some(c), detail: Some(d), .. }]
                if c == "call_x" && d.display() == "apply_patch"),
            "{out:?}"
        );
        let ended = ev(json!({"type":"response_item","payload":{
            "type":"custom_tool_call_output","call_id":"call_x","output":"ok"}}));
        assert!(
            matches!(ended.as_slice(), [
                AgentEvent::ToolUseEnd { tool_use_id: Some(c), .. },
            ] if c == "call_x"),
            "its output must end its call like function_call_output does"
        );
    }

    #[test]
    fn a_calls_output_ends_it() {
        let out = ev(
            json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c","output":"ok"}}),
        );
        assert!(matches!(out.as_slice(), [
            AgentEvent::ToolUseEnd { tool_use_id: Some(c), .. },
        ] if c == "c"));
        let logs = crate::test_capture::capture_logs(|| {
            let unpaired = ev(
                json!({"type":"response_item","payload":{"type":"function_call_output","output":"ok"}}),
            );
            assert!(unpaired.is_empty(), "{unpaired:?}");
        });
        assert!(
            !logs.contains(crate::source::drift::TARGET),
            "an output that answers no call is codex's own shape, got:\n{logs}"
        );
        for call in [json!(null), json!("")] {
            let logs = crate::test_capture::capture_logs(|| {
                let mut line = json!({"type":"response_item","payload":{"type":"custom_tool_call_output","output":"ok"}});
                if !call.is_null() {
                    line["payload"]["call_id"] = call.clone();
                }
                assert!(ev(line).is_empty());
            });
            assert!(
                crate::source::drift::breadcrumbed(
                    &logs,
                    SOURCE_NAME,
                    crate::source::drift::DriftKind::MissingField,
                    &[("field", CALL_ID)]
                ),
                "a custom output owes its call, {call}: {logs}"
            );
        }
        let logs = crate::test_capture::capture_logs(|| {
            let keyed = ev(json!({"type":"response_item","payload":{
                "type":"custom_tool_call_output","call_id":"call_x","output":"ok"}}));
            assert!(matches!(keyed.as_slice(), [
                AgentEvent::ToolUseEnd { tool_use_id: Some(c), .. },
            ] if c == "call_x"));
        });
        assert!(
            !logs.contains(crate::source::drift::TARGET),
            "a keyed custom output owes nothing: {logs}"
        );
    }

    /// A cell's nested calls run inside it, so its detail is the first tool
    /// it calls: slicing JS for a "first statement" has no answer without a
    /// parser (a cell opening `try {`, a comment, a `;` inside a string).
    #[test]
    fn a_code_mode_cell_shows_the_first_tool_it_calls() {
        for (input, want) in [
            (
                "// @exec: {}\ntry {\n  text(await tools.exec_command({ cmd: \"cd src; ls\" }));\n} catch (e) {}",
                Some("exec_command"),
            ),
            (
                "// read the note\nconst r = await tools.mcp__fs__read_file$2({});",
                Some("mcp__fs__read_file$2"),
            ),
            ("text(\"tools. alone\"); yield_control();", None),
            ("const t = tools[name];", None),
        ] {
            assert_eq!(cell_tool(input), want, "{input:?}");
        }
        let out = ev(
            json!({"type":"response_item","payload":{"type":"custom_tool_call",
            "call_id":"call_x","name":CODE_MODE_TOOL,"input":"text(1)"}}),
        );
        assert!(
            matches!(out.as_slice(), [AgentEvent::ToolUseStart { detail: Some(d), .. }]
                if *d == generic_tool_detail(SOURCE_NAME, CODE_MODE_TOOL, None)),
            "{out:?}"
        );
    }

    #[test]
    fn post_tool_use_ends_its_call() {
        let key = crate::source::decoder::hook_tool_id_key(
            crate::source::registry::descriptor_for(SOURCE_NAME),
        );
        let evs = hook(
            "PostToolUse",
            false,
            json!({"tool_name": "Bash", key: "call_k"}),
        );
        assert!(
            matches!(&evs[..], [AgentEvent::Identity { .. }, AgentEvent::ToolUseEnd {
                tool_use_id: Some(c), .. }] if c == "call_k"),
            "{evs:?}"
        );
    }

    /// No name on the wire is no binding key: the pending call still counts
    /// for the sole-pending rule.
    #[test]
    fn a_pre_use_naming_no_tool_binds_by_no_name() {
        let evs = hook("PreToolUse", false, json!({"tool_use_id": "c"}));
        assert!(
            matches!(
                &evs[..],
                [
                    _,
                    AgentEvent::ToolUsePending {
                        tool_name: None,
                        ..
                    }
                ]
            ),
            "{evs:?}"
        );
    }

    #[test]
    fn a_function_call_is_its_calls_start() {
        let out = ev(
            json!({"type":"response_item","payload":{"type":"function_call",
            "name":"exec_command","arguments":r#"{"cmd":"ls"}"#,"call_id":"call_1"}}),
        );
        assert!(
            matches!(out.as_slice(), [AgentEvent::ToolUseStart { tool_use_id: Some(c), .. }]
                if c == "call_1"),
            "{out:?}"
        );
    }

    #[test]
    fn task_complete_and_abort_end_their_turn() {
        for t in ["task_complete", "turn_aborted"] {
            let out = ev(json!({"type":"event_msg","payload":{"type":t,"turn_id":"t"}}));
            assert!(
                matches!(out.as_slice(), [AgentEvent::TurnEnd { turn: Some(TurnKey::Id(k)), .. }]
                    if &**k == "t"),
                "{t}: {out:?}"
            );
        }
        let logs = crate::test_capture::capture_logs(|| {
            let out = ev(json!({"type":"event_msg","payload":{"type":"task_complete"}}));
            assert!(
                matches!(out.as_slice(), [AgentEvent::TurnEnd { turn: None, .. }]),
                "an end naming no turn still ends the work: {out:?}"
            );
        });
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &[("event", "task_complete"), ("field", TURN_ID)]
            ),
            "{logs}"
        );
    }

    #[test]
    fn the_rollout_of_codexs_own_reviewer_is_no_session() {
        let filter = DESCRIPTOR.head_filter().expect("codex judges a head");
        let meta = |source: Value| {
            let payload = json!({"id": CHILD, "parent_thread_id": ROOT, "source": source});
            format!("{}\n", json!({"type": "session_meta", "payload": payload}))
        };
        let spawned = json!({"thread_spawn": {"parent_thread_id": ROOT, "depth": 1}});
        for (source, verdict) in [
            (
                json!({"subagent": {"other": "guardian"}}),
                HeadVerdict::Refuses,
            ),
            (
                json!({"subagent": {"other": "another"}}),
                HeadVerdict::Admits,
            ),
            (json!({"subagent": spawned}), HeadVerdict::Admits),
            (json!({"subagent": "review"}), HeadVerdict::Admits),
            (json!("cli"), HeadVerdict::Admits),
        ] {
            assert_eq!(filter(meta(source.clone()).as_bytes()), verdict, "{source}");
        }
        let torn = meta(json!("cli"));
        assert_eq!(filter(torn.trim_end().as_bytes()), HeadVerdict::Undecided);
        for (len, verdict) in [
            (HEAD_BYTES - 1, HeadVerdict::Undecided),
            (HEAD_BYTES, HeadVerdict::Admits),
        ] {
            assert_eq!(filter(&vec![b'x'; len]), verdict, "{len}");
        }
    }

    #[test]
    fn session_meta_and_unknown_emit_nothing() {
        assert!(ev(json!({"type":"session_meta","payload":{"id":"u","cwd":"/r"}})).is_empty());
        // A token_count without `info` is a rate-limit-only ping.
        assert!(ev(json!({"type":"event_msg","payload":{"type":"token_count"}})).is_empty());
    }

    #[test]
    fn token_count_emits_fresh_usage_from_last_reading() {
        // fresh = (11480−9088) + 87: the 15 reasoning tokens are part of the 87.
        let out = ev(
            json!({"type":"event_msg","payload":{"type":"token_count","info":{
            "total_token_usage":{"input_tokens":999999,"cached_input_tokens":0,"output_tokens":999999},
            "last_token_usage":{"input_tokens":11480,"cached_input_tokens":9088,
                                 "output_tokens":87,"reasoning_output_tokens":15}}}}),
        );
        assert!(
            matches!(
                out.as_slice(),
                [AgentEvent::Usage {
                    fresh_tokens: 2479,
                    ..
                }]
            ),
            "expected fresh=2479 from last_token_usage (never the totals), got {out:?}"
        );
    }

    /// A resend writes the same running total, and each new reading adds to it.
    #[test]
    fn a_token_count_is_named_by_its_running_total() {
        let reading_id = |total: Value| {
            let out = ev(
                json!({"type":"event_msg","payload":{"type":"token_count","info":{
                "total_token_usage": total,
                "last_token_usage":{"input_tokens":10,"output_tokens":7}}}}),
            );
            match out.as_slice() {
                [AgentEvent::Usage { reading_id, .. }] => reading_id.clone(),
                other => panic!("one reading, got {other:?}"),
            }
        };
        assert_eq!(
            reading_id(json!({"total_tokens": 42})),
            Some("42".to_string())
        );
        assert_eq!(reading_id(json!({"total_tokens": 0})), None);
        assert_eq!(reading_id(json!({})), None);
    }

    #[test]
    fn token_count_saturates_and_skips_zero() {
        // cached > input is an upstream reporting quirk.
        let out = ev(
            json!({"type":"event_msg","payload":{"type":"token_count","info":{
            "last_token_usage":{"input_tokens":10,"cached_input_tokens":50,"output_tokens":7}}}}),
        );
        assert!(
            matches!(
                out.as_slice(),
                [AgentEvent::Usage {
                    fresh_tokens: 7,
                    ..
                }]
            ),
            "got {out:?}"
        );
        let out = ev(
            json!({"type":"event_msg","payload":{"type":"token_count","info":{
            "last_token_usage":{"input_tokens":0,"cached_input_tokens":0,"output_tokens":0}}}}),
        );
        assert!(out.is_empty(), "zero reading must be silent, got {out:?}");
    }

    #[test]
    fn id_from_rollout_path_is_trailing_uuid() {
        let p = Path::new(
            "/Users/me/.codex/sessions/2026/05/29/rollout-2026-05-29T22-36-52-019e7762-9ded-7e33-be41-946ecf105bf4.jsonl",
        );
        // Must equal the hook session_id for coalescing.
        assert_eq!(
            codex_id_from_path(p),
            "019e7762-9ded-7e33-be41-946ecf105bf4"
        );
    }

    // `codex_id_from_path` is invoked in three places that must agree — the
    // per-line decode, the registry row's `id_from_path`, and the fixture test
    // above. A disagreement splits one Codex session into two sprites.
    #[test]
    fn decode_line_keys_agent_id_on_codex_id_from_path() {
        let path = "/x/rollout-1-019e7762-9ded-7e33-be41-946ecf105bf4.jsonl";
        let events = decode_codex_line(
            path,
            SOURCE_NAME,
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}),
        );
        let expected = AgentId::from_parts(SOURCE_NAME, &codex_id_from_path(Path::new(path)));
        assert_eq!(
            events[0].agent_id(),
            expected,
            "decode_codex_line must key its AgentId on codex_id_from_path (the deriver)"
        );
    }

    #[test]
    fn id_falls_back_to_stem_without_uuid() {
        let p = Path::new("/tmp/notarollout.jsonl");
        assert_eq!(codex_id_from_path(p), "notarollout");
    }

    #[test]
    fn id_handles_non_ascii_filename_without_panic() {
        // A stem whose len-36 byte split lands mid-codepoint.
        let p = Path::new("/tmp/rollout-日本語のとてもながいファイルめい.jsonl");
        let _ = codex_id_from_path(p);
    }

    #[test]
    fn non_object_line_emits_nothing() {
        assert!(ev(json!("just a string")).is_empty());
        assert!(ev(json!(42)).is_empty());
        assert!(ev(json!([1, 2, 3])).is_empty());
    }

    #[test]
    fn function_call_without_name_falls_back_to_a_question_mark() {
        let out = ev(json!({
            "type": "response_item",
            "payload": { "type": "function_call", "arguments": r#"{"cmd":"ls"}"# }
        }));
        match out.as_slice() {
            [
                AgentEvent::ToolUseStart {
                    detail: Some(d), ..
                },
            ] => assert_eq!(d.display(), "?"),
            other => panic!("expected one Generic-detail ToolUseStart, got {other:?}"),
        }
    }

    #[test]
    fn no_rollout_outer_breadcrumbs_however_new() {
        for outer in [
            "brand_new_outer_2027",
            "session_meta",
            "event_msg",
            "compacted",
            "world_state",
            "inter_agent_communication",
            "inter_agent_communication_metadata",
            "response_item",
        ] {
            let line =
                serde_json::json!({ "type": outer, "payload": { "type": "x", "message": "y" } });
            let quiet = crate::test_capture::capture_logs(|| {
                decode_codex_line("/x/rollout.jsonl", SOURCE_NAME, line);
            });
            assert!(
                !quiet.contains(crate::source::drift::TARGET),
                "outer {outer:?} carries nothing we read, so it must stay out of the drift log:\n{quiet}"
            );
        }
    }
}
