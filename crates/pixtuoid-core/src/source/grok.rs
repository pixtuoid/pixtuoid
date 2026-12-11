//! Grok Build source (`grok`, xai-org/grok-build) — TRANSCRIPT-BEARING with a
//! hook install target (the CC/Codex class: both transports). Upstream cites
//! are `xai-org/grok-build` at `2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8`, its
//! last public sync, whose `xai-grok-shell` is 1.0.45
//! (`crates/codegen/xai-grok-shell/Cargo.toml:4`).
//! No public commit maps to the 1.0.92 pin, whose `--version` names the
//! unpublished `b06756fd6256` (`grok/fixtures/two-turn-hermetic/provenance.json`):
//! where a 1.0.92 recording reaches a claim, it is the authority.
//!
//! - **Transcript**: `{grok_home}/sessions/<enc-cwd>/<session-id>/updates.jsonl`
//!   is append-ONLY (`crates/codegen/xai-grok-shell/src/session/storage/jsonl/mod.rs:678`),
//!   even `/rewind` appending a `rewind_marker` (`storage/mod.rs:2060-2079`). Its
//!   SIBLINGS `chat_history.jsonl` and `rewind_points.jsonl` are REWRITTEN whole
//!   via temp+rename (`jsonl/mod.rs:610-614`, `:1742-1749`, `:1808`) — never tail them.
//! - **Hooks**: JSON payload on stdin with **camelCase field names and
//!   snake_case event values** (`crates/codegen/xai-grok-hooks/src/event.rs:78-180`,
//!   `:357-375`), hence the claims-all custom decoder below. Nine of those keys
//!   are also copied in snake_case, and `hook_event_name` carries CC's
//!   PascalCase name; the camelCase keys stay authoritative (`:377-404`). A
//!   long-running hook blocks the UI
//!   (`crates/codegen/xai-grok-pager/docs/user-guide/10-hooks.md:678`), so the
//!   shim's `WRITE_TIMEOUT` bound matters here.
//! - **Keying**: `sessionId` is the transcript's parent-DIR name (upstream joins
//!   the id into `session_dir`, `jsonl/mod.rs:185-190`; `grok_id_from_path`
//!   mirrors it), and a subagent's `subagentId` is the `sessionId` its own tool
//!   hooks carry (`grok/fixtures/subagent-hermetic`). Hook and watcher keys
//!   therefore coalesce.
//! - **Subagents**: children persist as FLAT siblings in the sessions tree and fire
//!   NO `session_start` hook of their own (`grok/fixtures/subagent-hermetic`): the
//!   parent's `subagent_start` hook or `subagent_spawned` line registers a child, and
//!   its own `session_end` (or the parent's `subagent_finished` line) ends it.
//! - **Exit profile**: a TUI `/exit` fires `session_end`
//!   (`grok/fixtures/two-turn-hermetic`, `permission-hermetic`); a kill or a
//!   crash fires none and leaves the session in grok's crash-recovery registry
//!   `{grok_home}/active_sessions.json`, which a clean exit clears
//!   (`crates/codegen/xai-grok-active-sessions/src/lib.rs:1-2`). The liveness
//!   ladder over that registry is the exit authority. No open-FD probe is
//!   possible: each append opens and drops its handle (`jsonl/mod.rs:418-433`).

use crate::source::decoder::DecodeResult as Result;
use serde_json::Value;
use std::path::{Path, PathBuf};

use crate::AgentId;
use crate::source::decoder::Hook;
use crate::source::decoder::{
    MAX_DECODED_FIELD_CHARS, PathKind, ellipsize, non_empty, required, required_or_err,
};
use crate::source::registry::{
    ChildEndInference, Envelope, FocusChannel, HookDecoding, HookObject, Hyphen, SessionField,
    SourceCaps, SourceDescriptor, SourceKind, Transcript,
};
use crate::source::{AgentEvent, RequestKeys, ToolDetail};
use crate::state::TurnKey;

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::GrokSource;

/// The Grok Build source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "grok";

pub(crate) const DESCRIPTOR: SourceDescriptor = SourceDescriptor {
    name: SOURCE_NAME,
    display_name: "Grok Build",
    label_prefix: "gk",
    verified_version: "1.0.106",
    version_probe: Some(&["grok", "--version"]),
    version_hyphen: Hyphen::Prerelease,
    home_env: Some(HOME_ENV),
    kind: SourceKind::Agent {
        transcript: Some(Transcript {
            line_decoder: decode_grok_line,
            id_from_path: grok_id_from_path,
            // Session dirs carry siblings rewritten whole (the module doc's
            // transcript) that must never be tailed.
            classifier: classify_path,
            head_filter: None,
            meta_file: None,
            // Always-None: grok lines carry no cwd (`grok/fixtures/subagent-hermetic`)
            // — the URL-encoded group dir does, applied via the watcher's cwd deriver.
            cwd_extractor: extract_grok_cwd,
            parent_extractor: None,
            #[cfg(feature = "native")]
            native: native::TRANSCRIPT,
        }),
        hook: Some(HookDecoding::ClaimsAll {
            envelope: ENVELOPE,
            decode: decode_grok_hook_payload,
            cross_fired: None,
        }),
        caps: SourceCaps {
            // A kill or a crash fires no hook (the module doc's exit profile), and
            // the probe over `active_sessions.json` reads nothing off Unix
            // (`native.rs:76-81`) and never sees a headless run, registered there
            // only under `GROK_TRACK_HEADLESS`
            // (`crates/codegen/xai-grok-pager/src/headless.rs:1078-1086`).
            exits_can_go_unseen: true,
            // Every prompt fires `user_prompt_submit` (→ SessionStart) but a
            // message relayed to a running subagent from its parent: upstream
            // skips the hook for `InputAuthority::ModelAuthoredUntrusted` input
            // (`session/acp_session_impl/turn.rs:909`), the authority of
            // `ParentAgentMessage` and `ParentHumanMessage`
            // (`session/mod.rs:179-195`), both under
            // `crates/codegen/xai-grok-shell/src/`. So a swept LIVE session walks
            // back in on the next prompt that fires it, and one no hook reaches on the
            // `turn_completed` line that ends each turn, a tool-less one's
            // included (`grok/fixtures/model-error-hermetic`).
            re_registers_each_turn: true,
            // A child is parented by its parent's `subagent_start` hook or
            // `subagent_spawned` line before it runs, so its own events keep
            // the parent fresh (`scope::refresh_lineage`).
            delegations_are_hook_silent: false,
            // A spawn can return while its child runs: a background one at once
            // (`grok/fixtures/background-subagent-hermetic`), a blocking one past
            // its await budget
            // (`crates/codegen/xai-grok-tools/src/implementations/grok_build/task/mod.rs:722-741`,
            // `task/types.rs:456-459`). Every child ends on its
            // own `session_end` hook and its parent's `subagent_finished` line
            // (`grok/fixtures/subagent-hermetic`), which upstream writes for each
            // outcome (`crates/codegen/xai-grok-shell/src/extensions/notification.rs:815-825`).
            child_end_inference: ChildEndInference::None,
            child_hooks_unnamed: false,
            brackets_turns: false,
        },
        // `active_sessions.json` maps session_id → pid with an `opened_at` recycle
        // guard (`crates/codegen/xai-grok-active-sessions/src/lib.rs:15-21`); a
        // shim stamp would shadow it with a walk carrying no guard (#527).
        focus: FocusChannel::TranscriptProbe,
    },
    #[cfg(feature = "native")]
    native: native::NATIVE,
};

/// xAI's private JSON-RPC method namespace.
const XAI_SESSION_UPDATE_METHOD: &str = "_x.ai/session/update";

const XAI_SUBAGENT_SPAWNED: &str = "subagent_spawned";
const XAI_SUBAGENT_FINISHED: &str = "subagent_finished";
const XAI_TURN_COMPLETED: &str = "turn_completed";
const XAI_HOOK_EXECUTION: &str = "hook_execution";
const SESSION_END: &str = "session_end";

/// The hook field naming the event, in grok's own camelCase payload.
pub(crate) const HOOK_EVENT_NAME: &str = "hookEventName";

/// Whether grok cross-fired a payload through Claude Code's or cursor's hooks: it scans
/// `~/.claude/settings.json` AND `~/.cursor/hooks.json` BY DEFAULT
/// (`crates/codegen/xai-grok-pager/docs/user-guide/10-hooks.md:67-77`) and fires the
/// shim installed there with its OWN camelCase payload, so a duplicate arrives
/// tagged `claude-code`/`cursor` beside the grok-tagged one. It tests only for the key,
/// so no row whose own payloads carry `hookEventName` (grok's, antigravity's) may name it.
pub(crate) fn cross_fired_through_another_config(obj: &HookObject) -> bool {
    obj.contains_key(HOOK_EVENT_NAME)
}

/// Where grok's payload names its event and session: `HookEventEnvelope`'s camelCase keys
/// (`crates/codegen/xai-grok-hooks/src/event.rs:358-361`), whose `sessionId` is no
/// `Option`.
const ENVELOPE: Envelope = Envelope {
    event_field: HOOK_EVENT_NAME,
    session_field: SessionField {
        within: None,
        field: "sessionId",
    },
};

/// Decode one grok hook payload (already identified by
/// `_pixtuoid_source == "grok"`), keyed on `sessionId`.
///
/// `user_prompt_submit` maps to `SessionStart` too, beside its turn's start:
/// it is a re-registration carrier [`DESCRIPTOR`]'s `re_registers_each_turn` names.
///
/// # Errors
///
/// If an event keyed on or parented by its session lacks `sessionId`, or
/// `subagent_start` lacks `subagentId`.
pub(crate) fn decode_grok_hook_payload(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    let (obj, event) = (hook.obj, hook.event);
    let cwd = non_empty(obj, "cwd").or_else(|| non_empty(obj, "workspaceRoot"));
    // Read only by the arms that use it, as a key or a child's parent: an
    // ignored notice keys on nothing.
    let session = || -> Result<(AgentId, &str)> {
        let key = hook.session()?;
        Ok((AgentId::from_parts(SOURCE_NAME, key), key))
    };
    let identity = |agent_id, key: &str| {
        AgentEvent::identity(agent_id, SOURCE_NAME, key, cwd.map(PathBuf::from))
    };
    let start = |agent_id, key: &str| AgentEvent::SessionStart {
        agent_id,
        source: SOURCE_NAME.to_string(),
        session_id: key.to_string(),
        cwd: cwd.unwrap_or("").into(),
        parent_id: None,
    };
    let tool_use_id = || {
        obj.get("toolUseId")
            .and_then(|s| s.as_str())
            .map(String::from)
    };

    Ok(Some(match event {
        "session_start" => {
            // grok's payload ALSO carries a public `source` field, "new" or
            // "load" (`crates/codegen/xai-grok-hooks/src/event.rs:413-414`,
            // `crates/codegen/xai-grok-shell/src/agent/mvp_agent/agent_ops.rs:5075`):
            // the start REASON, exactly CC's overload. Never read it:
            // attribution comes ONLY from `_pixtuoid_source`, else agents split
            // into un-reapable ghosts.
            let (agent_id, key) = session()?;
            vec![start(agent_id, key)]
        }
        "user_prompt_submit" => {
            let (agent_id, key) = session()?;
            let mut evs = vec![start(agent_id, key)];
            // Upstream fires it with the turn's prompt id, the key the
            // transcript's `turn_completed` ends the turn by
            // (`crates/codegen/xai-grok-shell/src/session/acp_session_impl/turn.rs:909-917`).
            if let Some(prompt) = required(SOURCE_NAME, event, "promptId", |k| non_empty(obj, k)) {
                evs.push(AgentEvent::TurnStart {
                    agent_id,
                    turn: TurnKey::Id(prompt.into()),
                });
            }
            evs
        }
        "pre_tool_use" => {
            let (agent_id, key) = session()?;
            let tool =
                required(SOURCE_NAME, event, "toolName", |k| obj.get(k)?.as_str()).unwrap_or("?");
            vec![
                identity(agent_id, key),
                AgentEvent::ToolUseStart {
                    agent_id,
                    tool_use_id: tool_use_id(),
                    detail: Some(grok_tool_detail(tool, obj.get("toolInput"))),
                    copy_id: None,
                },
            ]
        }
        // A FAILED tool fires `post_tool_use_failure` INSTEAD OF
        // `post_tool_use` (`grok/fixtures/tool-error-hermetic`); a DENIED one
        // fires `permission_denied` and never runs at all
        // (`grok/fixtures/permission-hermetic`). All three close the activity,
        // which also resolves a permission `UserActionRequest` gated on this tool —
        // right for the denied case: the prompt is answered, so the sprite must
        // not stay RequiresAction.
        "post_tool_use" | "post_tool_use_failure" | "permission_denied" => {
            let (agent_id, key) = session()?;
            vec![
                identity(agent_id, key),
                AgentEvent::ToolUseEnd {
                    agent_id,
                    tool_use_id: tool_use_id(),
                },
            ]
        }
        "notification" => {
            let kind = required(SOURCE_NAME, event, "notificationType", |k| {
                obj.get(k)?.as_str()
            })
            .unwrap_or("?");
            match kind {
                // Queued as the prompt is requested
                // (`crates/codegen/xai-grok-workspace/src/permission/manager/mod.rs:1363-1369`)
                // and fired from a listener task
                // (`crates/codegen/xai-grok-shell/src/session/acp_session_impl/updates.rs:969-983`),
                // so it precedes the answer (`grok/fixtures/permission-hermetic`). No
                // event reports an approval
                // (`HookEventName`, `crates/codegen/xai-grok-hooks/src/event.rs:78-180`):
                // the tool proceeds, and its post_tool_use End clears the gate; a
                // denial fires permission_denied (same End, above).
                "permission_prompt" | "elicitation_dialog" => {
                    let (agent_id, key) = session()?;
                    let msg = non_empty(obj, "message").unwrap_or(kind);
                    vec![
                        identity(agent_id, key),
                        AgentEvent::user_action_request(
                            agent_id,
                            Some(ellipsize(msg, MAX_DECODED_FIELD_CHARS)),
                            RequestKeys::default(),
                        ),
                    ]
                }
                // `idle_prompt` fires about a minute after the session settles
                // (`crates/codegen/xai-grok-pager/docs/user-guide/10-hooks.md:381`)
                // — idle, not blocked; a RequiresAction would misrender every lunch
                // break as a permission prompt. `agent_error` reports a turn's
                // failed or exhausted retries
                // (`crates/codegen/xai-grok-shell/src/session/acp_session_impl/hook_dispatch.rs:61-78`),
                // an errored TURN its transcript's `turn_completed` ends
                // (`grok/fixtures/model-error-hermetic`). `task_complete` announces
                // a background task finishing and names no call
                // (`crates/codegen/xai-grok-shell/src/tools/notification_bridge.rs:608-614`),
                // so nothing to close. All matched explicitly so none spams the
                // breadcrumb.
                "idle_prompt" | "agent_error" | "task_complete" => vec![],
                other => {
                    crate::source::drift::unknown_event(SOURCE_NAME, &format!("{event}:{other}"));
                    vec![]
                }
            }
        }
        "subagent_start" => {
            let (agent_id, _) = session()?;
            let child_session_id = subagent_child_key(obj, event)?;
            vec![AgentEvent::SessionStart {
                agent_id: AgentId::from_parts(SOURCE_NAME, &child_session_id),
                source: SOURCE_NAME.to_string(),
                session_id: child_session_id,
                // The parent's session fires it
                // (`crates/codegen/xai-grok-shell/src/session/acp_session_impl/updates.rs:726-733`),
                // so its cwd is the PARENT's — correct for the default
                // inherited-cwd child. A worktree-ISOLATED child
                // (`crates/codegen/xai-grok-pager/docs/user-guide/16-subagents.md:155`)
                // runs elsewhere, leaving only its outfit-palette cwd key
                // parent-tinted: accepted residual.
                cwd: cwd.unwrap_or("").into(),
                parent_id: Some(agent_id),
            }]
        }
        SESSION_END => vec![AgentEvent::SessionEnd {
            agent_id: session()?.0,
            as_child: false,
        }],
        _ => return Ok(None),
    }))
}

/// The child's `subagentId`, the `sessionId` its own tool hooks carry and its
/// flat transcript dir's name (`grok/fixtures/subagent-hermetic`), so the keys
/// coalesce.
fn subagent_child_key(obj: &serde_json::Map<String, Value>, event: &str) -> Result<String> {
    required_or_err(SOURCE_NAME, Some(event), "subagentId", |k| {
        non_empty(obj, k)
    })
    .map(String::from)
}

/// The TRANSCRIPT lane's twin of [`subagent_child_key`]: the same id under
/// `child_session_id`, breadcrumbed when absent. Shared by both subagent arms so
/// the non-empty guard cannot be applied to one and forgotten on the other — an
/// `""` mints a phantom child parented to the real session.
fn transcript_child_key<'u>(
    update: &'u serde_json::Map<String, Value>,
    tag: &str,
) -> Option<&'u str> {
    required(SOURCE_NAME, tag, "child_session_id", |k| {
        non_empty(update, k)
    })
}

/// Grok tool detail: `"name: target"` over grok's snake_case tool vocabulary,
/// and [`SPAWN_TOOL`] a `Task`.
fn grok_tool_detail(tool: &str, args: Option<&Value>) -> ToolDetail {
    if tool == SPAWN_TOOL {
        return ToolDetail::Task;
    }
    const KEYS: &[&str] = &[
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "description",
    ];
    crate::source::decoder::generic_keyed_detail(tool, args, KEYS)
}

/// Decode one `updates.jsonl` line, shaped `{"timestamp":<unix-secs>,
/// "method":…,"params":{"sessionId":…,"update":{"sessionUpdate":"<tag>",…}}}`,
/// where ACP notifications use camelCase fields and the xAI extension's fields
/// are verbatim snake_case Rust names (`rename_all` covers only the tag).
///
/// The message/thought/plan chunks decode to nothing: a chunk has no paired
/// end, and the coalescer may even land an xAI line BEFORE the buffered text
/// that preceded it, so chunk ordering is not activity truth.
///
/// The agent id is derived from the PATH (`grok_id_from_path`), NEVER the
/// line's `sessionId`: the path is the watcher's id space, and the two are
/// equal by construction. The hook transport keys on the same string, so both
/// transports' facts of a call (hook `toolUseId` == ACP `toolCallId`) meet on
/// one record.
pub(crate) fn decode_grok_line(path: &str, source: &str, v: Value) -> Vec<AgentEvent> {
    let agent_id = AgentId::from_parts(source, &grok_id_from_path(Path::new(path)));
    let Some(method) = v.get("method").and_then(|m| m.as_str()) else {
        return vec![];
    };
    let Some(update) = v.pointer("/params/update").and_then(|u| u.as_object()) else {
        return vec![];
    };
    let Some(tag) = update.get("sessionUpdate").and_then(|t| t.as_str()) else {
        return vec![];
    };
    let mut evs = match method {
        // A FRESH `tool_call`'s `title` is the RAW tool name (the human label
        // like "Execute `cat note.txt`" appears only on later
        // `tool_call_update`s), so it reads as the hook side's tool name.
        crate::source::acp::SESSION_UPDATE_METHOD => {
            crate::source::acp::decode_session_update(agent_id, update, |title| {
                grok_tool_detail(title, None)
            })
        }
        // xAI private extension namespace — ACP reserves the `_` prefix for
        // implementation-specific methods
        // (https://agentclientprotocol.com/protocol/v1/extensibility#extension-methods),
        // so none of this is ACP vocabulary.
        XAI_SESSION_UPDATE_METHOD => match tag {
            XAI_SUBAGENT_SPAWNED => {
                let Some(child_key) = transcript_child_key(update, tag) else {
                    return vec![];
                };
                let child = AgentId::from_parts(SOURCE_NAME, child_key);
                let mut evs = vec![AgentEvent::SessionStart {
                    agent_id: child,
                    source: SOURCE_NAME.to_string(),
                    session_id: child_key.to_string(),
                    // The line carries no cwd; the child's own flat transcript
                    // or its tool hooks back-fill it.
                    cwd: PathBuf::new(),
                    parent_id: Some(agent_id),
                }];
                if let Some(label) =
                    non_empty(update, "description").or_else(|| non_empty(update, "subagent_type"))
                {
                    evs.push(AgentEvent::Rename {
                        agent_id: child,
                        label: ellipsize(label, MAX_DECODED_FIELD_CHARS),
                    });
                }
                evs
            }
            XAI_SUBAGENT_FINISHED => {
                let Some(child_key) = transcript_child_key(update, tag) else {
                    return vec![];
                };
                vec![AgentEvent::SessionEnd {
                    agent_id: AgentId::from_parts(SOURCE_NAME, child_key),
                    as_child: true,
                }]
            }
            // Written on every terminal of a turn (`emit_turn_completed`,
            // `crates/codegen/xai-grok-shell/src/session/acp_session_impl/turn_end.rs:384-416`),
            // under the prompt id its hook started it by: a
            // required pairing key, so a blank one is drift, breadcrumbed and
            // dropped.
            XAI_TURN_COMPLETED => required(SOURCE_NAME, tag, "prompt_id", |k| non_empty(update, k))
                .map(|prompt| AgentEvent::keyed_turn_end(agent_id, TurnKey::Id(prompt.into())))
                .into_iter()
                .collect(),
            XAI_HOOK_EXECUTION => {
                if non_empty(update, "event_name") == Some(SESSION_END) {
                    vec![AgentEvent::SessionEnd {
                        agent_id,
                        as_child: false,
                    }]
                } else {
                    vec![]
                }
            }
            // grok emits many cosmetic xAI updates (diff_review, compaction,
            // rewind_marker, …), so an unhandled extension tag is a silent skip.
            _ => vec![],
        },
        _ => vec![],
    };
    // The model rides `_meta` on an ORDINARY update; keying on the
    // `model_changed` tag a real session never sends left the model unseen.
    evs.extend(AgentEvent::model_info(
        agent_id,
        update
            .get("_meta")
            .and_then(|m| m.get("modelId"))
            .and_then(|m| m.as_str()),
        None,
    ));
    evs
}

/// grok transcript lines carry NO cwd anywhere in their content — it exists
/// only as the URL-encoded GROUP-DIR name one level up — so the content
/// head-scan always yields nothing and [`grok_cwd_from_path`] is the real
/// cwd source.
pub(crate) fn extract_grok_cwd(_v: &Value) -> Option<PathBuf> {
    None
}

/// grok's spawn tool, by name: its model-facing schema has no `subagent_type`
/// (`crates/common/xai-tool-types/src/task.rs:26-32`).
const SPAWN_TOOL: &str = "spawn_subagent";

/// Only `updates.jsonl` is the tailable transcript. Every session dir carries
/// SIBLING `.jsonl` files that must never be walked: `chat_history.jsonl` and
/// `rewind_points.jsonl` are REWRITTEN via temp+rename (a tail would replay
/// whole files as fresh events and mint a second path-keyed sprite), and
/// `feedback.jsonl`/`btw_history.jsonl`/`prompt_history.jsonl` are not session
/// streams at all.
pub(crate) fn classify_path(p: &Path) -> PathKind {
    if p.file_name().and_then(|n| n.to_str()) == Some("updates.jsonl") {
        PathKind::Session
    } else {
        PathKind::Ignored
    }
}

/// Session id from a transcript path: the PARENT-DIR name, the filename stem
/// being the constant `updates`. Equal to every hook event's `sessionId`, so
/// the two transports coalesce.
pub(crate) fn grok_id_from_path(path: &Path) -> String {
    path.parent()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// The session's cwd from a transcript path: the GRANDPARENT dir name is
/// grok's `encode_cwd_dirname(cwd)`
/// (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-config/src/paths.rs#L58-L78>).
/// Mirrors upstream `decode_cwd_from_dirname` (`#L80-L96`) exactly — URL-decode
/// the name and accept it only when it looks absolute; otherwise it is the
/// `{slug}-{blake3_hex16}` long-path form, whose original cwd upstream records
/// in a sibling `.cwd` file (`#L159-L163`).
#[cfg(feature = "native")]
pub(crate) fn grok_cwd_from_path(path: &Path) -> Option<PathBuf> {
    let group = path.parent()?.parent()?;
    let name = group.file_name()?.to_str()?;
    if let Some(decoded) = percent_decode(name) {
        // Upstream's own absolute-path test distinguishes the two encodings.
        if decoded.starts_with('/') || (cfg!(windows) && decoded.chars().nth(1) == Some(':')) {
            return Some(PathBuf::from(decoded));
        }
    }
    let raw = read_bounded(&group.join(".cwd"), MAX_CWD_FILE_BYTES)?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

/// A `.cwd` file holds one path, so the cap only guards a planted file.
#[cfg(feature = "native")]
const MAX_CWD_FILE_BYTES: u64 = 4096;

#[cfg(feature = "native")]
fn read_bounded(path: &Path, cap: u64) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut buf = String::new();
    f.take(cap).read_to_string(&mut buf).ok()?;
    Some(buf)
}

/// Pure `%XX` percent-decoding. Upstream's `urlencoding::encode`, 2.1.3
/// (<https://github.com/kornelski/rust_urlencoding/blob/3cc277fc4e577a0bef99294d7ab9bc85232f0730/src/enc.rs#L68-L74>),
/// never emits `+` for a space, so `+` passes through literally.
#[cfg(feature = "native")]
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3)?;
            let hi = (hex[0] as char).to_digit(16)?;
            let lo = (hex[1] as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The grok home dir, matching grok-build's own `grok_home()`
/// (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-dirs/src/lib.rs#L61-L97>):
/// [`user_grok_home`], else `<cwd>/.grok` (upstream's `default_grok_home`). The
/// watcher, the liveness probe and the installer's detection route through
/// here; the installed hooks file through [`user_grok_home`], so the watched
/// root, the installed hooks file and the probed registry can never disagree.
///
/// Not mirrored: upstream `dunce::canonicalize`s the DEFAULT home before joining
/// `.grok`, never `$GROK_HOME` (`#L41-L59`), so under a SYMLINKED `$HOME` its
/// path string differs from ours while naming the same directory. Unobservable
/// because the exposed surface — the sessions WATCH ROOT — is opened, not
/// string-compared, and both forms resolve through the link to one dir.
pub fn grok_home() -> PathBuf {
    resolve_grok_home(user_grok_home(), || {
        // Upstream canonicalizes `"."`, keeping it verbatim where that fails.
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    })
}

/// grok's home with no cwd fallback, upstream's `user_grok_home()`
/// (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-dirs/src/lib.rs#L94-L97>),
/// the root its hook discovery scans: `GROK_HOME` UNCONDITIONALLY when set
/// (upstream takes the env var without an exists-check and `create_dir_all`s it,
/// `#L49-L59`, `#L81-L92` — the opposite of codex's existing-dir gate), else
/// `<home>/.grok` on EVERY OS (no XDG, no APPDATA), the home being
/// `std::env::home_dir()`'s (`#L33-L39`), so
/// [`crate::platform::user_home_opt`]'s; none with neither.
pub fn user_grok_home() -> Option<PathBuf> {
    resolve_user_grok_home(
        crate::platform::path_env(HOME_ENV),
        crate::platform::user_home_opt(),
    )
}

const HOME_ENV: &str = "GROK_HOME";

/// The variables [`user_grok_home`] resolves from on this platform, any one
/// enough, so the ones an unresolved-home error names.
pub fn user_grok_home_inputs() -> Vec<&'static str> {
    vec![HOME_ENV, crate::platform::USER_HOME_VAR]
}

/// Pure precedence core, separated so it's unit-testable without env mutation.
fn resolve_user_grok_home(
    grok_home_env: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    grok_home_env.or_else(|| Some(home?.join(".grok")))
}

/// [`grok_home`]'s fallback, separated so it's unit-testable without a cwd.
fn resolve_grok_home(user: Option<PathBuf>, cwd: impl FnOnce() -> PathBuf) -> PathBuf {
    user.unwrap_or_else(|| cwd().join(".grok"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::decoder::{DecodeError, test_decode};

    fn cwd() -> PathBuf {
        PathBuf::from("/work")
    }

    #[test]
    fn grok_home_takes_env_unconditionally_even_when_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("missing");
        assert_eq!(
            resolve_user_grok_home(Some(missing.clone()), None),
            Some(missing)
        );
    }

    #[test]
    fn grok_home_falls_back_to_dot_grok_when_env_unset() {
        let expected = PathBuf::from("/home/u").join(".grok");
        assert_eq!(
            resolve_user_grok_home(None, Some(PathBuf::from("/home/u"))),
            Some(expected.clone())
        );
        assert_eq!(resolve_user_grok_home(None, None), None);
        assert_eq!(resolve_grok_home(Some(expected.clone()), cwd), expected);
        assert_eq!(resolve_grok_home(None, cwd), cwd().join(".grok"));
    }
    use serde_json::json;

    fn decode_all(v: Value) -> Vec<AgentEvent> {
        test_decode(SOURCE_NAME, &v).expect("decodes")
    }

    /// The payload's MAIN event is the LAST decoded one — activity arms
    /// prepend an `Identity`.
    fn decode(v: Value) -> AgentEvent {
        decode_all(v).pop().expect("at least one event")
    }

    fn payload(event: &str) -> Value {
        json!({
            "hookEventName": event,
            "sessionId": "0197fa30-sess",
            "cwd": "/Users/dev/proj",
            "workspaceRoot": "/Users/dev/proj",
            "timestamp": "2026-07-16T12:00:00Z"
        })
    }

    #[test]
    fn session_start_public_source_field_never_drives_attribution() {
        for reason in ["new", "load"] {
            let mut v = payload("session_start");
            v["source"] = json!(reason);
            match decode(v) {
                AgentEvent::SessionStart { source, .. } => assert_eq!(source, SOURCE_NAME),
                other => panic!("expected SessionStart, got {other:?}"),
            }
        }
    }

    #[test]
    fn an_ordinary_updates_meta_carries_the_model() {
        // The shape from grok/fixtures/permission-hermetic — `model_changed`
        // never appears in a real session.
        let evs = decode_line(json!({
            "method": "session/update",
            "params": {"sessionId": "s", "update": {
                "sessionUpdate": "user_message_chunk",
                "content": {"type": "text", "text": "hi"},
                "_meta": {"modelId": "grok-4.6"}
            }}
        }));
        assert!(
            evs.iter().any(
                |e| matches!(e, AgentEvent::ModelInfo { model: Some(m), .. } if m == "grok-4.6")
            ),
            "an update's _meta.modelId must reach ModelInfo, got {evs:?}"
        );
    }

    /// The transcript's `_meta.modelId` owns the model.
    #[test]
    fn session_start_decodes_no_model() {
        let mut v = payload("session_start");
        v["modelId"] = json!("grok-4-code");
        assert!(matches!(
            &decode_all(v)[..],
            [AgentEvent::SessionStart { .. }]
        ));
    }

    /// A spawn's return never ends its child (the registry row's
    /// `child_end_inference: None`), so a blocking or background spawn alike is
    /// a Task: only the tool name makes one.
    #[test]
    fn every_spawn_is_a_task() {
        for args in [
            Some(json!({"background": false})),
            Some(json!({"background": true})),
            Some(json!({"description": "map the build"})),
            None,
        ] {
            let args = args.as_ref();
            assert!(grok_tool_detail(SPAWN_TOOL, args).is_task(), "{args:?}");
        }
        let read = json!({"background": false});
        assert!(!grok_tool_detail("read_file", Some(&read)).is_task());
    }

    #[test]
    fn tool_target_uses_grok_arg_vocabulary() {
        let mut v = payload("pre_tool_use");
        v["toolName"] = json!("read_file");
        v["toolInput"] = json!({"path": "src/lib.rs"});
        assert!(
            matches!(decode(v), AgentEvent::ToolUseStart { detail: Some(d), .. }
            if d.display() == "read_file: src/lib.rs")
        );
    }

    #[test]
    fn permission_and_elicitation_notifications_are_user_action_requests() {
        for kind in ["permission_prompt", "elicitation_dialog"] {
            let mut v = payload("notification");
            v["notificationType"] = json!(kind);
            v["message"] = json!("Tool permission requested");
            let evs = decode_all(v);
            assert_eq!(evs.len(), 2, "{kind}: Identity + UserActionRequest");
            assert!(
                matches!(&evs[1], AgentEvent::UserActionRequest { reason, .. }
                    if reason.as_deref() == Some("Tool permission requested")),
                "{kind} must decode to UserActionRequest"
            );
        }
    }

    #[test]
    fn user_action_request_reason_falls_back_to_the_notification_type() {
        let mut v = payload("notification");
        v["notificationType"] = json!("permission_prompt");
        assert!(
            matches!(decode(v), AgentEvent::UserActionRequest { reason, .. }
            if reason.as_deref() == Some("permission_prompt"))
        );
    }

    /// Zero events is the SAME observable for a knowingly-ignored type and an
    /// unrecognized one, so the test above cannot tell them apart — this one
    /// does, on the drift breadcrumb. `task_complete` fires on every
    /// background-task completion (the notification arm's cite), and
    /// `drift::unknown_event` is undeduped on the hook plane, so leaving it
    /// unmatched turns routine background work into a recurring "the wire
    /// changed" warning that `pixtuoid doctor` surfaces.
    #[test]
    fn known_notification_types_stay_silent_while_a_novel_one_breadcrumbs() {
        for known in ["idle_prompt", "agent_error", "task_complete"] {
            let mut v = payload("notification");
            v["notificationType"] = json!(known);
            let logs = crate::test_capture::capture_logs(|| {
                assert!(decode_all(v).is_empty());
            });
            assert!(
                !logs.contains(crate::source::drift::TARGET),
                "{known} is a KNOWN non-requires-action type — it must not breadcrumb, got:\n{logs}"
            );
        }
        // Control: the breadcrumb still fires for a genuinely new type, so the
        // assertions above are silence-by-recognition, not a dead detector.
        let mut novel = payload("notification");
        novel["notificationType"] = json!("some_future_nudge");
        let logs = crate::test_capture::capture_logs(|| {
            assert!(decode_all(novel).is_empty());
        });
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::UnknownEvent,
                &[("name", "notification:some_future_nudge")]
            ),
            "an unrecognized notificationType must still breadcrumb, got:\n{logs}"
        );
    }

    #[test]
    fn subagent_start_registers_the_child_under_the_parent() {
        let mut v = payload("subagent_start");
        v["subagentId"] = json!("0197fa31-child");
        v["subagentType"] = json!("explore");
        v["description"] = json!("map the build");
        // The parent transcript's `subagent_spawned` owns the child's label.
        match &decode_all(v)[..] {
            [
                AgentEvent::SessionStart {
                    agent_id,
                    session_id,
                    parent_id,
                    ..
                },
            ] => {
                assert_eq!(
                    *agent_id,
                    AgentId::from_parts(SOURCE_NAME, "0197fa31-child"),
                    "child keys on subagentId (== child session id)"
                );
                assert_eq!(session_id, "0197fa31-child");
                assert_eq!(
                    *parent_id,
                    Some(AgentId::from_parts(SOURCE_NAME, "0197fa30-sess")),
                    "parent link from the payload's (parent) sessionId"
                );
            }
            other => panic!("expected the child's SessionStart alone, got {other:?}"),
        }
    }

    #[test]
    fn subagent_rename_falls_back_to_type_when_description_absent() {
        let evs = decode_line(xai_line(json!({
            "sessionUpdate": "subagent_spawned",
            "child_session_id": "c",
            "subagent_type": "explore",
        })));
        assert!(matches!(&evs[1], AgentEvent::Rename { label, .. } if label == "explore"));
    }

    #[test]
    fn a_subagent_start_without_subagent_id_is_malformed() {
        assert!(
            test_decode(SOURCE_NAME, &payload("subagent_start")).is_err(),
            "subagent_start without subagentId must bail"
        );
    }

    fn missing(field: &str, logs: &str) -> bool {
        crate::source::drift::breadcrumbed(
            logs,
            SOURCE_NAME,
            crate::source::drift::DriftKind::MissingField,
            &[("field", field)],
        )
    }

    #[test]
    fn a_prompt_submit_hook_starts_its_turn() {
        let mut v = payload("user_prompt_submit");
        v["promptId"] = json!("prompt-1");
        let evs = decode_all(v);
        assert!(
            matches!(evs.as_slice(), [
                AgentEvent::SessionStart { .. },
                AgentEvent::TurnStart { agent_id, turn: TurnKey::Id(k) },
            ] if *agent_id == AgentId::from_parts(SOURCE_NAME, "0197fa30-sess") && &**k == "prompt-1"),
            "{evs:?}"
        );
        let logs = crate::test_capture::capture_logs(|| {
            let evs = decode_all(payload("user_prompt_submit"));
            assert!(
                matches!(evs.as_slice(), [AgentEvent::SessionStart { .. }]),
                "{evs:?}"
            );
        });
        assert!(missing("promptId", &logs), "{logs}");
    }

    #[test]
    fn nothing_to_key_on_is_malformed() {
        for payload in [
            json!({"hookEventName": SESSION_END}),
            // A cwd keys no session.
            json!({"hookEventName": SESSION_END, "cwd": "/r", "workspaceRoot": "/r"}),
        ] {
            let err = test_decode(SOURCE_NAME, &payload).err();
            assert!(
                matches!(
                    &err,
                    Some(DecodeError::Missing { context: Some(c), field: "sessionId", .. })
                        if c == SESSION_END
                ),
                "{payload}: {err:?}"
            );
        }
        assert!(test_decode(SOURCE_NAME, &json!({"sessionId": "s"})).is_err());
    }

    #[test]
    fn unregistered_events_bail_loudly() {
        // pre/post_compact and the stop hooks are deliberately unregistered.
        for ev in [
            "pre_compact",
            "post_compact",
            "stop",
            "stop_failure",
            "stop_cancelled",
            "subagent_stop",
            "PreToolUse",
            "bogus",
        ] {
            assert!(
                matches!(
                    test_decode(SOURCE_NAME, &payload(ev)),
                    Err(DecodeError::Unsupported { event, .. }) if event == ev
                ),
                "{ev} must reach refuse_unknown_event"
            );
        }
    }

    const TRANSCRIPT: &str =
        "/home/u/.grok/sessions/%2Fhome%2Fu%2Fproj/0197fa30-sess/updates.jsonl";

    fn decode_line(v: Value) -> Vec<AgentEvent> {
        decode_grok_line(TRANSCRIPT, SOURCE_NAME, v)
    }

    fn acp_line(update: Value) -> Value {
        json!({"timestamp": 1721131200u64, "method": "session/update",
               "params": {"sessionId": "0197fa30-sess", "update": update}})
    }

    #[test]
    fn grok_content_never_supplies_a_cwd_so_the_path_deriver_still_runs() {
        // `walk.rs` combines these as `content.or_else(path_deriver)`, so a
        // `Some(empty)` here would SHORT-CIRCUIT `grok_cwd_from_path` and land
        // the slot on the unknown-cwd short reap.
        assert_eq!(extract_grok_cwd(&json!({"cwd": "/Users/dev/proj"})), None);
    }

    #[cfg(all(feature = "native", not(windows)))]
    #[test]
    fn a_drive_letter_group_dir_is_not_absolute_off_windows() {
        // `C:/proj` percent-encoded: only the `cfg!(windows)` arm may accept a
        // drive letter, so off Windows this must fall through to the `.cwd`
        // sibling rather than read as an absolute path.
        let dir = tempfile::tempdir().unwrap();
        let group = dir.path().join("C%3A%2Fproj");
        std::fs::create_dir_all(group.join("0197fa30-sess")).unwrap();
        assert_eq!(
            grok_cwd_from_path(&group.join("0197fa30-sess").join("updates.jsonl")),
            None,
            "no .cwd sibling and a non-absolute decode resolves nothing"
        );
    }

    fn xai_line(update: Value) -> Value {
        json!({"timestamp": 1721131200u64, "method": "_x.ai/session/update",
               "params": {"sessionId": "0197fa30-sess", "update": update,
                          "_meta": {"eventId": "s-1"}}})
    }

    #[test]
    fn fresh_tool_call_line_is_tool_use_start_keyed_by_path() {
        // A FRESH tool_call OMITS `status` (`acp::decode_session_update`'s doc)
        // and its `title` is the RAW tool name (`grok/fixtures/tool-run-hermetic`).
        let evs = decode_line(acp_line(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_42",
            "title": "run_terminal_command",
            "kind": "execute",
            "rawInput": {"command": "cat note.txt"}
        })));
        assert_eq!(evs.len(), 1);
        match &evs[0] {
            AgentEvent::ToolUseStart {
                agent_id,
                tool_use_id,
                detail,
                ..
            } => {
                assert_eq!(
                    *agent_id,
                    AgentId::from_parts(SOURCE_NAME, "0197fa30-sess"),
                    "keyed by the PATH's parent-dir name, coalescing with hooks"
                );
                assert_eq!(tool_use_id.as_deref(), Some("call_42"));
                assert_eq!(
                    detail.as_ref().unwrap().display(),
                    "run_terminal_command",
                    "title IS the display (ACP carries no tool name)"
                );
            }
            other => panic!("expected ToolUseStart, got {other:?}"),
        }
    }

    #[test]
    fn terminal_tool_call_updates_end_the_activity_others_do_not() {
        for status in ["completed", "failed"] {
            let evs = decode_line(acp_line(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "call_42",
                "status": status
            })));
            assert!(
                matches!(&evs[..], [AgentEvent::ToolUseEnd { tool_use_id: Some(id), .. }]
                    if id == "call_42"),
                "{status} must end call_42"
            );
        }
        for update in [
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c", "status": "in_progress"}),
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c",
                   "content": [{"type": "content"}]}),
        ] {
            assert!(decode_line(acp_line(update)).is_empty());
        }
    }

    /// Each xAI tag reaches a real arm. The bare-word probe is a control — an
    /// unread tag must reach neither arm.
    #[test]
    fn each_xai_tag_reaches_an_arm() {
        let reaches = |tag: &str| {
            let mut evs = 0;
            let logs = crate::test_capture::capture_logs(|| {
                evs = decode_line(xai_line(json!({
                    "sessionUpdate": tag,
                    "child_session_id": "c", "subagent_id": "s",
                    "event_name": "session_end", "runs": [],
                })))
                .len();
            });
            evs > 0 || logs.contains(crate::source::drift::TARGET)
        };
        for tag in [
            XAI_SUBAGENT_SPAWNED,
            XAI_SUBAGENT_FINISHED,
            XAI_TURN_COMPLETED,
            XAI_HOOK_EXECUTION,
        ] {
            assert!(reaches(tag), "{tag} must reach a real arm");
        }
        assert!(
            !reaches("checkpoint_saved"),
            "an unread tag reaches neither"
        );
    }

    #[test]
    fn turn_completed_ends_its_turn_by_prompt_id() {
        let evs = decode_line(xai_line(
            json!({"sessionUpdate": "turn_completed", "prompt_id": "prompt-1"}),
        ));
        assert!(
            matches!(&evs[..], [AgentEvent::TurnEnd { turn: Some(TurnKey::Id(k)), .. }] if &**k == "prompt-1"),
            "got {evs:?}"
        );
        let logs = crate::test_capture::capture_logs(|| {
            let evs = decode_line(xai_line(json!({"sessionUpdate": "turn_completed"})));
            assert!(evs.is_empty(), "got {evs:?}");
        });
        assert!(missing("prompt_id", &logs), "{logs}");
    }

    #[test]
    fn message_chunks_plan_and_cosmetic_updates_decode_to_nothing() {
        for update in [
            json!({"sessionUpdate": "user_message_chunk", "content": {"type": "text", "text": "hi"}}),
            json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "yo"}}),
            json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "hm"}}),
            json!({"sessionUpdate": "plan", "entries": []}),
            json!({"sessionUpdate": "available_commands_update", "availableCommands": []}),
        ] {
            assert!(decode_line(acp_line(update)).is_empty());
        }
        for update in [
            json!({"sessionUpdate": "rewind_marker"}),
            json!({"sessionUpdate": "diff_review"}),
            json!({"sessionUpdate": "task_backgrounded", "task_id": "t"}),
            json!({"sessionUpdate": "task_completed", "task_id": "t"}),
        ] {
            assert!(decode_line(xai_line(update)).is_empty());
        }
    }

    #[test]
    fn subagent_spawned_line_registers_child_under_parent() {
        // Fields are snake_case verbatim; rename_all covers only the tag.
        let evs = decode_line(xai_line(json!({
            "sessionUpdate": "subagent_spawned",
            "subagent_id": "0197fa31-child",
            "parent_session_id": "0197fa30-sess",
            "child_session_id": "0197fa31-child",
            "subagent_type": "general-purpose",
            "description": "Investigate the bug"
        })));
        assert_eq!(evs.len(), 2);
        match &evs[0] {
            AgentEvent::SessionStart {
                agent_id,
                parent_id,
                session_id,
                ..
            } => {
                assert_eq!(
                    *agent_id,
                    AgentId::from_parts(SOURCE_NAME, "0197fa31-child")
                );
                assert_eq!(session_id, "0197fa31-child");
                assert_eq!(
                    *parent_id,
                    Some(AgentId::from_parts(SOURCE_NAME, "0197fa30-sess")),
                    "parent = the transcript's own (path-derived) id"
                );
            }
            other => panic!("expected child SessionStart, got {other:?}"),
        }
        assert!(matches!(&evs[1], AgentEvent::Rename { label, .. }
            if label == "Investigate the bug"));
    }

    #[test]
    fn transcript_subagent_arms_reject_an_empty_child_id_like_the_hook_twin() {
        for tag in ["subagent_spawned", "subagent_finished"] {
            let evs = decode_line(xai_line(json!({
                "sessionUpdate": tag,
                "child_session_id": "",
            })));
            assert!(
                evs.is_empty(),
                "{tag} with an empty child_session_id must decode to nothing, got {evs:?}"
            );
        }
    }

    /// `child_session_id` is required on every subagent update, so it alone keys
    /// the child (`crates/codegen/xai-grok-shell/src/extensions/notification.rs:679,753`
    /// at `37949780c144e37df692e3d669051a21fec24f20`): a line without it is not one
    /// grok writes.
    #[test]
    fn a_subagent_update_keys_its_child_by_child_session_id_alone() {
        for tag in ["subagent_spawned", "subagent_finished"] {
            let evs = decode_line(xai_line(json!({
                "sessionUpdate": tag,
                "subagent_id": "0197fa31-child",
            })));
            assert!(evs.is_empty(), "{tag}: {evs:?}");
        }
    }

    #[test]
    fn subagent_finished_line_ends_the_child_as_child() {
        let evs = decode_line(xai_line(json!({
            "sessionUpdate": "subagent_finished",
            "subagent_id": "0197fa31-child",
            "child_session_id": "0197fa31-child",
            "status": "completed",
            "tool_calls": 3, "turns": 2, "duration_ms": 4200
        })));
        assert!(
            matches!(&evs[..], [AgentEvent::SessionEnd { agent_id, as_child: true }]
                if *agent_id == AgentId::from_parts(SOURCE_NAME, "0197fa31-child"))
        );
    }

    #[test]
    fn hook_execution_session_end_is_the_persisted_end_marker() {
        // This line exists only because a SessionEnd hook is registered.
        let end = xai_line(json!({
            "sessionUpdate": "hook_execution",
            "event_name": "session_end",
            "runs": [{"name": "pixtuoid", "status": {"status": "success", "elapsedMs": 12}}]
        }));
        let evs = decode_line(end.clone());
        assert!(matches!(
            &evs[..],
            [AgentEvent::SessionEnd {
                as_child: false,
                ..
            }]
        ));
        for name in ["stop", "pre_tool_use"] {
            let evs = decode_line(xai_line(json!({
                "sessionUpdate": "hook_execution", "event_name": name, "runs": []
            })));
            assert!(
                evs.is_empty(),
                "hook_execution {name} must decode to nothing"
            );
        }
    }

    #[test]
    fn malformed_transcript_lines_never_panic_and_decode_to_nothing() {
        for v in [
            json!("just a string"),
            json!({"timestamp": 1}),
            json!({"method": "session/update"}),
            json!({"method": "session/update", "params": {"sessionId": "s"}}),
            json!({"method": "session/update", "params": {"update": "not an object"}}),
            json!({"method": "session/update", "params": {"update": {"noTag": true}}}),
            json!({"method": "bogus/method", "params": {"update": {"sessionUpdate": "tool_call"}}}),
        ] {
            assert!(decode_grok_line(TRANSCRIPT, SOURCE_NAME, v).is_empty());
        }
    }

    /// Nothing on grok's TRANSCRIPT axis breadcrumbs — not a new method, not a
    /// new ACP tag, not a per-token chunk. A name we never read is noise on both
    /// sides.
    #[test]
    fn no_transcript_line_breadcrumbs_however_new_its_method_or_tag() {
        for v in [
            json!({"timestamp": 1721131200u64, "method": "_x.ai/session/telemetry",
                   "params": {"sessionId": "s", "update": {"sessionUpdate": "beam"}}}),
            acp_line(json!({"sessionUpdate": "future_acp_capability_2027"})),
            acp_line(json!({"sessionUpdate": "agent_message_chunk"})),
            acp_line(json!({"sessionUpdate": "user_message_chunk"})),
            xai_line(json!({"sessionUpdate": "diff_review"})),
            xai_line(json!({"sessionUpdate": "rewind_marker_2027"})),
        ] {
            let quiet = crate::test_capture::capture_logs(|| {
                assert!(decode_line(v).is_empty(), "decodes to no events");
            });
            assert!(
                !quiet.contains(crate::source::drift::TARGET),
                "a transcript line we read nothing from reached the drift log:\n{quiet}"
            );
        }
    }

    /// A tool result QUOTING the end's line is content.
    #[test]
    fn an_end_line_quoted_in_a_tool_result_ends_nothing() {
        let quoted = acp_line(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "c",
            "rawOutput": {"text":
                "{\"method\":\"_x.ai/session/update\",\"params\":{\"update\":{\"sessionUpdate\":\"hook_execution\",\"event_name\":\"session_end\"}}}"}
        }));
        let ends = decode_line(quoted)
            .into_iter()
            .any(|e| matches!(e, AgentEvent::SessionEnd { .. }));
        assert!(!ends);
    }

    #[test]
    fn id_is_the_parent_dir_name() {
        let p = Path::new("/home/u/.grok/sessions/%2Fhome%2Fu%2Fproj/0197fa30-sess/updates.jsonl");
        assert_eq!(grok_id_from_path(p), "0197fa30-sess");
    }

    #[cfg(feature = "native")]
    #[test]
    fn cwd_decodes_from_the_urlencoded_group_dir() {
        let p = Path::new(
            "/home/u/.grok/sessions/%2FUsers%2Fdev%2Fmy%20proj/0197fa30-sess/updates.jsonl",
        );
        assert_eq!(
            grok_cwd_from_path(p),
            Some(PathBuf::from("/Users/dev/my proj"))
        );
    }

    #[cfg(feature = "native")]
    #[test]
    fn cwd_slug_form_reads_the_dot_cwd_file() {
        // The >255-byte encoded form is `{slug}-{blake3_hex16}`, never absolute
        // after decoding, so upstream records the real cwd in a `.cwd` sibling.
        let tmp = tempfile::tempdir().unwrap();
        let group = tmp
            .path()
            .join("sessions")
            .join("deep-project-a1b2c3d4e5f60718");
        let session = group.join("0197fa30-sess");
        std::fs::create_dir_all(&session).unwrap();
        std::fs::write(group.join(".cwd"), "/very/deep/project\n").unwrap();
        let p = session.join("updates.jsonl");
        assert_eq!(
            grok_cwd_from_path(&p),
            Some(PathBuf::from("/very/deep/project"))
        );
        std::fs::remove_file(group.join(".cwd")).unwrap();
        assert_eq!(grok_cwd_from_path(&p), None);
    }

    #[cfg(feature = "native")]
    #[test]
    fn percent_decode_handles_escapes_and_rejects_malformed() {
        assert_eq!(percent_decode("%2Fa%20b"), Some("/a b".into()));
        assert_eq!(percent_decode("plain"), Some("plain".into()));
        assert_eq!(percent_decode("a+b"), Some("a+b".into()));
        assert_eq!(percent_decode("%2"), None, "truncated escape");
        assert_eq!(percent_decode("%zz"), None, "non-hex escape");
        assert_eq!(percent_decode("%FF"), None, "invalid UTF-8 byte");
    }

    #[test]
    fn the_classifier_takes_only_updates_jsonl() {
        let dir = Path::new("/h/.grok/sessions/%2Fr/0197-sess");
        assert_eq!(classify_path(&dir.join("updates.jsonl")), PathKind::Session);
        for sibling in [
            "chat_history.jsonl",
            "rewind_points.jsonl",
            "feedback.jsonl",
            "btw_history.jsonl",
            "prompt_history.jsonl",
        ] {
            assert_eq!(
                classify_path(&dir.join(sibling)),
                PathKind::Ignored,
                "{sibling} must be ignored (rewrite-on-resume / not a session stream)"
            );
        }
    }
}
