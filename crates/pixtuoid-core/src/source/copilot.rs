//! GitHub Copilot CLI source. Watches the agentic `copilot` (`@github/copilot`)
//! session transcript (`<copilot_home>/session-state/<sessionId>/events.jsonl`)
//! via `JsonlWatcher`. Transcript-ONLY: the whole lifecycle is persisted to
//! `events.jsonl`, so there is no hook install target. Only streaming events
//! (`session.idle`, `*_delta`, `*_progress`, …) carry `ephemeral` and never hit
//! disk; the decoder simply ignores everything it doesn't map.
//!
//! Sharp edges (real-byte-confirmed):
//! - **Session id = the PARENT-DIR UUID** of `events.jsonl` (the filename stem is
//!   the constant `events`, NOT the id).
//! - **Sub-agents INTERLEAVE in the root file**: each line of a child carries its
//!   own top-level `agentId` (a UUID, not the spawning `task` call's id, which rides
//!   `data.toolCallId` / `data.parentToolCallId`); there is no per-agent file split.
//! - `subagent.completed` is **minimal** on disk (`toolCallId`/`agentName`/
//!   `agentDisplayName` only) — never require model/token/duration fields.
//! - The top-level `ephemeral` flag is inconsistent across CLI versions — never
//!   rely on it; map by `type` and ignore the rest.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::AgentId;
use crate::source::decoder::{
    MAX_DECODED_FIELD_CHARS, PathKind, TargetKey, Tools, asked, ellipsize, non_empty, required,
};
use crate::source::registry::{
    ChildEndInference, FocusChannel, SourceCaps, SourceDescriptor, SourceKind, Transcript,
};
use crate::source::{AgentEvent, RequestKeys, ToolDetail};

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::CopilotSource;

/// The GitHub Copilot CLI source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "copilot";

/// <https://github.com/github/docs/blob/main/content/copilot/reference/copilot-cli-reference/cli-command-reference.md>.
const TOOLS: Tools = Tools {
    // The event that opens either one's dialog is `ephemeral`, so `events.jsonl` leaves it out
    // (<https://github.com/github/copilot-sdk/blob/51b960e490c19e8b593c9fc28f1276922f4a0407/nodejs/src/generated/session-events.ts#L13764-L13777>,
    // `#L15312-L15325`).
    asking: &["ask_user", "exit_plan_mode"],
    edit: &["create", "edit", "apply_patch"],
    read: &["view"],
    search: &["glob", "grep", "rg"],
    shell: &["bash", "powershell", "write_bash", "write_powershell"],
    targets: &[
        TargetKey::Text("command"),
        TargetKey::Text("pattern"),
        TargetKey::Path("path"),
        TargetKey::Text("url"),
        TargetKey::Text("query"),
    ],
};

pub(crate) const DESCRIPTOR: SourceDescriptor = SourceDescriptor {
    name: SOURCE_NAME,
    display_name: "Copilot CLI",
    label_prefix: "cp",
    verified_version: "1.0.129",
    version_probe: Some(&["copilot", "--version"]),
    home_env: Some("COPILOT_HOME"),
    kind: SourceKind::Agent {
        transcript: Some(Transcript {
            line_decoder: decode_copilot_line,
            id_from_path: copilot_id_from_path,
            classifier: classify_path,
            head_filter: None,
            meta_file: None,
            cwd_extractor: extract_copilot_cwd,
            parent_extractor: None,
            #[cfg(feature = "native")]
            native: native::TRANSCRIPT,
        }),
        hook: None,
        caps: SourceCaps {
            // `session.shutdown` marks a clean exit (every `copilot/fixtures`
            // recording), but no hook or probe sees a kill or a crash.
            exits_can_go_unseen: true,
            // A prompt's line and a text reply's decode to no life
            // (`copilot/fixtures/resume-hermetic`'s resumed turn), so only a tool
            // call's line re-registers a swept session.
            re_registers_each_turn: false,
            // The `task` dispatch emits `tool.execution_start`/`complete` AND
            // explicit `subagent.started`/`completed` events.
            delegations_are_hook_silent: false,
            // A background dispatch returns as its child starts
            // (`copilot/fixtures/background-subagent-hermetic`).
            child_end_inference: ChildEndInference::None,
            child_hooks_unnamed: false,
            brackets_turns: false,
            asking_calls_run_alone: false,
        },
        tools: &TOOLS,
        focus: FocusChannel::Unsupported,
    },
    #[cfg(feature = "native")]
    native: native::NATIVE,
};

/// `$COPILOT_HOME` if set, else `<home>/.copilot`, and none with neither —
/// mirroring copilot 1.0.78's
/// `resolveCopilotHome` (in the `runtime.node` addon, probed directly): empty
/// is unset, `~` is NOT expanded, `<home>/.copilot` on every platform (the
/// nearby `%LOCALAPPDATA%` branch is the CACHE dir, not this one).
///
/// Whitespace-only, `--config-dir` and XDG are the deliberate divergences: this
/// mirrors copilot's own resolver, not a generic union of the CLIs' axes.
#[cfg(feature = "native")]
pub(crate) fn copilot_home() -> Option<PathBuf> {
    resolve_copilot_home(
        crate::platform::path_env("COPILOT_HOME")
            .map(|v| crate::platform::warn_if_relative_override("COPILOT_HOME", v)),
        crate::platform::user_home_opt(),
    )
}

/// Pure precedence core, separated so it's unit-testable without env mutation.
#[cfg(feature = "native")]
fn resolve_copilot_home(
    copilot_home_env: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    match copilot_home_env {
        Some(v) => Some(v),
        // copilot 1.0.109 cannot launch without a home: its loader lists its
        // package dirs under Node's `os.homedir()`
        // (`@github/copilot-darwin-arm64@1.0.109` `sea-loader.js` `Ki()`), which
        // throws there (node v24.22.1 `lib/os.js:63-81`).
        None => Some(home?.join(".copilot")),
    }
}

/// The session id = the **parent directory name** of `events.jsonl`
/// (`…/session-state/<sessionId>/events.jsonl`). The filename stem is the
/// constant `events`, so — unlike CC/Codex — the id is the containing dir.
pub(crate) fn copilot_id_from_path(path: &Path) -> String {
    path.parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

/// Only a session's journal is its transcript. A rotation keeps the journal it
/// replaces under the `previousFile` its successor's `session.journal_link`
/// names, a "Numbered predecessor filename in the same session directory"
/// (1.0.117's `schemas/session-events.schema.json:12828-12831`), and walking
/// that archive would replay the session's history under its own id.
pub(crate) fn classify_path(path: &Path) -> PathKind {
    if path.file_name().and_then(|s| s.to_str()) == Some("events.jsonl") {
        PathKind::Session
    } else {
        PathKind::Ignored
    }
}

/// The root's `SessionStart`, at the cwd its event's `context` names.
fn root_start(root: AgentId, source: &str, session_id: &str, data: Option<&Value>) -> AgentEvent {
    let cwd = data
        .and_then(|d| d.get("context"))
        .and_then(|c| str_at(c, "cwd"))
        .unwrap_or("");
    AgentEvent::SessionStart {
        agent_id: root,
        source: source.to_string(),
        session_id: session_id.to_string(),
        cwd: PathBuf::from(cwd),
        parent_id: None,
    }
}

fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|x| x.as_str())
}

fn copilot_child_key<'a>(
    obj: &'a serde_json::Map<String, Value>,
    data: Option<&'a Value>,
) -> Option<&'a str> {
    // BOTH branches filter empty: an empty `toolCallId` would otherwise mint a
    // child `AgentId` keyed on "", colliding every such child onto one slot.
    non_empty(obj, "agentId").or_else(|| {
        data.and_then(|d| str_at(d, TOOL_CALL_ID))
            .filter(|s| !s.is_empty())
    })
}

/// First-sight cwd extractor for the walker's head scan. Without it a copilot
/// transcript gated at first sight then tail-revived registers an empty-cwd root
/// (→ the short unknown-cwd reap) and its label degrades from `cp·<dir>` to `cp#N`.
pub(crate) fn extract_copilot_cwd(v: &Value) -> Option<PathBuf> {
    v.get(DATA)?
        .get("context")?
        .get("cwd")?
        .as_str()
        .filter(|cwd| !cwd.is_empty())
        .map(PathBuf::from)
}

const SESSION_START: &str = "session.start";
const SESSION_RESUME: &str = "session.resume";
/// Its `data` is the `context` a start and a resume carry
/// (<https://github.com/github/copilot-sdk/blob/v2.0.16/nodejs/src/generated/session-events.ts#L5994-L6033>,
/// <https://github.com/github/copilot-sdk/blob/v2.0.16/nodejs/src/generated/session-events.ts#L2880>).
const SESSION_CONTEXT_CHANGED: &str = "session.context_changed";
const TOOL_EXECUTION_START: &str = "tool.execution_start";
const TOOL_EXECUTION_COMPLETE: &str = "tool.execution_complete";
const PERMISSION_REQUESTED: &str = "permission.requested";
const PERMISSION_COMPLETED: &str = "permission.completed";
const SUBAGENT_STARTED: &str = "subagent.started";
const SUBAGENT_COMPLETED: &str = "subagent.completed";
const SUBAGENT_FAILED: &str = "subagent.failed";
const SESSION_TASK_COMPLETE: &str = "session.task_complete";
const ABORT: &str = "abort";
const SESSION_USAGE_RECORD: &str = "session.usage_record";
const SESSION_SHUTDOWN: &str = "session.shutdown";
const DATA: &str = "data";
const TOOL_CALL_ID: &str = "toolCallId";

/// Decode one `events.jsonl` line into zero or more `AgentEvent`s. Unknown,
/// ephemeral, or malformed shapes return `vec![]` and never panic — real files
/// carry embedded-newline / U+2028 corruption
/// (<https://github.com/github/copilot-cli/issues/2649>,
/// <https://github.com/github/copilot-cli/issues/2012>).
pub(crate) fn decode_copilot_line(
    transcript_path: &str,
    source: &str,
    v: Value,
) -> Vec<AgentEvent> {
    let root = AgentId::from_parts(source, &copilot_id_from_path(Path::new(transcript_path)));
    let Some(obj) = v.as_object() else {
        return vec![];
    };
    // A rotated journal opens with a replay head of records that are "a replay
    // checkpoint rather than original session history" (the `checkpoint` flag,
    // 1.0.117's `schemas/session-events.schema.json:25372-25375`): copies of
    // what its archive holds, and a shutdown written while the session runs on.
    // Read again once the shorter journal replaces the one tailed, they would
    // end the live root and start its calls and children over.
    if obj.get("checkpoint").and_then(Value::as_bool) == Some(true) {
        return vec![];
    }
    let kind = obj.get("type").and_then(|s| s.as_str()).unwrap_or("");
    let data = obj.get(DATA);

    let acting = match non_empty(obj, "agentId") {
        Some(aid) => AgentId::from_parts(source, aid),
        None => root,
    };
    let request_id = |event| {
        required(source, event, "requestId", |k| {
            non_empty(data?.as_object()?, k)
        })
    };

    match kind {
        SESSION_START => {
            let session_id = required(source, SESSION_START, "sessionId", |k| {
                data.and_then(|d| str_at(d, k))
            })
            .unwrap_or("");
            vec![root_start(root, source, session_id, data)]
        }
        // The id rides the path: a resume keeps the sessionId, and its
        // `ResumeData` carries none.
        SESSION_RESUME => {
            let id = copilot_id_from_path(Path::new(transcript_path));
            let start = root_start(root, source, &id, data);
            // A session moved before it was resumed: its file opens on the old folder.
            let moved = extract_copilot_cwd(&v).map(|cwd| AgentEvent::Cwd {
                agent_id: root,
                cwd,
            });
            std::iter::once(start).chain(moved).collect()
        }
        // `/cd`, `/worktree` and `/move`
        // (<https://github.com/github/docs/blob/main/content/copilot/reference/copilot-cli-reference/cli-command-reference.md>);
        // also written, with the folder as it was, when only the branch changes
        // (`ContextChangedEvent`, 1.0.129's `schemas/session-events.schema.json:7707`).
        SESSION_CONTEXT_CHANGED => required(source, SESSION_CONTEXT_CHANGED, "cwd", |k| {
            non_empty(data?.as_object()?, k)
        })
        .map(|cwd| AgentEvent::Cwd {
            agent_id: root,
            cwd: cwd.into(),
        })
        .into_iter()
        .collect(),
        TOOL_EXECUTION_START => {
            let Some(d) = required(source, TOOL_EXECUTION_START, DATA, |k| obj.get(k)) else {
                return vec![];
            };
            let Some(tool_call_id) =
                required(source, TOOL_EXECUTION_START, TOOL_CALL_ID, |k| str_at(d, k))
            else {
                return vec![];
            };
            let tool_name = required(source, TOOL_EXECUTION_START, "toolName", |k| str_at(d, k))
                .unwrap_or_default();
            let detail = copilot_tool_detail(tool_name, d.get("arguments"));
            let mut evs = vec![AgentEvent::ToolUseStart {
                agent_id: acting,
                tool_use_id: Some(tool_call_id.to_string()),
                detail: Some(detail),
                copy_id: None,
            }];
            let keys = RequestKeys::ended_by(Some(tool_call_id));
            evs.extend(asked(source, acting, tool_name, keys, None));
            evs
        }
        TOOL_EXECUTION_COMPLETE => {
            let Some(d) = required(source, TOOL_EXECUTION_COMPLETE, DATA, |k| obj.get(k)) else {
                return vec![];
            };
            let Some(tool_call_id) = required(source, TOOL_EXECUTION_COMPLETE, TOOL_CALL_ID, |k| {
                str_at(d, k)
            }) else {
                return vec![];
            };
            vec![AgentEvent::ToolUseEnd {
                agent_id: acting,
                tool_use_id: Some(tool_call_id.to_string()),
            }]
        }
        PERMISSION_REQUESTED => {
            let request = data.and_then(|d| d.get("permissionRequest"));
            let reason = request
                .and_then(|p| str_at(p, "kind"))
                // Capped at the decode boundary: `kind` is raw wire content that
                // persists in the slot + egresses on the headless summary.
                .map(|k| ellipsize(&format!("permission: {k}"), MAX_DECODED_FIELD_CHARS))
                .unwrap_or_else(|| "permission".to_string());
            vec![AgentEvent::user_action_request(
                acting,
                Some(reason),
                RequestKeys {
                    parent_tool_use_id: request
                        .and_then(|p| non_empty(p.as_object()?, TOOL_CALL_ID))
                        .map(str::to_owned),
                    ..RequestKeys::ended_by(request_id(PERMISSION_REQUESTED))
                },
            )]
        }
        // Whatever the outcome: a granted call runs on, and a refused one ends by
        // its own `tool.execution_complete`, or by the `abort` of an Esc
        // (`copilot/fixtures/esc-refusal-hermetic`).
        PERMISSION_COMPLETED => request_id(PERMISSION_COMPLETED)
            .map(|id| AgentEvent::ToolUseEnd {
                agent_id: acting,
                tool_use_id: Some(id.to_owned()),
            })
            .into_iter()
            .collect(),
        SUBAGENT_STARTED => {
            let Some(child_key) = copilot_child_key(obj, data) else {
                return vec![];
            };
            let child = AgentId::from_parts(source, child_key);
            // "Absent when the root session spawned this child" (1.0.129's
            // `schemas/session-events.schema.json:28993-28996`).
            let parent = data
                .and_then(|d| str_at(d, "parentId"))
                .filter(|s| !s.is_empty())
                .map_or(root, |id| AgentId::from_parts(source, id));
            let mut evs = vec![AgentEvent::SessionStart {
                agent_id: child,
                source: source.to_string(),
                session_id: child_key.to_string(),
                cwd: PathBuf::new(), // sub-agents carry no cwd
                parent_id: Some(parent),
            }];
            if let Some(name) = data
                .and_then(|d| str_at(d, "agentDisplayName"))
                .filter(|s| !s.is_empty())
            {
                // Capped at decode: `agentDisplayName` is transcript content that
                // persists in slot state and egresses on the headless summary. The
                // non-empty filter above keeps an empty name from emitting a
                // blanking `Rename { label: "" }`.
                evs.push(AgentEvent::Rename {
                    agent_id: child,
                    label: ellipsize(name, MAX_DECODED_FIELD_CHARS),
                });
            }
            evs
        }
        // One an abort tears down reports `completed` too
        // (<https://github.com/github/copilot-sdk/blob/a2431e0a31acfc89785111a7027234228e41f463/nodejs/src/generated/session-events.ts#L10778-L10781>).
        SUBAGENT_COMPLETED | SUBAGENT_FAILED => {
            let Some(child_key) = copilot_child_key(obj, data) else {
                return vec![];
            };
            vec![AgentEvent::SessionEnd {
                agent_id: AgentId::from_parts(source, child_key),
                as_child: true,
            }]
        }
        // Only the root's ends its turn: neither listener of `session.task_complete`
        // in 1.0.98's bundled `cli-main.js` (:2122, :3100) passes `includeSubAgents`,
        // without which `SessionClient._dispatchEvent` (:1536) skips one with an
        // `agentId`. An abort ends the turn whoever stopped it
        // (<https://github.com/github/copilot-sdk/blob/a2431e0a31acfc89785111a7027234228e41f463/nodejs/src/generated/session-events.ts#L1176-L1187>).
        SESSION_TASK_COMPLETE | ABORT if acting == root => vec![AgentEvent::turn_end(root)],
        // Each call's own usage record (`UsageAccountingRecordData`, 1.0.117's
        // `schemas/session-events.schema.json:30518-30536`), since a shutdown's
        // `modelMetrics` totals every lifetime of a resumed session. Its required
        // `usage.model` is the "Model identifier used for this API call"
        // (`:2097-2100`, `:2478-2480`) and its `reasoningEffort` that call's level
        // (`:2376-2379`), so a child's calls and a resumed lifetime's name theirs.
        // `inputTokens` counts cache reads (`:2113-2127`).
        SESSION_USAGE_RECORD => {
            let Some(usage) = required(source, SESSION_USAGE_RECORD, "usage", |k| {
                data.and_then(|d| d.get(k))
            }) else {
                return vec![];
            };
            let mut out: Vec<AgentEvent> = AgentEvent::model_info(
                acting,
                str_at(usage, "model"),
                str_at(usage, "reasoningEffort"),
            )
            .into_iter()
            .collect();
            let count = |k: &str| usage.get(k).and_then(Value::as_u64).unwrap_or(0);
            let fresh = count("inputTokens")
                .saturating_sub(count("cacheReadTokens"))
                .saturating_add(count("outputTokens"));
            if fresh > 0 {
                out.push(AgentEvent::Usage {
                    agent_id: acting,
                    fresh_tokens: fresh,
                    // A rewind rewrites the log without the events it removes, and the
                    // watcher re-reads a shorter file from its top: 1.0.105's
                    // `runtime.node` ("persisted history truncation", "read back …
                    // after the rewrite", `src/runtime/src/shared_api/history.rs`).
                    reading_id: non_empty(obj, "id").map(str::to_owned),
                    copy_id: None,
                });
            }
            out
        }
        SESSION_SHUTDOWN => vec![AgentEvent::SessionEnd {
            agent_id: root,
            as_child: false,
        }],
        _ => vec![],
    }
}

/// Copilot's tool-detail dispatch. The sub-agent dispatch is the `task` tool,
/// detected by NAME — routing non-`task` tools through the shared
/// [`crate::source::decoder::make_tool_detail`] (which flags a Task on the mere
/// PRESENCE of a `subagent_type` input key) would let a model-authored /
/// hallucinated `subagent_type` arg spoof an ordinary tool into a delegation,
/// prematurely draining a Task in flight and evicting real children.
fn copilot_tool_detail(tool: &str, args: Option<&Value>) -> ToolDetail {
    if tool == "task" {
        return ToolDetail::Task;
    }
    crate::source::decoder::generic_keyed_detail(SOURCE_NAME, tool, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each kind reaches an arm. The discriminator is REACHING an arm, not
    /// emitting an event — several arms legitimately decode a well-formed line
    /// to nothing — so a real arm breadcrumbs a missing field and the catch-all
    /// stays silent.
    #[test]
    fn each_kind_reaches_an_arm() {
        let path = "/p/11111111-2222-3333-4444-555555555555/events.jsonl";
        let drive = |kind: &str| {
            let line = serde_json::json!({
                "type": kind, "data": {"toolCallId": "t1"}, "id": "e1",
                "timestamp": "ts", "parentId": null,
            });
            let mut evs = 0;
            let logs = crate::test_capture::capture_logs(|| {
                evs = decode_copilot_line(path, "copilot", line).len();
            });
            evs > 0 || logs.contains(crate::source::drift::TARGET)
        };
        for kind in [
            SESSION_START,
            SESSION_RESUME,
            SESSION_CONTEXT_CHANGED,
            TOOL_EXECUTION_START,
            TOOL_EXECUTION_COMPLETE,
            PERMISSION_REQUESTED,
            PERMISSION_COMPLETED,
            SUBAGENT_STARTED,
            SUBAGENT_COMPLETED,
            SUBAGENT_FAILED,
            SESSION_TASK_COMPLETE,
            ABORT,
            SESSION_USAGE_RECORD,
            SESSION_SHUTDOWN,
        ] {
            assert!(drive(kind), "{kind} must reach a real arm");
        }
        assert!(
            !drive("session.archived"),
            "an unhandled kind reaches neither"
        );
    }

    use serde_json::json;

    const PATH: &str = "/p/session-state/65f8cef9-7dd8-46fa-9f6a-78cc95f68ab3/events.jsonl";

    fn root() -> AgentId {
        AgentId::from_parts(SOURCE_NAME, "65f8cef9-7dd8-46fa-9f6a-78cc95f68ab3")
    }
    fn decode(line: &str) -> Vec<AgentEvent> {
        decode_copilot_line(PATH, SOURCE_NAME, serde_json::from_str(line).unwrap())
    }

    /// Lines of a replay head as copilot 1.0.117 wrote them, from a run under
    /// `COPILOT_SESSION_EVENT_LOG_ROTATION_BYTES`: the task call and its child's
    /// start, both copies of history the archive holds, and the shutdown the head
    /// adds while the session runs on.
    const REPLAY_HEAD: [&str; 3] = [
        r#"{"type":"tool.execution_start","data":{"toolCallId":"call__C6hpQRt9EEbMwG8","toolName":"task","arguments":{"name":"reader","description":"Read the note","agent_type":"explore","prompt":"CHILD-TASK: read NOTE.txt and report its text."},"turnId":"0","model":"gpt-4.1"},"id":"ba78a336-79e6-4ea3-9fe4-d16e97f60f58","timestamp":"2026-12-03T09:07:29.030Z","parentId":"71cf3564-26c3-4d9b-b5d1-e6b18e7b4e98","checkpoint":true}"#,
        r#"{"type":"subagent.started","data":{"toolCallId":"call__C6hpQRt9EEbMwG8","agentName":"explore","agentDisplayName":"reader","agentDescription":"Read the note","model":"aimock/gpt-4.1","interactionId":"32222bb9-51f4-4c45-9fd3-cfc6ae563350","taskModelSource":"unset","modelSelectionSource":"agent_definition_default","resumable":false,"agentType":"explore","executionMode":"sync"},"agentId":"fd07073e-40df-460d-bafa-428b7438069c","id":"e99a6ee6-3f67-4da8-848d-8f565492d439","timestamp":"2026-12-03T09:07:29.033Z","parentId":"ba78a336-79e6-4ea3-9fe4-d16e97f60f58","checkpoint":true}"#,
        r#"{"type":"session.shutdown","data":{"accountingSnapshot":{"totalPremiumRequestCost":0.0,"totalUserRequests":1,"totalNanoAiu":0.0,"aiCreditsStatus":"unavailable","totalApiDurationMs":2569,"sessionStartTime":"2026-12-03T09:07:27.897Z","codeChanges":{"linesAdded":0,"linesRemoved":0,"filesModifiedCount":0,"filesModified":[]},"modelMetrics":{"gpt-4.1":{"requests":{"count":3,"cost":0.0},"usage":{"inputTokens":9985,"outputTokens":76,"cacheReadTokens":0,"cacheWriteTokens":0},"totalNanoAiu":0.0,"aiCreditsStatus":"unavailable"}},"agentMetrics":{"main":{"totalApiDurationMs":1036,"totalNanoAiu":0.0,"modelMetrics":{"gpt-4.1":{"requests":{"count":1,"cost":0.0},"usage":{"inputTokens":5678,"outputTokens":33,"cacheReadTokens":0,"cacheWriteTokens":0},"totalNanoAiu":0.0}}},"explore":{"agentName":"explore","modelMetrics":{"gpt-4.1":{"requests":{"count":2,"cost":0.0},"usage":{"inputTokens":4307,"outputTokens":43,"cacheReadTokens":0,"cacheWriteTokens":0},"totalNanoAiu":0.0}},"totalApiDurationMs":1533,"totalNanoAiu":0.0}},"providerModelMetrics":[{"provider":null,"modelId":"gpt-4.1","metrics":{"requests":{"count":3,"cost":0.0},"usage":{"inputTokens":9985,"outputTokens":76,"cacheReadTokens":0,"cacheWriteTokens":0},"totalNanoAiu":0.0,"aiCreditsStatus":"unavailable"},"modelDisplayName":"aimock/gpt-4.1"}],"currentModel":"gpt-4.1","lastCallInputTokens":5678,"lastCallOutputTokens":33},"agentInvocationCounts":{"explore":1},"providerModelMetrics":[{"provider":null,"modelId":"gpt-4.1","metrics":{"requests":{"count":3,"cost":0.0},"usage":{"inputTokens":9985,"outputTokens":76,"cacheReadTokens":0,"cacheWriteTokens":0},"totalNanoAiu":0.0,"aiCreditsStatus":"unavailable"},"modelDisplayName":"aimock/gpt-4.1"}],"usageAccountingWatermarks":{"95aa7ca8-7448-458d-98e2-93cfeb9eeb38":1,"395f33e6-d01c-4a82-a30d-3b28415935c4":2},"shutdownType":"routine","totalPremiumRequests":0,"totalNanoAiu":0,"totalApiDurationMs":2569,"sessionStartTime":1796288847897,"codeChanges":{"linesAdded":0,"linesRemoved":0,"filesModified":[]},"modelMetrics":{"gpt-4.1":{"requests":{"count":3,"cost":0},"usage":{"inputTokens":9985,"outputTokens":76,"cacheReadTokens":0,"cacheWriteTokens":0},"totalNanoAiu":0}},"agentMetrics":{"main":{"totalApiDurationMs":1036,"totalNanoAiu":0.0,"modelMetrics":{"gpt-4.1":{"requests":{"count":1,"cost":0.0},"usage":{"inputTokens":5678,"outputTokens":33,"cacheReadTokens":0,"cacheWriteTokens":0},"totalNanoAiu":0.0}}},"explore":{"agentName":"explore","invocationCount":1,"totalApiDurationMs":1533,"totalNanoAiu":0.0,"modelMetrics":{"gpt-4.1":{"requests":{"count":2,"cost":0.0},"usage":{"inputTokens":4307,"outputTokens":43,"cacheReadTokens":0,"cacheWriteTokens":0},"totalNanoAiu":0.0}}}},"currentModel":"gpt-4.1"},"id":"43789c12-d5b0-4ea0-8570-480169d490b9","timestamp":"2026-12-03T09:07:31.018Z","parentId":null,"checkpoint":true}"#,
    ];

    /// Each line is silenced by its `checkpoint` flag alone: without it, it still decodes.
    #[test]
    fn a_replay_head_decodes_to_nothing() {
        for line in REPLAY_HEAD {
            assert!(decode(line).is_empty(), "{line}");
            let mut original: Value = serde_json::from_str(line).unwrap();
            original.as_object_mut().unwrap().remove("checkpoint");
            assert!(
                !decode_copilot_line(PATH, SOURCE_NAME, original).is_empty(),
                "{line} decodes to nothing outside a head too, so it proves nothing"
            );
        }
    }

    #[test]
    fn id_from_path_uses_the_parent_dir_not_the_stem() {
        assert_eq!(
            copilot_id_from_path(Path::new(PATH)),
            "65f8cef9-7dd8-46fa-9f6a-78cc95f68ab3"
        );
    }

    #[test]
    fn empty_agent_id_attributes_to_the_root() {
        let line = r#"{"type":"tool.execution_start","agentId":"","data":{"toolCallId":"call_1","toolName":"bash","arguments":{"command":"ls"}}}"#;
        match &decode(line)[..] {
            [AgentEvent::ToolUseStart { agent_id, .. }] => {
                assert_eq!(*agent_id, root(), "empty agentId must key to the root");
            }
            other => panic!("expected one ToolUseStart, got {other:?}"),
        }
    }

    #[test]
    fn missing_tool_call_id_drops_with_a_drift_breadcrumb() {
        let out = crate::test_capture::capture_logs(|| {
            let line = r#"{"type":"tool.execution_start","data":{"toolName":"bash"}}"#;
            assert!(
                decode(line).is_empty(),
                "an unkeyable tool start yields no event"
            );
        });
        assert!(
            crate::source::drift::breadcrumbed(
                &out,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &[("event", "tool.execution_start"), ("field", "toolCallId")]
            ),
            "{out}"
        );
    }

    #[test]
    fn subagent_completed_keys_off_the_top_level_agent_id() {
        let line = r#"{"type":"subagent.completed","agentId":"call_7","data":{}}"#;
        match &decode(line)[..] {
            [AgentEvent::SessionEnd { agent_id, as_child }] => {
                assert_eq!(*agent_id, AgentId::from_parts(SOURCE_NAME, "call_7"));
                assert!(as_child);
            }
            other => panic!("expected one child SessionEnd, got {other:?}"),
        }
    }

    /// A `--resume` keeps the sessionId and appends to the same events.jsonl
    /// past its `session.shutdown` (`copilot/fixtures/resume-hermetic`), so its
    /// structural marker is what revives
    /// the session; the schema's `ResumeData` carries no sessionId (1.0.117's
    /// `schemas/session-events.schema.json:22002-22128`).
    #[test]
    fn session_resume_revives_the_root_with_its_cwd() {
        let line = r#"{"type":"session.resume","data":{"resumeTime":"2026-05-22T06:20:00.000Z","eventCount":42,"context":{"cwd":"d:\\contentforge-fullstack (1)"}},"id":"r1","timestamp":"2026-05-22T06:20:00.010Z","parentId":"220c4131"}"#;
        match &decode(line)[..] {
            [
                AgentEvent::SessionStart {
                    agent_id,
                    session_id,
                    cwd,
                    parent_id,
                    ..
                },
                AgentEvent::Cwd { cwd: moved, .. },
            ] => {
                assert_eq!(*agent_id, root());
                assert_eq!(session_id, "65f8cef9-7dd8-46fa-9f6a-78cc95f68ab3");
                assert_eq!(cwd, Path::new(r"d:\contentforge-fullstack (1)"));
                assert_eq!(*parent_id, None);
                assert_eq!(moved, cwd, "the file opens on the folder it was moved from");
            }
            other => panic!("expected a SessionStart and its move, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_folder_moves_no_session() {
        for line in [
            r#"{"type":"session.context_changed","data":{"cwd":""}}"#,
            r#"{"type":"session.resume","data":{"context":{"cwd":""}}}"#,
        ] {
            let moves = |ev: &AgentEvent| matches!(ev, AgentEvent::Cwd { .. });
            let events = decode(line);
            assert!(!events.iter().any(moves), "{line}: {events:?}");
        }
    }

    #[test]
    fn real_task_tool_is_delegating() {
        let line = r#"{"type":"tool.execution_start","data":{"toolCallId":"call_SGMJ1yjMtpgFUbZct2fEo2Hk","toolName":"task","arguments":{"description":"Incident command response","agent_type":"sisko","name":"sisko-incident-command","mode":"sync"},"turnId":"0"},"id":"a","timestamp":"t","parentId":null}"#;
        match &decode(line)[..] {
            [
                AgentEvent::ToolUseStart {
                    detail: Some(d), ..
                },
            ] => assert!(d.is_task(), "task tool must be Delegating, got {d:?}"),
            other => panic!("expected Delegating ToolUseStart, got {other:?}"),
        }
    }

    #[test]
    fn spoofed_subagent_type_arg_does_not_make_a_task() {
        let line = r#"{"type":"tool.execution_start","data":{"toolCallId":"c1","toolName":"view","arguments":{"path":"x.rs","subagent_type":null}},"id":"a","timestamp":"t","parentId":null}"#;
        match &decode(line)[..] {
            [
                AgentEvent::ToolUseStart {
                    detail: Some(d), ..
                },
            ] => assert!(
                !d.is_task(),
                "a spoofed subagent_type arg must stay Generic, got {d:?}"
            ),
            other => panic!("expected Generic ToolUseStart, got {other:?}"),
        }
    }

    #[test]
    fn ordinary_tool_shows_its_own_arg_target() {
        let line = r#"{"type":"tool.execution_start","data":{"toolCallId":"c2","toolName":"bash","arguments":{"command":"cargo test"}},"id":"a","timestamp":"t","parentId":null}"#;
        match &decode(line)[..] {
            [
                AgentEvent::ToolUseStart {
                    detail: Some(d), ..
                },
            ] => assert_eq!(d.display(), "bash: cargo test"),
            other => panic!("expected Generic ToolUseStart with target, got {other:?}"),
        }
    }

    #[test]
    fn a_plan_up_for_approval_waits_on_its_call() {
        let line = json!({
            "type": "tool.execution_start",
            "data": {"toolCallId": "c1", "toolName": "exit_plan_mode", "arguments": {}},
            "id": "a", "timestamp": "t", "parentId": null,
        });
        let evs = decode(&line.to_string());
        assert!(
            evs.iter().any(|e| matches!(e,
                AgentEvent::UserActionRequest { tool_use_id: Some(t), .. } if t == "c1")),
            "{evs:?}"
        );
    }

    #[test]
    fn real_subagent_started_registers_child_parented_to_root_then_renamed() {
        let line = r#"{"type":"subagent.started","data":{"toolCallId":"call_SGMJ1yjMtpgFUbZct2fEo2Hk","agentName":"sisko","agentDisplayName":"Sisko - Incident Commander / SRE Lead","agentDescription":"Sisko"},"id":"d171d290","timestamp":"2026-05-26T14:14:22.773Z","parentId":"83d641f1","agentId":"call_SGMJ1yjMtpgFUbZct2fEo2Hk"}"#;
        let child = AgentId::from_parts(SOURCE_NAME, "call_SGMJ1yjMtpgFUbZct2fEo2Hk");
        match &decode(line)[..] {
            [
                AgentEvent::SessionStart {
                    agent_id,
                    parent_id,
                    ..
                },
                AgentEvent::Rename { agent_id: r, label },
            ] => {
                assert_eq!(*agent_id, child);
                assert_eq!(*parent_id, Some(root()));
                assert_eq!(*r, child);
                assert_eq!(label, "Sisko - Incident Commander / SRE Lead");
            }
            other => panic!("expected SessionStart+Rename, got {other:?}"),
        }
    }

    #[test]
    fn subagent_display_name_is_capped_and_empty_is_dropped() {
        let over = "x".repeat(MAX_DECODED_FIELD_CHARS + 50);
        let line = serde_json::json!({
            "type": "subagent.started",
            "data": {"toolCallId": "call_X", "agentDisplayName": over},
            "parentId": "p",
            "agentId": "call_X"
        })
        .to_string();
        match &decode(&line)[..] {
            [
                AgentEvent::SessionStart { .. },
                AgentEvent::Rename { label, .. },
            ] => {
                assert!(
                    label.chars().count() <= MAX_DECODED_FIELD_CHARS + 1,
                    "label not capped: {} chars",
                    label.chars().count()
                );
                assert!(
                    label.ends_with('…'),
                    "expected an ellipsis on the capped label"
                );
            }
            other => panic!("expected SessionStart + capped Rename, got {other:?}"),
        }
        let empty = serde_json::json!({
            "type": "subagent.started",
            "data": {"toolCallId": "call_Y", "agentDisplayName": ""},
            "parentId": "p",
            "agentId": "call_Y"
        })
        .to_string();
        match &decode(&empty)[..] {
            [AgentEvent::SessionStart { .. }] => {}
            other => panic!("expected SessionStart only (no blanking Rename), got {other:?}"),
        }
    }

    #[test]
    fn real_subagent_completed_ends_child_as_child() {
        let line = r#"{"type":"subagent.completed","data":{"toolCallId":"call_kuB1BVYZyE3ih6ClBvbyKtZk","agentName":"rom","agentDisplayName":"Rom - Database Reliability Engineer"},"id":"e7ab205e","timestamp":"2026-05-26T14:14:43.099Z","parentId":"f85ba2bd","agentId":"call_kuB1BVYZyE3ih6ClBvbyKtZk"}"#;
        match &decode(line)[..] {
            [AgentEvent::SessionEnd { agent_id, as_child }] => {
                assert_eq!(
                    *agent_id,
                    AgentId::from_parts(SOURCE_NAME, "call_kuB1BVYZyE3ih6ClBvbyKtZk")
                );
                assert!(*as_child);
            }
            other => panic!("expected child SessionEnd, got {other:?}"),
        }
    }

    #[test]
    fn real_subagent_failed_ends_child_as_child() {
        let line = r#"{"type":"subagent.failed","data":{"toolCallId":"toolu_bdrk_014wc1joyQCq3f6RBzGcxVRb","agentName":"general-purpose","agentDisplayName":"General Purpose Agent","model":"claude-haiku-4.5","totalToolCalls":0,"durationMs":2183,"error":"No response generated"},"id":"225a0bef-8b18-4d4d-a643-4cedd7f2e603","timestamp":"2026-06-14T21:30:31.494Z","parentId":"5a8b7e5e-9d2c-43b7-82b2-1d8f98f820de","agentId":"toolu_bdrk_014wc1joyQCq3f6RBzGcxVRb"}"#;
        match &decode(line)[..] {
            [AgentEvent::SessionEnd { agent_id, as_child }] => {
                assert_eq!(
                    *agent_id,
                    AgentId::from_parts(SOURCE_NAME, "toolu_bdrk_014wc1joyQCq3f6RBzGcxVRb")
                );
                assert!(*as_child, "a subagent failure is a child end");
            }
            other => panic!("expected child SessionEnd, got {other:?}"),
        }
    }

    /// BOTH `copilot_child_key` branches must reject an empty string. The
    /// primary (`agentId`) always did; the `data.toolCallId` fallback did not,
    /// so an empty id minted a child `AgentId` keyed on "" — every such child
    /// colliding onto one slot.
    #[test]
    fn an_empty_child_key_is_rejected_on_both_branches() {
        for line in [
            r#"{"type":"subagent.completed","agentId":"","data":{"toolCallId":""}}"#,
            r#"{"type":"subagent.completed","data":{"toolCallId":""}}"#,
            r#"{"type":"subagent.failed","agentId":"","data":{"toolCallId":""}}"#,
            // The STARTED arm is the other `copilot_child_key` call site, and
            // `data.toolCallId` is its fallback key without an `agentId` — the
            // existing started-arm test omits the key entirely, so the
            // empty-string shape was unpinned there.
            r#"{"type":"subagent.started","data":{"toolCallId":"","agentName":"x"}}"#,
        ] {
            assert!(
                decode(line).is_empty(),
                "an empty child key must emit nothing, not a \"\"-keyed child: {line}"
            );
        }
        // The FIRST filter's whole job, and nothing else pins it: an empty
        // top-level `agentId` must FALL THROUGH to `data.toolCallId` rather than
        // short-circuit the `or_else` into `None`. Delete it and the assertions
        // above still pass, while every real child silently stops registering.
        let line = r#"{"type":"subagent.completed","agentId":"","data":{"toolCallId":"call_1"}}"#;
        assert_eq!(
            decode(line).len(),
            1,
            "an empty agentId must fall back to toolCallId, not drop the child"
        );
    }

    #[test]
    fn child_tool_line_attributes_to_the_child_via_its_top_level_agent_id() {
        let line = json!({
            "type": "tool.execution_start",
            "data": {"toolCallId": "tooluse_child1", "toolName": "view", "arguments": {}},
            "id": "x", "timestamp": "t", "parentId": null,
            "agentId": "call_SGMJ1yjMtpgFUbZct2fEo2Hk"
        })
        .to_string();
        match &decode(&line)[..] {
            [AgentEvent::ToolUseStart { agent_id, .. }] => assert_eq!(
                *agent_id,
                AgentId::from_parts(SOURCE_NAME, "call_SGMJ1yjMtpgFUbZct2fEo2Hk"),
                "a line with a top-level agentId must attribute to the CHILD, not root"
            ),
            other => panic!("expected child ToolUseStart, got {other:?}"),
        }
    }

    #[test]
    fn a_permission_waits_under_its_own_id_until_it_is_completed() {
        let request = "8c508e21-0a6c-4a06-8824-3930476499ea";
        let req = r#"{"type":"permission.requested","data":{"requestId":"8c508e21-0a6c-4a06-8824-3930476499ea","permissionRequest":{"kind":"shell","toolCallId":"call_K8WLZkwufHsI9bTvkZmMKec2","fullCommandText":"cat /etc/hostname","intention":"Print /etc/hostname contents","commands":[{"identifier":"cat","readOnly":true}],"possiblePaths":["/etc/hostname"],"possibleUrls":[],"hasWriteFileRedirection":false,"canOfferSessionApproval":true},"promptRequest":{"kind":"path","accessKind":"shell","paths":["/etc/hostname"],"toolCallId":"call_K8WLZkwufHsI9bTvkZmMKec2"}},"id":"1f975691-a108-4d6f-924b-d48263d46274","timestamp":"2026-06-14T21:35:55.637Z","parentId":"e0a534c6-d548-4def-b0bd-316c83efe5fd"}"#;
        match &decode(req)[..] {
            [
                AgentEvent::UserActionRequest {
                    agent_id,
                    reason: Some(reason),
                    tool_use_id,
                    parent_tool_use_id,
                    ..
                },
            ] => {
                assert_eq!(*agent_id, root());
                assert!(reason.contains("shell"), "reason names the gate: {reason}");
                assert_eq!(tool_use_id.as_deref(), Some(request));
                assert_eq!(
                    parent_tool_use_id.as_deref(),
                    Some("call_K8WLZkwufHsI9bTvkZmMKec2"),
                    "the call it gates ends it too"
                );
            }
            other => panic!("expected UserActionRequest, got {other:?}"),
        }
        let approved = r#"{"type":"permission.completed","data":{"requestId":"8c508e21-0a6c-4a06-8824-3930476499ea","toolCallId":"call_K8WLZkwufHsI9bTvkZmMKec2","result":{"kind":"approved"}},"id":"8123a44a-3471-4262-9191-b3cddaf5224d","timestamp":"2026-06-14T21:35:58.218Z","parentId":"1f975691-a108-4d6f-924b-d48263d46274"}"#;
        // An approval, the interactive reject, the non-interactive no-rule
        // auto-deny, and Esc at the prompt (1.0.98).
        for kind in [
            "approved",
            "denied-interactively-by-user",
            "denied-no-approval-rule-and-could-not-request-from-user",
            "cancelled",
        ] {
            let line = approved.replace(r#""kind":"approved""#, &format!(r#""kind":"{kind}""#));
            let evs = decode(&line);
            assert!(
                matches!(&evs[..], [AgentEvent::ToolUseEnd { agent_id, tool_use_id: Some(id) }]
                    if *agent_id == root() && id == request),
                "{kind}: {evs:?}"
            );
        }
    }

    #[test]
    fn real_session_shutdown_ends_the_root() {
        let line = r#"{"type":"session.shutdown","data":{"shutdownType":"routine","totalPremiumRequests":1},"id":"220c4131","timestamp":"2026-05-22T06:17:01.077Z","parentId":"cd21bd01"}"#;
        match &decode(line)[..] {
            [AgentEvent::SessionEnd { agent_id, as_child }] => {
                assert_eq!(*agent_id, root());
                assert!(!*as_child, "a root shutdown is NOT a child end");
            }
            other => panic!("expected root SessionEnd, got {other:?}"),
        }
    }

    /// Copilot persists a tool's `arguments` as passed and its result as the
    /// text sent to the model, so its end's marker in them is content, and its
    /// event schema names no `session_end` (the 1.0.117 release asset's
    /// `schemas/session-events.schema.json`, `:29346-29349`, `:28916-28919`).
    #[test]
    fn an_end_marker_in_content_ends_nothing() {
        for line in [
            r#"{"type":"tool.execution_complete","data":{"toolCallId":"t1","result":{"content":"run session.shutdown the cluster"}}}"#,
            r#"{"type":"tool.execution_start","data":{"toolCallId":"t1","toolName":"grep","arguments":{"pattern":"session_end"}}}"#,
            r#"{"type":"tool.execution_start","data":{"toolCallId":"t1","toolName":"grep","arguments":{"pattern":"\"type\":\"session.shutdown\""}}}"#,
            r#"{"type":"tool.execution_complete","data":{"toolCallId":"t1","result":{"type":"session_end"}}}"#,
            r#"{"type":"session_end","data":{}}"#,
        ] {
            let ends = decode(line)
                .into_iter()
                .any(|e| matches!(e, AgentEvent::SessionEnd { .. }));
            assert!(!ends, "{line}");
        }
    }

    #[test]
    fn a_usage_record_with_no_fresh_tokens_counts_none() {
        // A reading of zero would be pushed into a monotone accumulator, while
        // the call's model is still the one it ran on.
        for data in [
            r#"{"usage":{"model":"m"}}"#,
            r#"{"usage":{"model":"m","inputTokens":900,"outputTokens":0,"cacheReadTokens":900,"cacheWriteTokens":0}}"#,
        ] {
            let line = format!(
                r#"{{"type":"session.usage_record","data":{data},"id":"e2","timestamp":"t","parentId":null}}"#
            );
            let evs = decode(&line);
            assert!(
                !evs.iter().any(|e| matches!(e, AgentEvent::Usage { .. })),
                "{data}"
            );
            assert!(
                evs.iter()
                    .any(|e| matches!(e, AgentEvent::ModelInfo { model: Some(m), .. } if m == "m")),
                "{data}"
            );
        }
    }

    #[test]
    fn ephemeral_unknown_and_malformed_lines_are_ignored_not_panicked() {
        assert!(
            decode(r#"{"type":"session.idle","data":{},"id":"i","timestamp":"t","parentId":null}"#)
                .is_empty()
        );
        assert!(decode(r#"{"type":"assistant.message_delta","data":{},"id":"d","timestamp":"t","parentId":null}"#).is_empty());
        assert!(
            decode(r#"{"type":"tool.execution_start","id":"n","timestamp":"t","parentId":null}"#)
                .is_empty()
        );
        assert!(decode_copilot_line(PATH, SOURCE_NAME, json!("not an object")).is_empty());
        assert!(decode_copilot_line(PATH, SOURCE_NAME, json!(["array"])).is_empty());
    }

    /// Its running call gets no end of its own
    /// (`copilot/fixtures/esc-refusal-hermetic`).
    #[test]
    fn an_abort_ends_the_roots_turn_and_a_subagents_none() {
        let abort = json!({"type": "abort", "data": {"reason": "user_initiated"}, "id": "i",
            "timestamp": "t", "parentId": null});
        let decoded = |line| decode_copilot_line(PATH, SOURCE_NAME, line);
        assert_eq!(decoded(abort.clone()), [AgentEvent::turn_end(root())]);
        let mut childs = abort;
        childs["agentId"] = json!("call_1");
        assert_eq!(decoded(childs), []);
    }

    #[test]
    fn no_event_namespace_breadcrumbs_however_new() {
        for kind in [
            "telepathy.transmit",
            "assistant.message_delta",
            "mcp.tools.list_changed",
            "hook.progress",
            "session.idle",
            "user.message",
            "factory.run_updated",
        ] {
            let line = format!(
                r#"{{"type":"{kind}","data":{{}},"id":"i","timestamp":"t","parentId":null}}"#
            );
            let quiet = crate::test_capture::capture_logs(|| {
                assert!(decode(&line).is_empty());
            });
            assert!(
                !quiet.contains(crate::source::drift::TARGET),
                "event {kind:?} carries nothing we read, so it must stay out of the drift log:\n{quiet}"
            );
        }
    }

    #[test]
    fn session_start_without_session_id_registers_root_with_empty_id() {
        let line = r#"{"type":"session.start","data":{"version":1},"id":"x","timestamp":"t","parentId":null}"#;
        match &decode(line)[..] {
            [
                AgentEvent::SessionStart {
                    agent_id,
                    source,
                    session_id,
                    cwd,
                    parent_id,
                },
            ] => {
                assert_eq!(*agent_id, root());
                assert_eq!(source, "copilot");
                assert_eq!(session_id, "", "missing sessionId → empty fallback");
                assert_eq!(cwd, Path::new(""), "no context.cwd → empty path");
                assert_eq!(*parent_id, None);
            }
            other => panic!("expected one SessionStart, got {other:?}"),
        }
    }

    #[test]
    fn tool_execution_start_with_data_but_no_tool_call_id_is_ignored() {
        let line = r#"{"type":"tool.execution_start","data":{"toolName":"view"},"id":"x","timestamp":"t","parentId":null}"#;
        assert!(
            decode(line).is_empty(),
            "no toolCallId → no ToolUseStart (can't key the tool)"
        );
    }

    #[test]
    fn tool_execution_complete_with_data_but_no_tool_call_id_is_ignored() {
        let line = r#"{"type":"tool.execution_complete","data":{"success":true},"id":"x","timestamp":"t","parentId":null}"#;
        assert!(
            decode(line).is_empty(),
            "no toolCallId → no ToolUseEnd (can't key the tool)"
        );
    }

    #[test]
    fn tool_execution_start_without_tool_name_still_emits_tool_use_start_keyed_on_call_id() {
        let line = r#"{"type":"tool.execution_start","data":{"toolCallId":"tc1","arguments":{}},"id":"x","timestamp":"t","parentId":null}"#;
        match &decode(line)[..] {
            [
                AgentEvent::ToolUseStart {
                    agent_id,
                    tool_use_id,
                    detail: Some(d),
                    ..
                },
            ] => {
                assert_eq!(*agent_id, root());
                assert_eq!(tool_use_id.as_deref(), Some("tc1"));
                assert_eq!(d.tool(), "?");
            }
            other => panic!("expected one ToolUseStart, got {other:?}"),
        }
    }

    #[test]
    fn session_task_complete_ends_the_roots_turn() {
        let line = r#"{"type":"session.task_complete","data":{},"id":"x","timestamp":"t","parentId":null}"#;
        match &decode(line)[..] {
            [AgentEvent::TurnEnd { agent_id, .. }] => assert_eq!(*agent_id, root()),
            other => panic!("expected one root TurnEnd, got {other:?}"),
        }
    }

    #[test]
    fn a_subagents_task_complete_ends_no_activity() {
        let line = serde_json::json!({
            "type": "session.task_complete",
            "data": {"summary": "done", "success": true},
            "agentId": "call_X",
            "parentId": "p"
        })
        .to_string();
        let evs = decode(&line);
        assert!(evs.is_empty(), "got {evs:?}");
    }

    #[test]
    fn subagent_started_without_any_child_key_is_ignored() {
        let line = r#"{"type":"subagent.started","data":{"agentDisplayName":"X"},"id":"x","timestamp":"t","parentId":null}"#;
        assert!(
            decode(line).is_empty(),
            "un-keyable child → no SessionStart/Rename"
        );
        let empty_aid = r#"{"type":"subagent.started","data":{"agentDisplayName":"X"},"id":"x","timestamp":"t","parentId":null,"agentId":""}"#;
        assert!(
            decode(empty_aid).is_empty(),
            "an empty agentId is not a usable key"
        );
    }

    #[test]
    fn subagent_completed_without_any_child_key_is_ignored() {
        let completed = r#"{"type":"subagent.completed","data":{"agentName":"rom"},"id":"x","timestamp":"t","parentId":null}"#;
        assert!(
            decode(completed).is_empty(),
            "un-keyable completed child → no SessionEnd"
        );
        let failed = r#"{"type":"subagent.failed","data":{"agentName":"rom"},"id":"x","timestamp":"t","parentId":null}"#;
        assert!(
            decode(failed).is_empty(),
            "the failed arm shares the same keying gate"
        );
    }

    #[cfg(feature = "native")]
    #[test]
    fn copilot_home_honors_non_empty_env_override() {
        let home = tempfile::tempdir().unwrap();
        let fallback = Some(home.path().join(".copilot"));
        let pinned = [
            ("HOME", Some(home.path().as_os_str())),
            ("USERPROFILE", Some(home.path().as_os_str())),
        ];
        temp_env::with_vars(pinned, || {
            temp_env::with_var("COPILOT_HOME", Some("/custom/cp"), || {
                assert_eq!(
                    copilot_home(),
                    Some(PathBuf::from("/custom/cp")),
                    "a non-empty COPILOT_HOME is used verbatim"
                );
            });

            for blank in ["", "   "] {
                temp_env::with_var("COPILOT_HOME", Some(blank), || {
                    assert_eq!(copilot_home(), fallback, "COPILOT_HOME {blank:?}");
                });
            }

            temp_env::with_var_unset("COPILOT_HOME", || {
                assert_eq!(copilot_home(), fallback, "unset COPILOT_HOME");
            });
        });
    }

    #[cfg(feature = "native")]
    #[test]
    fn copilot_home_is_none_with_no_home_and_no_override() {
        assert_eq!(resolve_copilot_home(None, None), None);
    }
}
