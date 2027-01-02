//! Claude Code source: the decode of its JSONL transcripts and hook payloads.
//! Bundle cites are `@anthropic-ai/claude-code-darwin-arm64@2.1.332`'s: a minified
//! name is that build's alone.

use std::path::{Path, PathBuf};

use crate::source::decoder::DecodeResult as Result;
use serde_json::Value;

#[cfg(feature = "native")]
use crate::source::decoder::TailActivity;

use crate::AgentId;
use crate::source::decoder::{
    Hook, MAX_DECODED_FIELD_CHARS, MetaFile, PathKind, SUBAGENT_ID, TargetKey, Tools, ellipsize,
    extract_top_level_cwd, generic_keyed_detail, hook_identity, non_empty, required,
};
use crate::source::registry::{
    ChildEndInference, FocusChannel, HookDecoding, HookObject, SourceCaps, SourceDescriptor,
    SourceKind, ToolIdKey, Transcript,
};
use crate::source::{AgentEvent, Asker, CopyId, RequestKeys, Resolution, registry};
use crate::state::TurnKey;

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::{ClaudeCodeSource, live_cc_session_ids, registry_dir};

/// The Claude Code source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "claude-code";

/// <https://code.claude.com/docs/en/tools-reference>.
const TOOLS: Tools = Tools {
    // `AskUserQuestion` and `ExitPlanMode` each fire a `PermissionRequest`
    // (<https://code.claude.com/docs/en/hooks#permissionrequest-decision-control>).
    asking: &[],
    // `Workflow`, the fleet dispatcher, is DELIBERATELY not a second entry: its
    // call returns as the run launches (`workflow-hermetic`), so it waits for none
    // of the agents the run starts. Each registers on its `SubagentStart` and ends
    // on its run's journal record (`classify_path`).
    dispatch: &["Agent"],
    edit: &["Edit", "Write", "NotebookEdit"],
    read: &["Read"],
    search: &["Glob", "Grep"],
    shell: &["Bash", "PowerShell", "Monitor", "REPL"],
    targets: &[
        TargetKey::Text("command"),
        TargetKey::Path("file_path"),
        TargetKey::Text("pattern"),
        TargetKey::Text("url"),
        TargetKey::Text("query"),
    ],
};

pub(crate) const DESCRIPTOR: SourceDescriptor = SourceDescriptor {
    name: SOURCE_NAME,
    display_name: "Claude Code",
    label_prefix: "cc",
    verified_version: "2.1.358",
    version_probe: Some(&["claude", "--version"]),
    home_env: Some(HOME_ENV),
    kind: SourceKind::Agent {
        transcript: Some(Transcript {
            line_decoder: decode_cc_line,
            // The filename stem IS the session UUID the hook keys on.
            id_from_path: cc_id_from_path,
            classifier: classify_path,
            head_filter: None,
            meta_file: Some(SUBAGENT_META),
            cwd_extractor: extract_top_level_cwd,
            parent_extractor: None,
            #[cfg(feature = "native")]
            native: native::TRANSCRIPT,
        }),
        hook: Some(HookDecoding::Shared {
            tool_id_key: ToolIdKey::ToolUse,
            // They swap the event's SUBJECT (child AgentId ≠ session AgentId),
            // mark a dispatch whose result runs on as background ahead of its end
            // (`runs_on`), and read a `Notification` by its type, which the shared
            // arms can't express.
            extend: decode_cc_hook_custom,
            cross_fired: Some(cross_fired),
        }),
        caps: SourceCaps {
            // A Windows kill or crash: `cc_probe` reads no registry off unix, and
            // a `TranscriptProbe` source's hook pid is never watched.
            exits_can_go_unseen: true,
            // In a session no hook reaches, a prompt's line, like a text reply's,
            // decodes to no life (`decode_cc_line`): a turn without a tool call
            // re-registers no swept slot.
            re_registers_each_turn: false,
            delegations_are_hook_silent: false,
            // A hook can veto a subagent's stop and keep it working
            // (https://code.claude.com/docs/en/hooks#subagentstop), so
            // its end is CC's record of its run: its delivered notice, its
            // journal's result, or the end of the call that ran it in the
            // foreground (`AgentEvent::Dispatched`).
            child_end_inference: ChildEndInference::None,
            // It waits for each hook but a prompt's, which starts nothing once its
            // turn is over. The exits with no hook of their own (a refused prompt,
            // an Esc ahead of its hooks' end, a hook's `continue: false`) are the
            // registry's to tell (`cc_probe`), on unix alone.
            brackets_turns: true,
            asking_calls_run_alone: false,
        },
        tools: &TOOLS,
        focus: FocusChannel::TranscriptProbe,
    },
    #[cfg(feature = "native")]
    native: native::NATIVE,
};

/// What another agent fires through Claude Code's hooks with its own payload:
/// grok's, and one stamped `cursor_version`, which the Grok Build Agents
/// Window sends by default
/// (<https://docs.grok.com/build/agents-window/reference/third-party-hooks>,
/// "Claude Code hooks"; <https://docs.grok.com/build/agents-window/hooks>,
/// "Common schema") and the Cursor CLI on Cursor's channel too
/// (`claudeUserConfigPath` in cursor-agent 2026.11.22's `9622.index.js`).
fn cross_fired(obj: &HookObject) -> bool {
    crate::source::grok::cross_fired_through_another_config(obj)
        || obj.contains_key("cursor_version")
}

const ATTACHMENT_ULTRA_ENTER: &str = "ultra_effort_enter";
const ATTACHMENT_ULTRA_EXIT: &str = "ultra_effort_exit";

/// CC's session/agent id = the transcript filename stem, which is
/// cwd-independent (the cwd-derived project-dir is the *parent* dir, not the
/// stem): `<uuid>.jsonl` → `<uuid>` for a root, `agent-<id>.jsonl` →
/// `agent-<id>` for a subagent. CC session UUIDs and agent-ids are lowercase,
/// so the Windows path fold is inert here.
pub fn cc_id_from_path(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

/// CC's source-specific hook arms, which change the event's SUBJECT to a
/// subagent's AgentId where the shared session-keyed arms cannot:
/// `SubagentStart`, and any other event a subagent fires, which names it in
/// `agent_id` beside the ROOT's `session_id`
/// (<https://code.claude.com/docs/en/hooks#hook-locations>: the `agent_id` and `agent_type`
/// "that identify the subagent"). A main-thread event falls through
/// (`Ok(None)`), all but its `PostToolUse`, whose dispatch's child may run on
/// past it, its `Notification` ([`notification`]) and what opens or ends its turn
/// ([`in_its_turn`]).
pub(crate) fn decode_cc_hook_custom(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    use crate::source::decoder::{shared_hook_arms, subagent_fired, subagent_start};
    match hook.event {
        "SubagentStart" => subagent_start(hook, subagent_session).map(Some),
        "Notification" => notification(hook).map(Some),
        // Its call's end, the one this post states too, must not end a child
        // its dispatch's result says runs on, whichever transport lands first.
        "PostToolUse" => {
            let evs = match subagent_fired(hook, subagent_session)? {
                Some(evs) => Some(evs),
                None => shared_hook_arms(hook, registry::descriptor_for(hook.source))?,
            };
            let response = hook.obj.get("tool_response").and_then(Value::as_object);
            Ok(evs.map(|evs| {
                let caller = evs.first().map(AgentEvent::agent_id);
                let ran_on = caller
                    .zip(response.and_then(|r| runs_on(hook.source, r)))
                    .map(|(parent_id, agent_id)| AgentEvent::ParentLink {
                        agent_id,
                        parent_id,
                    });
                ran_on.into_iter().chain(evs).collect()
            }))
        }
        _ => match subagent_fired(hook, subagent_session)? {
            Some(evs) => Ok(Some(evs)),
            None => in_its_turn(hook),
        },
    }
}

/// A main-thread `hook` that opens or ends the turn its `prompt_id` names
/// (<https://code.claude.com/docs/en/hooks#common-input-fields>); any other falls
/// through (`Ok(None)`).
fn in_its_turn(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    use crate::source::decoder::{hook_identity, shared_hook_arms};
    let session = hook.session()?;
    let agent_id = AgentId::from_parts(hook.source, session);
    let turn = non_empty(hook.obj, "prompt_id").map(|id| TurnKey::Id(id.into()));
    let says = match hook.event {
        // No `SessionStart`, as the shared arm has: this hook can be heard past its
        // session's end, and would bring the session back.
        "UserPromptSubmit" => turn.map(|turn| AgentEvent::TurnStart { agent_id, turn }),
        // Whatever was heard of its turn: another hook can send one on past its
        // `Stop`, and a queued prompt's has no start of its own.
        "PreToolUse" => {
            let mut evs = shared_hook_arms(hook, registry::descriptor_for(hook.source))?;
            if let (Some(evs), Some(turn)) = (&mut evs, turn) {
                // Between its identity and its call, which the turn scopes.
                evs.insert(1, AgentEvent::TurnGoesOn { agent_id, turn });
            }
            return Ok(evs);
        }
        "Stop" | "StopFailure" | "Interrupt" => Some(match turn {
            Some(turn) => AgentEvent::keyed_turn_end(agent_id, turn),
            None => AgentEvent::turn_end(agent_id),
        }),
        _ => return Ok(None),
    };
    let identity = hook_identity(agent_id, hook.source, session, hook.obj);
    Ok(Some([identity].into_iter().chain(says).collect()))
}

/// The `notification_type`s that ask nobody for anything.
const IGNORED_NOTIFICATIONS: &[&str] = &[
    "idle_prompt",
    "auth_success",
    "auth_storage_failure",
    "elicitation_complete",
    "agent_completed",
    "quota_auto_resume_fired",
    "quota_auto_resume_disabled",
    "plugin_notification",
];

/// Only some types ask somebody to act
/// (<https://code.claude.com/docs/en/hooks#notification>).
fn notification(hook: &Hook<'_>) -> Result<Vec<AgentEvent>> {
    let Some(kind) = required(hook.source, hook.event, "notification_type", |k| {
        non_empty(hook.obj, k)
    }) else {
        return Ok(vec![]);
    };
    let session_id = match non_empty(hook.obj, SUBAGENT_ID) {
        Some(agent) => subagent_session(agent),
        None => hook.session()?.to_string(),
    };
    let agent_id = AgentId::from_parts(hook.source, &session_id);
    let identity = || hook_identity(agent_id, hook.source, &session_id, hook.obj);
    let wait = |asker, elicitation| {
        AgentEvent::user_action_request(
            agent_id,
            non_empty(hook.obj, "message").map(|m| ellipsize(m, MAX_DECODED_FIELD_CHARS)),
            RequestKeys {
                asker,
                elicitation,
                ..RequestKeys::default()
            },
        )
    };
    Ok(match kind {
        // Some seconds after the `PermissionRequest` that names a subagent
        // (<https://code.claude.com/docs/en/hooks#permissionrequest>), it names
        // the session alone (`claude_code/fixtures/subagent-permission-hermetic`).
        "permission_prompt" => vec![identity(), wait(Asker::NamedOrBelow, false)],
        "elicitation_dialog" | "elicitation_url_dialog" => {
            vec![identity(), wait(Asker::Named, true)]
        }
        "quota_auto_resume_stale" => vec![identity(), wait(Asker::Named, false)],
        // Agent view sends it for another session's wait, so it registers none.
        "agent_needs_input" => vec![wait(Asker::Named, false)],
        "elicitation_response" => vec![
            identity(),
            AgentEvent::UserActionResolved {
                agent_id,
                by: Resolution::Elicitation,
            },
        ],
        kind if IGNORED_NOTIFICATIONS.contains(&kind) => vec![],
        other => {
            crate::source::drift::unknown_event(hook.source, &format!("{}:{other}", hook.event));
            vec![]
        }
    })
}

/// The Agent tool's status for a run that goes on past its call: a background
/// launch's, and a foreground run's the user moved to the background with
/// Ctrl+B (<https://code.claude.com/docs/en/sub-agents#let-claude-wait-for-a-subagent>);
/// both return it (the 2.1.332 bundle's Agent tool).
const RUNS_ON: &str = "async_launched";

/// The child a dispatch's result, as the CLI writes it on the call's post or
/// its transcript row, says runs on past the call.
fn runs_on(source: &str, result: &serde_json::Map<String, Value>) -> Option<AgentId> {
    if result.get("status").and_then(Value::as_str) != Some(RUNS_ON) {
        return None;
    }
    let child = non_empty(result, "agentId")?;
    Some(AgentId::from_parts(source, &subagent_session(child)))
}

/// A subagent's session id from the wire's `agent_id`: BARE hex
/// (`claude_code/fixtures/subagent-hermetic`), while the watcher's id space is
/// `agent-<id>`; the example in
/// <https://code.claude.com/docs/en/hooks#subagentstart-input> shows one already prefixed.
fn subagent_session(wire_agent_id: &str) -> String {
    if wire_agent_id.starts_with(SUBAGENT_STEM) {
        wire_agent_id.to_string()
    } else {
        format!("{SUBAGENT_STEM}{wire_agent_id}")
    }
}

/// Claude Code's config dir. Upstream (the 2.1.332 bundle's `nt`) is
/// `(env.CLAUDE_CONFIG_DIR ?? join(homedir(), ".claude")).normalize("NFC")` —
/// nothing else layers on, no XDG / `%APPDATA%` / profile / legacy dir — and
/// none with neither, where Bun's `os.homedir()` throws (Bun v1.4.4
/// `src/runtime/node/node_os.rs:637-645`). The two deliberate divergences are
/// `""`/`"  "` treated as unset, and NFC dropped. Internal cross-crate helper,
/// not a stable API.
#[doc(hidden)]
pub fn claude_config_dir() -> Option<PathBuf> {
    resolve_claude_config_dir(
        crate::platform::path_env(HOME_ENV)
            .map(|d| crate::platform::warn_if_relative_override(HOME_ENV, d)),
        crate::platform::user_home_opt(),
    )
}

const HOME_ENV: &str = "CLAUDE_CONFIG_DIR";

/// The variables [`claude_config_dir`] resolves from on this platform, any one
/// enough, so the ones an unresolved-home error names.
#[doc(hidden)]
pub fn claude_config_dir_inputs() -> Vec<&'static str> {
    vec![HOME_ENV, crate::platform::USER_HOME_VAR]
}

/// Pure precedence core, separated so it's unit-testable without env mutation.
fn resolve_claude_config_dir(
    config_dir_env: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    config_dir_env.or_else(|| Some(home?.join(".claude")))
}

const ASSISTANT: &str = "assistant";
const USER: &str = "user";
const ATTACHMENT: &str = "attachment";
/// The line written when `/cd` or an entered worktree takes the session to
/// another folder, which its `relocatedCwd` names
/// (<https://code.claude.com/docs/en/worktrees#transcript-location>).
const RELOCATED: &str = "relocated";
const MESSAGE: &str = "message";

/// The CC transcript types whose `message` payload this module decodes. CC's
/// TRANSCRIPT has no fetchable schema: the nightly's latest-release census and
/// this breadcrumb guard it, but only these two names can break rendering, so
/// only they may raise one. Pinned to the decode arms
/// by `the_decoded_set_is_exactly_what_the_arms_match`.
const DECODED_TYPES: &[&str] = &[ASSISTANT, USER];

/// Is this line a turn's record? A timestamped `message.role` +
/// `message.content` is what a renamed [`DECODED_TYPES`] member would still
/// arrive with, so it separates a rename from a merely-new sidecar type WITHOUT
/// mirroring CC's vocabulary (#935); `api-request-blob` stores a request's
/// message untimestamped (#1694).
fn is_turn_record(obj: &serde_json::Map<String, Value>) -> bool {
    obj.contains_key("timestamp")
        && obj
            .get(MESSAGE)
            .and_then(Value::as_object)
            .is_some_and(|m| m.contains_key("role") && m.contains_key("content"))
}

/// The `attributionAgent` label, namespace-stripped and capped. `None` for an
/// EMPTY value or a trailing colon ("ns:" splits to an empty segment): a
/// `Rename { label: "" }` blanks a good hook-derived label with no recovery
/// until the next Rename. Capped at decode because transcript content persists
/// in slot state.
fn attribution_label(obj: &serde_json::Map<String, Value>) -> Option<String> {
    let name = non_empty(obj, "attributionAgent")?;
    let seg = name.rsplit_once(':').map_or(name, |(_, tail)| tail);
    (!seg.is_empty()).then(|| ellipsize(seg, MAX_DECODED_FIELD_CHARS))
}

/// Whether an `attachment` line turns ultracode on or off: CC stamps a
/// reminder while it is on and a marker on leaving it
/// (`claude_code/fixtures/ultra-effort-hermetic`). Its `ultrathink_effort`
/// reminder says nothing of its own: the raise it asks for is the turn's level
/// (<https://code.claude.com/docs/en/model-config#use-ultrathink-for-one-off-deep-reasoning>),
/// which [`turn_effort`] reads.
fn attachment_ultracode(obj: &serde_json::Map<String, Value>) -> Option<bool> {
    match obj
        .get("attachment")
        .and_then(|a| a.get("type"))
        .and_then(|t| t.as_str())?
    {
        ATTACHMENT_ULTRA_ENTER => Some(true),
        ATTACHMENT_ULTRA_EXIT => Some(false),
        _ => None,
    }
}

/// The effort level an assistant line's turn was sent at, read as CC reads it
/// back: its per-turn level, else its request's (`perTurnEffort ?? effort`,
/// the "sent" effort of `$.model.fork` in the 2.1.332 bundle).
fn turn_effort(obj: &serde_json::Map<String, Value>) -> Option<&str> {
    non_empty(obj, "perTurnEffort").or_else(|| non_empty(obj, "effort"))
}

/// FRESH spend from an assistant line's `usage` — new input + cache WRITES +
/// output. `cache_read_input_tokens` is re-served context, not new spend, and
/// dwarfs the rest.
fn fresh_spend(message: &serde_json::Map<String, Value>) -> u64 {
    let Some(usage) = message.get("usage").and_then(|u| u.as_object()) else {
        return 0;
    };
    let field = |k: &str| usage.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
    field("input_tokens")
        .saturating_add(field("cache_creation_input_tokens"))
        .saturating_add(field("output_tokens"))
}

/// Decode one CC JSONL transcript line into 0..N AgentEvents, keyed on the
/// filename STEM — the hook decoder's `session_id` and the watcher's
/// deriver key the same way, so every CC keying site coalesces onto one sprite.
/// A session's own lifecycle is the SessionEnd hook + the idle sweep: a message
/// is user-controllable, so one QUOTING the slash-command wrapper would
/// false-positive, and CC writes no `session_start`/`session_end` subtype nor
/// top-level `hook_event_name` to its transcript (none in a census of CC
/// 2.1.295–2.1.318). A child's end rides what CC stamps: a delivered notice's
/// origin and the header CC builds ahead of its text, or a Workflow journal's
/// records.
pub fn decode_cc_line(transcript_path: &str, source: &str, v: Value) -> Vec<AgentEvent> {
    let path = Path::new(transcript_path);
    let agent_id = AgentId::from_parts(source, &cc_id_from_path(path));
    let Some(obj) = v.as_object() else {
        return vec![];
    };
    if classify_path(path) == PathKind::Records {
        return journal_end(source, obj).into_iter().collect();
    }

    let mut out = Vec::new();
    let ty = obj.get("type").and_then(|s| s.as_str()).unwrap_or("");
    if let Some(child) = delivered_notice(ty, obj).and_then(stopped_run) {
        out.push(AgentEvent::SessionEnd {
            agent_id: AgentId::from_parts(source, &subagent_session(child)),
            as_child: true,
        });
    }

    // Both directions of the one rename that can freeze a sprite.
    let read = |k: &str| obj.get(k).and_then(|m| m.as_object());
    let message = if DECODED_TYPES.contains(&ty) {
        required(source, ty, MESSAGE, read)
    } else {
        if !ty.is_empty() && is_turn_record(obj) {
            crate::source::drift::unknown_event(source, ty);
        }
        read(MESSAGE)
    };

    if let Some(label) = attribution_label(obj) {
        out.push(AgentEvent::Rename { agent_id, label });
    }

    if ty == RELOCATED
        && let Some(cwd) = required(source, RELOCATED, "relocatedCwd", |k| non_empty(obj, k))
    {
        out.push(AgentEvent::Cwd {
            agent_id,
            cwd: cwd.into(),
        });
    }

    if ty == ATTACHMENT
        && let Some(on) = attachment_ultracode(obj)
    {
        out.push(AgentEvent::Ultracode { agent_id, on });
    }

    let Some(message) = message else {
        return out;
    };
    if ty == ASSISTANT {
        let message_id = non_empty(message, "id");
        out.extend(message_id.map(|id| AgentEvent::Reply {
            agent_id,
            reply_id: id.to_owned(),
        }));
        // `<synthetic>` is CC's marker for tool-generated/error turns, not a model.
        let model = message
            .get("model")
            .and_then(|m| m.as_str())
            .filter(|m| *m != "<synthetic>");
        out.extend(AgentEvent::model_info(agent_id, model, turn_effort(obj)));
        let fresh = fresh_spend(message);
        if fresh > 0 {
            out.push(AgentEvent::Usage {
                agent_id,
                fresh_tokens: fresh,
                // A message writes one line per content block, each with its
                // whole usage since CC 2.1.310.
                reading_id: message_id.map(str::to_owned),
                copy_id: message_id
                    .filter(|id| id.strip_prefix("msg_").is_some_and(looks_random))
                    .map(CopyId::new),
            });
        }
    }
    let content = message.get("content");
    match (ty, content) {
        (ASSISTANT, Some(Value::Array(blocks))) => {
            for block in blocks {
                let Some(bobj) = block.as_object() else {
                    continue;
                };
                let btype = bobj.get("type").and_then(|s| s.as_str()).unwrap_or("");
                if btype != "tool_use" {
                    continue;
                }
                let id = bobj.get("id").and_then(|s| s.as_str()).map(String::from);
                let name = required(SOURCE_NAME, btype, "name", |k| bobj.get(k)?.as_str())
                    .unwrap_or_default();
                out.push(AgentEvent::ToolUseStart {
                    agent_id,
                    copy_id: (id.as_deref())
                        .filter(|id| id.strip_prefix("toolu_").is_some_and(looks_random))
                        .map(CopyId::new),
                    tool_use_id: id,
                    detail: Some(generic_keyed_detail(SOURCE_NAME, name, bobj.get("input"))),
                });
            }
        }
        (USER, Some(Value::Array(blocks))) => {
            let result = obj.get("toolUseResult").and_then(Value::as_object);
            out.extend(result.and_then(|r| runs_on(source, r)).map(|child| {
                AgentEvent::ParentLink {
                    agent_id: child,
                    parent_id: agent_id,
                }
            }));
            for block in blocks {
                let Some(bobj) = block.as_object() else {
                    continue;
                };
                let btype = bobj.get("type").and_then(|s| s.as_str()).unwrap_or("");
                if btype != "tool_result" {
                    continue;
                }
                let call = required(source, btype, "tool_use_id", |k| non_empty(bobj, k));
                out.extend(call.map(|call| AgentEvent::ToolUseEnd {
                    agent_id,
                    tool_use_id: Some(call.to_owned()),
                }));
            }
        }
        _ => {}
    }
    out
}

/// The text of a background run's notice its parent took, in either form CC
/// writes one: a `user` row an idle parent takes, or the `queued_command`
/// attachment a busy one takes mid-turn. Only an origin CC stamps for its own
/// session's task (`M$` in the 2.1.332 bundle: kind `task-notification`,
/// producer `session-task`) is one: a queued prompt, a peer's message and a
/// scheduled trigger share the kind but not the producer.
fn delivered_notice<'a>(ty: &str, obj: &'a serde_json::Map<String, Value>) -> Option<&'a str> {
    let (origin, text) = match ty {
        USER => (obj.get("origin"), obj.get(MESSAGE)?.get("content")),
        ATTACHMENT => {
            let queued = obj.get(ATTACHMENT)?;
            if queued.get("type")?.as_str()? != "queued_command"
                || queued.get("commandMode")?.as_str()? != NOTICE
            {
                return None;
            }
            (queued.get("origin"), queued.get("prompt"))
        }
        _ => return None,
    };
    let origin = origin?;
    let from_own_task = origin.get("kind").and_then(Value::as_str) == Some(NOTICE)
        && origin.get("producer").and_then(Value::as_str) == Some("session-task");
    from_own_task.then(|| text?.as_str()).flatten()
}

/// The kind of origin, and the command mode, CC delivers a task's notice
/// under.
const NOTICE: &str = "task-notification";

/// The statuses a run's notice says it stopped with, each one CC writes
/// (the 2.1.332 bundle's `ta` calls); a notice with another, or with none, as
/// the one a resumed run sends, ends nothing.
const STOPPED: [&str; 4] = ["completed", "failed", "killed", "stopped"];

/// The run a notice's text says stopped: the task id of the header CC builds
/// ahead of every field a model writes, read as CC reads it back (`Kue` in the
/// 2.1.332 bundle): its id, then any of the call, type and output file, then
/// its status. A notice of several ids, the restart notice, matches no header:
/// its runs ended with the process before it.
fn stopped_run(text: &str) -> Option<&str> {
    let mut lines = text.split('\n');
    if lines.next()? != "<task-notification>" {
        return None;
    }
    let id = tagged(lines.next()?, "task-id").filter(|id| id.starts_with(AGENT_TASK))?;
    let mut line = lines.next()?;
    for optional in NOTICE_OPTIONAL {
        if tagged(line, optional).is_some() {
            line = lines.next()?;
        }
    }
    STOPPED.contains(&tagged(line, "status")?).then_some(id)
}

/// The header lines [`stopped_run`] skips between a notice's id and its status.
const NOTICE_OPTIONAL: [&str; 3] = ["tool-use-id", "task-type", "output-file"];

/// What CC starts a subagent's task id, its agent id, with (`local_agent` in
/// the 2.1.332 bundle's task-id prefixes): a Bash task's, a Workflow run's
/// and every other kind's name no agent.
const AGENT_TASK: char = 'a';

/// The value of a header line `<tag>value</tag>`, which holds no tag of its own.
fn tagged<'a>(line: &'a str, tag: &str) -> Option<&'a str> {
    let value = (line.strip_prefix('<')?.strip_prefix(tag)?.strip_prefix('>'))?
        .strip_suffix('>')?
        .strip_suffix(tag)?
        .strip_suffix("</")?;
    (!value.contains('<')).then_some(value)
}

/// A Workflow journal's record of an agent that finished: its `result`, or a
/// `failed` (the 2.1.332 bundle's journal writer, which writes neither for an
/// agent of a run aborted mid-flight). Every other record ends nothing.
fn journal_end(source: &str, obj: &serde_json::Map<String, Value>) -> Option<AgentEvent> {
    let ty = obj.get("type").and_then(Value::as_str)?;
    if !matches!(ty, "result" | "failed") {
        return None;
    }
    // Empty for an agent that never started (`Je??""` in the writer).
    let agent = required(source, ty, "agentId", |k| obj.get(k)?.as_str())?;
    (!agent.is_empty()).then(|| AgentEvent::SessionEnd {
        agent_id: AgentId::from_parts(source, &subagent_session(agent)),
        as_child: true,
    })
}

/// The CC transcript types whose lines are AGENT TURN activity — membership by
/// TURN-AUTHORSHIP, not by whether we decode the type. Anything else is session
/// metadata unless it is a turn record (see `cc_activity_recency`): a
/// STARTING session writes `bridge-session` / `pr-link` runs into an OTHER,
/// long-dead transcript, bumping the mtime first-sight trusted as liveness.
#[cfg(feature = "native")]
const ACTIVITY_TYPES: &[&str] = &[
    ASSISTANT,
    ATTACHMENT,
    "file-history-delta",
    "queue-operation",
    // Carries no `AgentEvent` but IS the session speaking — it closes a live tail.
    "system",
    USER,
];

/// The fewest url-safe characters an id's suffix carries for [`looks_random`]:
/// 96 bits of a random one, where two sessions drawing the same is negligible.
const MIN_RANDOM_SUFFIX: usize = 16;

/// Whether an id's `suffix` after its `msg_`/`toolu_` prefix has a random
/// mint's shape, which this takes as unique across the source and so makes the
/// id a [`CopyId`]. An id of any other shape is taken as unique in its own
/// transcript alone.
fn looks_random(suffix: &str) -> bool {
    suffix.len() >= MIN_RANDOM_SUFFIX
        && (suffix.bytes()).all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// The meta file CC writes beside each subagent's transcript,
/// `agent-<id>.meta.json` (`C$n` and `WFe` in the 2.1.332 bundle), as the
/// run starts and again as it ends.
const SUBAGENT_META: MetaFile = MetaFile {
    suffix: META_SUFFIX,
    has_one: crate::source::decoder::is_subagent_path,
    decode: decode_meta,
};

/// What a subagent's transcript stem starts with ([`subagent_session`]).
const SUBAGENT_STEM: &str = "agent-";

/// What a subagent's meta file name adds to its transcript's stem.
const META_SUFFIX: &str = ".meta.json";

/// The call a foreground run's meta file names: CC writes its `toolUseId` and,
/// for a subagent's own dispatch, its `parentAgentId` (`C$n` in the 2.1.332
/// bundle); the call returns once the run does, done or cancelled (the
/// `subagent-stop-hook-fg` and `subagent-interrupt` recordings). A background
/// run, whose call returns as it launches, and a Workflow's agent end on their
/// own record.
fn decode_meta(transcript: &str, source: &str, meta: &Value) -> Vec<AgentEvent> {
    let Some(meta) = meta.as_object() else {
        return Vec::new();
    };
    let path = Path::new(transcript);
    let shape = |k: &str| non_empty(meta, k);
    match required(source, META_SUFFIX, "requestShape", shape) {
        Some("foreground") => {}
        // An unknown shape costs a pairing only where it names a call.
        Some(other) if other != "background" && non_empty(meta, "toolUseId").is_some() => {
            crate::source::drift::unknown_event(source, &format!("requestShape:{other}"));
            return Vec::new();
        }
        _ => return Vec::new(),
    }
    if meta.get("inWorkflowRun").and_then(Value::as_bool) == Some(true) {
        return Vec::new();
    }
    let Some(call) = required(source, META_SUFFIX, "toolUseId", |k| non_empty(meta, k)) else {
        return Vec::new();
    };
    let parent = match non_empty(meta, "parentAgentId") {
        Some(parent) => AgentId::from_parts(source, &subagent_session(parent)),
        None => match crate::source::decoder::detect_parent_id(path, source) {
            Some(root) => root,
            None => return Vec::new(),
        },
    };
    vec![AgentEvent::Dispatched {
        agent_id: AgentId::from_parts(source, &cc_id_from_path(path)),
        parent_id: parent,
        tool_use_id: call.to_owned(),
    }]
}

/// A Workflow run's journal, beside its agents' transcripts under
/// `<uuid>/subagents/workflows/wf_*/` (the 2.1.332 bundle's `Pee`, and
/// "Per-agent results: ${dir}/journal.jsonl"), records each agent's end in its
/// own schema; every other file in the tree is a session's transcript.
pub(crate) fn classify_path(path: &Path) -> PathKind {
    if path.file_name().and_then(|s| s.to_str()) == Some(WORKFLOW_JOURNAL) {
        PathKind::Records
    } else {
        PathKind::Session
    }
}

/// The file name of a Workflow run's journal.
const WORKFLOW_JOURNAL: &str = "journal.jsonl";

/// Whether one tail line is a turn: `None` when it classifies as NOTHING — a
/// non-object, or an object with no `type` — which is not evidence the recent
/// bytes were metadata. An UNNAMED type still counts as a turn when it is a
/// turn record; the day CC renames one, reading it as "not a turn" would
/// gate every live session at once.
#[cfg(feature = "native")]
fn classifies_as_turn(v: &Value) -> Option<bool> {
    let obj = v.as_object()?;
    let ty = obj.get("type").and_then(|t| t.as_str())?;
    Some(ACTIVITY_TYPES.contains(&ty) || is_turn_record(obj))
}

/// When this transcript's SESSION last wrote, read from its tail — the honest
/// TIGHTENING of the file's mtime in the first-sight recency gate (`ACTIVITY_TYPES`
/// documents the write that made mtime lie). Widening the tail window is NOT an
/// alternative: these lines carry file contents, so no fixed window bounds them.
/// Accepted residual — an UNVOUCHED session (headless `claude -p`, a non-standard
/// projects root, EVERY CC session on Windows) whose tail is momentarily all
/// sidecar is invisible until its next turn; with hooks it registers regardless.
#[cfg(feature = "native")]
pub(crate) fn cc_activity_recency(tail: &[u8]) -> TailActivity {
    let mut newest: Option<u64> = None;
    let mut saw_turn = false;
    let mut saw_classified = false;
    let mut saw_unclassifiable = false;
    for v in crate::source::admit::parsed(tail) {
        let Some(is_turn) = classifies_as_turn(&v) else {
            saw_unclassifiable = true;
            continue;
        };
        saw_classified = true;
        if !is_turn {
            continue;
        }
        saw_turn = true;
        if let Some(secs) = v
            .get("timestamp")
            .and_then(|t| t.as_str())
            .and_then(crate::source::decoder::rfc3339_to_epoch_secs)
        {
            newest = Some(newest.map_or(secs, |n: u64| n.max(secs)));
        }
    }
    match newest {
        Some(secs) => TailActivity::At(secs),
        // A stampless turn still means the session wrote here, so it must not gate.
        None if saw_classified && !saw_turn && !saw_unclassifiable => TailActivity::SidecarOnly,
        None => TailActivity::Unknown,
    }
}

/// A subagent's name until its transcript gives a better one.
#[cfg(feature = "native")]
pub(crate) fn cc_path_label(path: &Path) -> Option<String> {
    // Slash-bounded, and shared with `detect_parent_id`: a loose `"subagents"`
    // substring mislabels a `subagents-paper` repo's parent transcript.
    crate::source::decoder::is_subagent_path(path).then(|| "subagent".to_string())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::Reducer;
    use crate::source::Transport;
    use crate::source::decoder::{behind_reply, test_decode};
    use crate::state::{ActivityState, SceneState};
    use serde_json::json;

    /// A `cursor_version`-stamped payload through CC's hooks, whose arms would
    /// otherwise refuse its camelCase event.
    #[test]
    fn a_cursor_version_payload_on_the_claude_code_channel_is_dropped_quietly() {
        let payload = json!({
            "hook_event_name": "preToolUse",
            "session_id": "s1",
            "cursor_version": "1.7.2",
            "workspace_roots": ["/w"],
            "tool_name": "Read",
            "tool_use_id": "t1",
        });
        assert!(
            test_decode(SOURCE_NAME, &payload)
                .expect("dropped, not refused")
                .is_empty()
        );
    }

    #[test]
    fn the_config_dir_is_the_override_else_dot_claude_else_none() {
        let home = Some(PathBuf::from("/home/u"));
        let custom = Some(PathBuf::from("/srv/cc"));
        assert_eq!(resolve_claude_config_dir(custom.clone(), None), custom);
        assert_eq!(
            resolve_claude_config_dir(None, home),
            Some(PathBuf::from("/home/u").join(".claude"))
        );
        assert_eq!(resolve_claude_config_dir(None, None), None);
    }

    /// A subagent's tool hook names it in `agent_id`
    /// (<https://code.claude.com/docs/en/hooks#common-input-fields>;
    /// `claude_code/fixtures/subagent-hermetic`): every event it decodes to lands on
    /// the subagent, Identity's session too, whatever `session_id` says.
    #[test]
    fn a_subagents_tool_hook_lands_on_the_subagent() {
        let sid = "5717f13f-3c42-4a73-bfa5-3cd14932f155";
        let child = AgentId::from_parts(SOURCE_NAME, "agent-a234ddfa51533488f");
        let root = AgentId::from_parts(SOURCE_NAME, sid);
        for event in [
            "PreToolUse",
            "PostToolUse",
            "PostToolUseFailure",
            "PermissionDenied",
            "Notification",
            "PermissionRequest",
        ] {
            let payload = |agent_id: Option<&str>| {
                let mut v = json!({
                    "hook_event_name": event, "session_id": sid, "cwd": "/repo",
                    "transcript_path": format!("/h/.claude/projects/-repo/{sid}.jsonl"),
                    "agent_type": "general-purpose", "tool_name": "Read", "tool_use_id": "toolu_1",
                    "tool_input": {"file_path": "/repo/NOTE.txt"}, "message": "m",
                    "notification_type": "permission_prompt",
                    "_pixtuoid_source": SOURCE_NAME,
                });
                if let Some(a) = agent_id {
                    v["agent_id"] = json!(a);
                }
                crate::source::decoder::decode_hook_payload(v).expect("decodes")
            };
            let evs = payload(Some("a234ddfa51533488f"));
            assert!(!evs.is_empty(), "{event}");
            assert!(
                evs.iter().all(|e| e.agent_id() == child),
                "{event}: {evs:?}"
            );
            assert!(
                evs.iter()
                    .any(|e| matches!(e, AgentEvent::Identity { session_id, .. }
                    if session_id == "agent-a234ddfa51533488f")),
                "{event}: the Identity must name the subagent's session: {evs:?}"
            );
            for main_thread in [payload(None), payload(Some(""))] {
                assert!(main_thread.iter().all(|e| e.agent_id() == root), "{event}");
            }
        }
    }

    #[test]
    fn a_waiting_notification_without_a_message_carries_no_reason() {
        for message in [json!(null), json!("")] {
            let evs = crate::source::decoder::decode_hook_payload(json!({
                "hook_event_name": "Notification", "session_id": "s", "cwd": "/repo",
                "message": message, "notification_type": "permission_prompt",
                "_pixtuoid_source": SOURCE_NAME,
            }))
            .expect("decodes");
            assert!(
                matches!(
                    &evs[..],
                    [
                        AgentEvent::Identity { .. },
                        AgentEvent::UserActionRequest { reason: None, .. }
                    ]
                ),
                "{evs:?}"
            );
        }
    }

    /// `drift::unknown_event` is undeduped on the hook plane, so a type CC
    /// documents that asks nobody must decode in silence, and only a new one or
    /// a renamed field alarm: either may hide a wait no arm raises.
    #[test]
    fn a_known_notification_type_is_silent_and_a_new_or_missing_one_alarms() {
        let notify = |kind: &str| {
            crate::test_capture::capture_logs(|| {
                let evs = crate::source::decoder::decode_hook_payload(json!({
                    "hook_event_name": "Notification", "session_id": "s", "cwd": "/repo",
                    "message": "m", "notification_type": kind,
                    "_pixtuoid_source": SOURCE_NAME,
                }))
                .expect("decodes");
                assert!(evs.is_empty(), "{kind}: {evs:?}");
            })
        };
        // Spelled out, as `ACTIVITY_TYPES`' test spells its own.
        let by_name = [
            "idle_prompt",
            "auth_success",
            "auth_storage_failure",
            "elicitation_complete",
            "agent_completed",
            "quota_auto_resume_fired",
            "quota_auto_resume_disabled",
            "plugin_notification",
        ];
        assert_eq!(IGNORED_NOTIFICATIONS, by_name);
        for known in by_name {
            let logs = notify(known);
            assert!(
                !logs.contains(crate::source::drift::TARGET),
                "{known} breadcrumbs:\n{logs}"
            );
        }
        let logs = notify("some_future_nudge");
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::UnknownEvent,
                &[("name", "Notification:some_future_nudge")]
            ),
            "a new type went unreported:\n{logs}"
        );
        let logs = notify("");
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &[("event", "Notification"), ("field", "notification_type")]
            ),
            "a missing type went unreported:\n{logs}"
        );
    }

    /// The half that still has to alarm: a RENAMED turn type. It is recognised
    /// by the payload we decode, not by absence from a list, so nothing has to
    /// track CC's vocabulary for this to fire.
    #[test]
    fn a_renamed_turn_type_still_alarms_because_it_carries_the_payload_we_read() {
        let out = crate::test_capture::capture_logs(|| {
            let line = json!({
                "type": "assistant-v2",
                "timestamp": "2026-10-17T00:00:00Z",
                "message": {"role": "assistant", "content": [], "model": "m"},
            });
            let _ = decode_cc_line("/p/s.jsonl", SOURCE_NAME, line);
        });
        assert!(
            crate::source::drift::breadcrumbed(
                &out,
                SOURCE_NAME,
                crate::source::drift::DriftKind::UnknownEvent,
                &[("name", "assistant-v2")]
            ),
            "a renamed turn type went unreported:\n{out}"
        );
    }

    /// `DECODED_TYPES` is a SECOND copy of what the decode arms match, and the
    /// arms cannot be enumerated at runtime — so shrinking the list would
    /// silently stop the lost-payload alarm for the dropped name.
    #[test]
    fn the_decoded_set_is_exactly_what_the_arms_match() {
        assert_eq!(DECODED_TYPES, ["assistant", "user"]);
        // Each name reaches a real arm — the block shape each arm actually matches.
        let block = |ty: &str| match ty {
            "user" => json!({"type": "tool_result", "tool_use_id": "t1"}),
            _ => json!({"type": "tool_use", "id": "t1", "name": "Bash"}),
        };
        let out = crate::test_capture::capture_logs(|| {
            for ty in DECODED_TYPES {
                let line = json!({
                    "type": ty,
                    "timestamp": "2026-10-17T00:00:00Z",
                    "message": {"role": "assistant", "content": [block(ty)]},
                });
                assert!(
                    !decode_cc_line("/p/s.jsonl", SOURCE_NAME, line).is_empty(),
                    "{ty} is in DECODED_TYPES but reaches no decode arm"
                );
            }
        });
        assert!(
            !out.contains(crate::source::drift::TARGET),
            "a healthy decoded line reached the drift log — these lines DO carry \
             `message.role`+`content`, so only the arms being mutually exclusive \
             keeps them out; split them and every line of the two hottest types \
             breadcrumbs, #935's flood aimed at what it protects:\n{out}"
        );
    }

    /// The inverse rename: the NAME survives and the payload moves. Nothing
    /// caught this before — `decode_cc_line` returned early on the absent
    /// `message` without a word.
    #[test]
    fn a_decoded_type_that_lost_its_payload_alarms() {
        let out = crate::test_capture::capture_logs(|| {
            for ty in DECODED_TYPES {
                let line = json!({"type": ty, "turn": {"role": "assistant"}});
                let _ = decode_cc_line("/p/s.jsonl", SOURCE_NAME, line);
            }
        });
        for ty in DECODED_TYPES {
            assert!(
                crate::source::drift::breadcrumbed(
                    &out,
                    SOURCE_NAME,
                    crate::source::drift::DriftKind::MissingField,
                    &[("event", ty), ("field", MESSAGE)]
                ),
                "{ty} lost `message` and decoded to nothing, silently:\n{out}"
            );
        }
    }

    /// The tail classifier's two directions, which no other test could tell
    /// apart from the old name-list one: a type we have never seen reads as a
    /// TURN when it carries the payload, and as SIDECAR when it does not.
    #[test]
    fn an_unnamed_type_is_a_turn_only_when_it_carries_the_payload() {
        let line = |ty: &str, body: &str| {
            format!(r#"{{"type":"{ty}","timestamp":"2026-07-29T05:46:24.525Z"{body}}}"#)
        };
        let turn = r#","message":{"role":"assistant","content":[]}"#;

        // The scan visits EVERY line, so a two-line tail is the shape to assert on.
        let two = |a: String, b: String| format!("{a}\n{b}\n").into_bytes();
        assert!(
            matches!(
                cc_activity_recency(&two(line("pr-link", ""), line("assistant", ""))),
                TailActivity::At(_)
            ),
            "a sidecar line before a turn must not stop the scan"
        );
        for odd in [r#"{"timestamp":"2026-07-29T05:46:24.525Z"}"#, "42"] {
            assert_eq!(
                cc_activity_recency(&two(odd.to_string(), line("pr-link", ""))),
                TailActivity::Unknown,
                "{odd} must leave the tail unclassifiable, never SidecarOnly — both \
                 bails are separate lines of code (a valid-JSON NON-object, and an \
                 object with no `type`), and SidecarOnly gates the session while \
                 Unknown does not, so the sidecars around it must not vouch for it"
            );
        }

        match cc_activity_recency(line("assistant-v2", turn).as_bytes()) {
            TailActivity::At(_) => {}
            other => panic!("a payload-carrying unnamed type must date the tail, got {other:?}"),
        }
        assert_eq!(
            cc_activity_recency(line("history-suppression", "").as_bytes()),
            TailActivity::SidecarOnly,
            "a payload-less unnamed type must read as sidecar — it is metadata, and \
             must not vouch for a dead session's mtime"
        );
        // Spelled out, NOT iterated from `ACTIVITY_TYPES`: a loop over the list the
        // classifier reads would shrink on a drop instead of failing.
        let by_name = [
            "assistant",
            "attachment",
            "file-history-delta",
            "queue-operation",
            "system",
            "user",
        ];
        assert_eq!(ACTIVITY_TYPES, by_name, "the turn-by-NAME set changed");
        for ty in by_name {
            assert!(
                matches!(
                    cc_activity_recency(line(ty, "").as_bytes()),
                    TailActivity::At(_)
                ),
                "{ty} is a turn by NAME and must date the tail"
            );
        }
        for half in [
            r#","message":{"role":"assistant"}"#,
            r#","message":{"content":[]}"#,
        ] {
            assert_eq!(
                cc_activity_recency(line("some-new-type", half).as_bytes()),
                TailActivity::SidecarOnly,
                "half a `message` must not read as a turn — the predicate is \
                 the CONJUNCTION, or a future CC sidecar type floods: {half}"
            );
        }
    }

    #[test]
    fn a_metadata_only_tail_does_not_refresh_the_activity_clock() {
        // A session whose last real turn was days ago, then a run of sidecar
        // lines a DIFFERENT live session appended.
        let tail = concat!(
            r#"{"type":"assistant","timestamp":"2026-07-29T05:46:24.525Z"}"#,
            "\n",
            r#"{"type":"bridge-session","sessionId":"s"}"#,
            "\n",
            r#"{"type":"custom-title","sessionId":"s"}"#,
            "\n",
            r#"{"type":"pr-link","timestamp":"2026-08-02T05:56:43.894Z"}"#,
            "\n",
        );
        assert_eq!(
            cc_activity_recency(tail.as_bytes()),
            TailActivity::At(1_785_303_984),
            "the July turn is the newest ACTIVITY, whatever the sidecars stamp"
        );
    }

    #[test]
    fn a_live_tail_reports_its_newest_turn_and_a_stampless_tail_reports_nothing() {
        let live = concat!(
            r#"{"type":"user","timestamp":"2026-08-02T06:04:54.650Z"}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-08-02T06:05:26.261Z"}"#,
            "\n",
            r#"{"type":"system","timestamp":"2026-08-02T06:05:26.613Z"}"#,
            "\n",
        );
        assert_eq!(
            cc_activity_recency(live.as_bytes()),
            TailActivity::At(1_785_650_726)
        );
        assert_eq!(
            cc_activity_recency(br#"{"type":"pr-link","timestamp":"2026-08-02T05:56:43.894Z"}"#),
            TailActivity::SidecarOnly
        );
        for blind in [
            &b""[..],
            br#"not json at all"#,
            br#"{"type":"assistant"}"#,
            br#"{"type":"assistant","timestamp":"not-a-date"}"#,
        ] {
            assert_eq!(
                cc_activity_recency(blind),
                TailActivity::Unknown,
                "{blind:?}"
            );
        }
    }

    #[test]
    fn assistant_line_model_becomes_a_model_info_observation() {
        let v = json!({
            "type": "assistant",
            "message": {"model": "claude-fable-5", "content": []}
        });
        let evs = decode_cc_line("/p/ses-1.jsonl", "claude-code", v);
        assert!(
            evs.iter().any(|e| matches!(e, AgentEvent::ModelInfo { model: Some(m), effort: None, .. } if m == "claude-fable-5")),
            "assistant model must surface, got {evs:?}"
        );
    }

    #[test]
    fn assistant_usage_becomes_a_fresh_token_observation() {
        let v = json!({
            "type": "assistant",
            "message": {"model": "claude-fable-5", "content": [], "usage": {
                "input_tokens": 1200, "cache_creation_input_tokens": 50000,
                "cache_read_input_tokens": 940000, "output_tokens": 5300}}
        });
        let evs = decode_cc_line("/p/ses-1.jsonl", "claude-code", v);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                AgentEvent::Usage {
                    fresh_tokens: 56500,
                    ..
                }
            )),
            "expected fresh=1200+50000+5300 (cache reads excluded), got {evs:?}"
        );
    }

    /// Every line of a message carries that one id; a line that lost it reads as
    /// a reading with no id.
    #[test]
    fn a_usage_reading_is_named_by_its_message_id_where_it_has_one() {
        let reading_id = |message: Value| {
            let v = json!({"type": "assistant", "message": message});
            decode_cc_line("/p/ses-1.jsonl", "claude-code", v)
                .into_iter()
                .find_map(|e| match e {
                    AgentEvent::Usage { reading_id, .. } => Some(reading_id),
                    _ => None,
                })
                .expect("a usage event")
        };
        let usage = json!({"input_tokens": 1, "output_tokens": 1});
        assert_eq!(
            reading_id(json!({"id": "msg_1", "content": [], "usage": usage})),
            Some("msg_1".to_string())
        );
        assert_eq!(
            reading_id(json!({"id": "", "content": [], "usage": usage})),
            None
        );
        assert_eq!(reading_id(json!({"content": [], "usage": usage})), None);
    }

    #[test]
    fn a_line_with_no_usage_names_its_reply_too() {
        let v = json!({"type": "assistant", "message": {"id": "msg_1", "content": []}});
        let events = decode_cc_line("/p/ses-1.jsonl", "claude-code", v);
        assert!(behind_reply(events, "msg_1").is_empty());
    }

    /// Only a random-shaped id is unique across sessions, so only it is a copy
    /// id.
    #[test]
    fn a_random_shaped_id_is_its_lines_copy_id() {
        let copies = |id: &str| {
            let message = json!({
                "id": id,
                "content": [{"type": "tool_use", "id": id.replace("msg_", "toolu_"), "name": "Read"}],
                "usage": {"input_tokens": 1, "output_tokens": 1},
            });
            let v = json!({"type": "assistant", "message": message});
            decode_cc_line("/p/ses-1.jsonl", "claude-code", v)
                .into_iter()
                .filter_map(|e| match e {
                    AgentEvent::Usage { copy_id, .. }
                    | AgentEvent::ToolUseStart { copy_id, .. } => Some(copy_id),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let anthropic = "msg_011CfxAKLW9QL1ahs7J9nLab";
        assert_eq!(
            copies(anthropic),
            [
                Some(CopyId::new(anthropic)),
                Some(CopyId::new(anthropic.replace("msg_", "toolu_")))
            ]
        );
        let scripted = "msg_0j52Kuc1lga-VWuW";
        assert!(copies(scripted).iter().all(Option::is_some), "{scripted}");
        let short = format!("msg_{}", "a".repeat(MIN_RANDOM_SUFFIX - 1));
        let unsafe_byte = format!("msg_{}.", "a".repeat(MIN_RANDOM_SUFFIX));
        for scoped in [
            "msg_1",
            "gw-msg_011CfxAKLW9QL1ahs7J9nLab",
            &short,
            &unsafe_byte,
        ] {
            assert_eq!(copies(scoped), [None, None], "{scoped}");
        }
    }

    #[test]
    fn usage_free_and_zero_usage_assistant_lines_stay_silent() {
        let v = json!({"type": "assistant", "message": {"content": []}});
        let evs = decode_cc_line("/p/ses-1.jsonl", "claude-code", v);
        assert!(!evs.iter().any(|e| matches!(e, AgentEvent::Usage { .. })));
        let v = json!({
            "type": "assistant",
            "message": {"content": [], "usage": {
                "input_tokens": 0, "cache_read_input_tokens": 123456, "output_tokens": 0}}
        });
        let evs = decode_cc_line("/p/ses-1.jsonl", "claude-code", v);
        assert!(
            !evs.iter().any(|e| matches!(e, AgentEvent::Usage { .. })),
            "cache-read-only reading must be silent, got {evs:?}"
        );
    }

    #[test]
    fn synthetic_and_empty_models_are_not_observations() {
        for model in ["<synthetic>", ""] {
            let v = json!({
                "type": "assistant",
                "message": {"model": model, "content": []}
            });
            let evs = decode_cc_line("/p/ses-1.jsonl", "claude-code", v);
            assert!(
                !evs.iter()
                    .any(|e| matches!(e, AgentEvent::ModelInfo { .. })),
                "{model:?} on a line with no level must not emit ModelInfo, got {evs:?}"
            );
        }
    }

    #[test]
    fn ultra_effort_markers_turn_ultracode_on_and_off() {
        for (kind, want) in [("ultra_effort_enter", true), ("ultra_effort_exit", false)] {
            let v = json!({"type": "attachment", "attachment": {"type": kind}});
            let evs = decode_cc_line("/p/ses-1.jsonl", "claude-code", v);
            assert!(
                matches!(evs[..], [AgentEvent::Ultracode { on, .. }] if on == want),
                "{kind} must decode ultracode {want}, got {evs:?}"
            );
        }
    }

    #[test]
    fn an_ultrathink_reminder_and_other_attachments_decode_nothing() {
        for kind in ["ultrathink_effort", "task_reminder"] {
            let v = json!({"type": "attachment", "attachment": {"type": kind}});
            let evs = decode_cc_line("/p/ses-1.jsonl", "claude-code", v);
            assert!(evs.is_empty(), "{kind} must decode nothing, got {evs:?}");
        }
    }

    #[test]
    fn an_assistant_line_carries_its_turns_effort_level() {
        let info = |model: &str, per_turn: Value| {
            let line = json!({
                "type": "assistant",
                "effort": "high",
                "perTurnEffort": per_turn,
                "message": {"model": model, "content": []}
            });
            decode_cc_line("/p/ses-1.jsonl", "claude-code", line)
                .into_iter()
                .find_map(|e| match e {
                    AgentEvent::ModelInfo { model, effort, .. } => Some((model, effort)),
                    _ => None,
                })
        };
        let some = |s: &str| Some(s.to_owned());
        let fable = some("claude-fable-5");
        assert_eq!(
            info("claude-fable-5", json!("xhigh")),
            Some((fable.clone(), some("xhigh")))
        );
        assert_eq!(
            info("claude-fable-5", Value::Null),
            Some((fable, some("high")))
        );
        assert_eq!(
            info("<synthetic>", json!("xhigh")),
            Some((None, some("xhigh")))
        );
    }

    #[test]
    fn subagent_hooks_with_empty_ids_are_err_not_fallthrough() {
        let event = "SubagentStart";
        let no_session = json!({"hook_event_name": event, "agent_id": "abc"});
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

    /// A session started before the install that unregistered `SubagentStop`
    /// keeps sending it until it restarts (`install::claude::HOST`'s
    /// `Refresh::NextStart`): it errs as unsupported and breadcrumbs
    /// `unknown_event`, once per subagent stop.
    #[test]
    fn an_unregistered_subagent_stop_is_drift() {
        let stop = json!({"hook_event_name": "SubagentStop", "session_id": "s",
                          "agent_id": "a1", "stop_hook_active": false});
        let mut decoded = None;
        let logs = crate::test_capture::capture_logs(|| {
            decoded = Some(test_decode(SOURCE_NAME, &stop));
        });
        assert!(
            matches!(
                decoded,
                Some(Err(crate::source::decoder::DecodeError::Unsupported { .. }))
            ),
            "{decoded:?}"
        );
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::UnknownEvent,
                &[("name", "SubagentStop")]
            ),
            "{logs}"
        );
    }

    fn child(id: &str) -> AgentId {
        AgentId::from_parts(SOURCE_NAME, &format!("agent-{id}"))
    }

    /// One session's root, as its hooks and the registry's polls tell of it.
    struct Session {
        scene: SceneState,
        reducer: Reducer,
        now: SystemTime,
    }

    impl Session {
        fn new() -> Self {
            let mut session = Self {
                scene: SceneState::uniform(4),
                reducer: Reducer::new(),
                now: SystemTime::UNIX_EPOCH,
            };
            session.hook("SessionStart", None);
            session
        }

        fn id() -> AgentId {
            AgentId::from_parts(SOURCE_NAME, "s")
        }

        fn apply(&mut self, event: AgentEvent, from: Transport) {
            self.now += Duration::from_secs(1);
            (self.reducer).apply(&mut self.scene, event, self.now, from);
        }

        fn fires(&mut self, event: &str, turn: Option<&str>, mut payload: Value) {
            payload["hook_event_name"] = json!(event);
            payload["session_id"] = json!("s");
            payload["cwd"] = json!("/repo");
            payload["prompt_id"] = json!(turn);
            for event in test_decode(SOURCE_NAME, &payload).expect("decodes") {
                self.apply(event, Transport::Hook);
            }
        }

        fn hook(&mut self, event: &str, turn: Option<&str>) {
            self.fires(event, turn, json!({}));
        }

        /// A whole call, in `turn`.
        fn calls(&mut self, id: &str, turn: &str) {
            for event in ["PreToolUse", "PostToolUse"] {
                let call = json!({"tool_name": "Bash", "tool_use_id": id});
                self.fires(event, Some(turn), call);
            }
        }

        fn polls(&mut self, idle: bool) {
            let agent_id = Self::id();
            self.apply(AgentEvent::ProofOfLife { agent_id, idle }, Transport::Jsonl);
        }

        #[track_caller]
        fn works(&self, when: &str) {
            let state = &self.scene.agents[&Self::id()].state;
            assert_eq!(*state, ActivityState::Running { item: None }, "{when}");
        }

        #[track_caller]
        fn rests(&self, when: &str) {
            let state = &self.scene.agents[&Self::id()].state;
            assert_eq!(*state, ActivityState::Idle, "{when}");
        }
    }

    #[test]
    fn a_turn_shows_from_its_prompt_to_its_end_whichever_it_is() {
        let mut session = Session::new();
        session.rests("no prompt yet");
        for (turn, end) in [("p1", "Stop"), ("p2", "StopFailure"), ("p3", "Interrupt")] {
            session.hook("UserPromptSubmit", Some(turn));
            session.works(turn);
            session.calls(turn, turn);
            session.works("between its calls");
            session.hook(end, Some(turn));
            session.rests(end);
        }
    }

    /// The prompt's hook runs in the background, so a short turn's end can be heard
    /// first, and so can its session's.
    #[test]
    fn a_prompts_hook_heard_past_its_turns_end_opens_nothing() {
        let mut session = Session::new();
        session.hook("Stop", Some("p1"));
        session.hook("UserPromptSubmit", Some("p1"));
        session.rests("its turn is over");
        session.hook("SessionEnd", None);
        session.hook("UserPromptSubmit", Some("p2"));
        let slot = &session.scene.agents[&Session::id()];
        assert!(slot.exiting_at.is_some(), "its session is over");
    }

    /// Another hook can block a `Stop`, and the turn's next call is the first sign of
    /// it (`claude_code/fixtures/stop-hook-hermetic`).
    #[test]
    fn a_turn_whose_stop_a_hook_blocks_shows_again_from_its_own_next_call() {
        let mut session = Session::new();
        session.hook("UserPromptSubmit", Some("p1"));
        for call in ["t1", "t2"] {
            session.hook("Stop", Some("p1"));
            let of_a_child = json!({"agent_id": "a1", "tool_name": "Bash", "tool_use_id": "c1"});
            session.fires("PreToolUse", Some("p1"), of_a_child);
            session.rests("its background child's call");
            session.calls(call, "p1");
            session.works("its own");
        }
        session.hook("Stop", Some("p1"));
        session.rests("its last stop");
    }

    /// A prompt queued in a turn, whose hook names that turn, runs in one of its own
    /// that no prompt's hook starts.
    #[test]
    fn an_end_closes_no_newer_turn_and_every_older_one() {
        let mut session = Session::new();
        session.hook("UserPromptSubmit", Some("p1"));
        session.hook("UserPromptSubmit", Some("p2"));
        session.hook("Stop", Some("p1"));
        session.works("an older turn's end");
        session.hook("Stop", Some("p3"));
        session.rests("the end of a turn queued in this one, which Ctrl+Enter cut short");
    }

    /// A refused prompt, an Esc before its hooks are done and a hook's
    /// `continue: false` end a turn with no hook to tell of it.
    #[test]
    fn an_idle_poll_closes_a_turn_the_last_poll_saw_open() {
        let mut session = Session::new();
        session.polls(true);
        session.hook("UserPromptSubmit", Some("p1"));
        session.polls(true);
        session.works("opened since the last poll");
        session.polls(false);
        session.works("not idle");
        session.polls(true);
        session.rests("idle, and open at the last poll");

        session.hook("UserPromptSubmit", Some("p2"));
        session.polls(true);
        session.works("the next turn");
    }

    /// Claude Code asks at rest too, as when a usage limit it stopped at has passed
    /// (<https://code.claude.com/docs/en/hooks#notification>), and no hook tells of
    /// the answer.
    #[test]
    fn a_wait_raised_between_turns_ends_as_the_next_one_starts() {
        let mut session = Session::new();
        session.hook("StopFailure", Some("p1"));
        let stale = json!({"notification_type": "quota_auto_resume_stale"});
        session.fires("Notification", Some("p1"), stale);
        let state = &session.scene.agents[&Session::id()].state;
        assert!(
            matches!(state, ActivityState::RequiresAction { .. }),
            "{state:?}"
        );
        session.hook("UserPromptSubmit", Some("p2"));
        session.works("its next turn");
    }

    fn child_ends(events: &[AgentEvent]) -> Vec<AgentId> {
        (events.iter())
            .filter_map(|e| match e {
                AgentEvent::SessionEnd {
                    agent_id,
                    as_child: true,
                } => Some(*agent_id),
                _ => None,
            })
            .collect()
    }

    /// A notice's text as CC builds it (`ta` in the 2.1.332 bundle): its
    /// header, then fields a model writes, a task id quoted among them.
    fn notice_text(ids: &[&str], status: Option<&str>) -> String {
        let mut text = String::from("<task-notification>");
        for id in ids {
            text.push_str(&format!("\n<task-id>{id}</task-id>"));
        }
        text.push_str("\n<tool-use-id>toolu_1Ife7QDYZclFl2EO</tool-use-id>");
        text.push_str("\n<task-type>local_agent</task-type>");
        text.push_str("\n<output-file>/tmp/t/tasks/a1.output</output-file>");
        if let Some(status) = status {
            text.push_str(&format!("\n<status>{status}</status>"));
        }
        text.push_str(
            "\n<summary>Agent \"r\" finished</summary>\n<result>it quoted\n\
             <task-id>a9</task-id>\n<status>completed</status></result>\n</task-notification>",
        );
        text
    }

    const OWN_TASK: &str = r#"{"kind": "task-notification", "producer": "session-task"}"#;

    /// The notice an idle parent takes as a `user` row, and the one a busy
    /// parent takes as a `queued_command` attachment
    /// (`claude_code/fixtures/subagent-busy-parent-hermetic`).
    fn notice_lines(text: &str, origin: Option<Value>) -> [Value; 2] {
        let mut user = json!({"type": "user", "timestamp": "2026-11-30T18:04:29.468Z",
                              "message": {"role": "user", "content": text}});
        let mut queued = json!({"type": "queued_command", "commandMode": "task-notification",
                                "prompt": text});
        if let Some(origin) = origin {
            user["origin"] = origin.clone();
            queued["origin"] = origin;
        }
        let attachment = json!({"type": "attachment", "timestamp": "2026-11-30T18:04:29.468Z",
                                "attachment": queued});
        [user, attachment]
    }

    fn ended_by(line: Value) -> Vec<AgentId> {
        child_ends(&decode_cc_line("/p/s.jsonl", SOURCE_NAME, line))
    }

    #[test]
    fn a_delivered_notice_ends_its_run_on_a_stopped_status() {
        let own: Value = serde_json::from_str(OWN_TASK).expect("an origin");
        for status in ["completed", "failed", "killed", "stopped"] {
            for line in notice_lines(&notice_text(&["a1"], Some(status)), Some(own.clone())) {
                assert_eq!(ended_by(line), [child("a1")], "{status}");
            }
        }
        for (text, why) in [
            (notice_text(&["a1"], None), "a resumed run's notice"),
            (notice_text(&["a1"], Some("running")), "an unknown status"),
            (
                notice_text(&["a1", "a2"], Some("failed")),
                "a restart's notice",
            ),
            (
                notice_text(&["wljz2zg4j"], Some("completed")),
                "a Workflow run's notice",
            ),
            (
                format!("re: {}", notice_text(&["a1"], Some("completed"))),
                "a quote",
            ),
        ] {
            for line in notice_lines(&text, Some(own.clone())) {
                assert_eq!(ended_by(line), [], "{why}");
            }
        }
    }

    /// Every other origin a `task-notification` delivery carries (the 2.1.332
    /// bundle's origin schema), and a human's queued prompt.
    #[test]
    fn a_notice_cc_did_not_stamp_ends_nothing() {
        let text = notice_text(&["a1"], Some("completed"));
        for origin in [
            None,
            Some(json!({"kind": "human"})),
            Some(json!({"kind": "task-notification"})),
            Some(json!({"kind": "task-notification", "subkind": "peer-send-message"})),
            Some(json!({"kind": "task-notification", "subkind": "scheduled-trigger"})),
            Some(json!({"kind": "peer", "producer": "session-task"})),
        ] {
            for line in notice_lines(&text, origin.clone()) {
                assert_eq!(ended_by(line), [], "{origin:?}");
            }
        }
        let mut prompt = notice_lines(&text, serde_json::from_str(OWN_TASK).ok())[1].clone();
        prompt["attachment"]["commandMode"] = json!("prompt");
        assert_eq!(ended_by(prompt), [], "a queued prompt");
    }

    #[test]
    fn a_workflow_journal_ends_each_agent_it_records() {
        let journal = "/h/.claude/projects/-p/s/subagents/workflows/wf_1/journal.jsonl";
        let line = |v: Value| child_ends(&decode_cc_line(journal, SOURCE_NAME, v));
        assert_eq!(
            line(json!({"type": "result", "key": "v2:k", "agentId": "a1", "result": "r"})),
            [child("a1")]
        );
        assert_eq!(
            line(json!({"type": "failed", "key": "v2:k", "agentId": "a2"})),
            [child("a2")]
        );
        for quiet in [
            json!({"type": "launched"}),
            json!({"type": "started", "key": "v2:k", "agentId": "a1", "label": "a"}),
            json!({"type": "failed", "key": "v2:k", "agentId": ""}),
        ] {
            assert_eq!(line(quiet.clone()), [], "{quiet}");
        }
        let logs = crate::test_capture::capture_logs(|| {
            assert_eq!(line(json!({"type": "cancelled", "agentId": "a1"})), []);
            assert_eq!(line(json!({"type": "result", "agent": "a1"})), []);
        });
        assert!(
            !crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::UnknownEvent,
                &[("name", "cancelled")]
            ),
            "a record type no reader knows costs no event: {logs}"
        );
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &[("event", "result"), ("field", "agentId")]
            ),
            "{logs}"
        );
        assert_eq!(
            child_ends(&decode_cc_line(
                "/h/.claude/projects/-p/s.jsonl",
                SOURCE_NAME,
                json!({"type": "result", "agentId": "a1"})
            )),
            [],
            "a transcript's line is no journal's"
        );
    }

    fn background_links(events: &[AgentEvent]) -> Vec<(AgentId, AgentId)> {
        (events.iter())
            .filter_map(|e| match e {
                AgentEvent::ParentLink {
                    agent_id,
                    parent_id,
                } => Some((*agent_id, *parent_id)),
                _ => None,
            })
            .collect()
    }

    /// A dispatch whose result says its child runs on, at launch or once the
    /// user backgrounds it, says so ahead of its call's end on either
    /// transport, so that end never ends the child.
    #[test]
    fn a_dispatch_result_that_runs_on_names_its_child_background() {
        let root = AgentId::from_parts(SOURCE_NAME, "s");
        let row = |status: &str| {
            let line = json!({"type": "user", "timestamp": "2026-11-30T18:04:29.468Z",
                "toolUseResult": {"status": status, "agentId": "a1"},
                "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_a", "content": "ok"}]}});
            decode_cc_line("/p/s.jsonl", SOURCE_NAME, line)
        };
        let launched = row(RUNS_ON);
        assert_eq!(background_links(&launched), [(child("a1"), root)]);
        assert!(
            matches!(
                &launched[..],
                [AgentEvent::ParentLink { .. }, AgentEvent::ToolUseEnd { .. }]
            ),
            "the link lands before the call's end: {launched:?}"
        );
        assert_eq!(background_links(&row("completed")), []);

        let post = |status: &str, by: Option<&str>| {
            let mut v = json!({"hook_event_name": "PostToolUse", "session_id": "s", "cwd": "/r",
                "tool_name": "Agent", "tool_use_id": "toolu_a",
                "tool_input": {"description": "d", "prompt": "p"},
                "tool_response": {"status": status, "agentId": "a1"}});
            if let Some(agent) = by {
                v["agent_id"] = json!(agent);
            }
            test_decode(SOURCE_NAME, &v).expect("decodes")
        };
        let launched = post(RUNS_ON, None);
        assert_eq!(background_links(&launched), [(child("a1"), root)]);
        let ended = |e: &AgentEvent| matches!(e, AgentEvent::ToolUseEnd { .. });
        assert!(
            launched.iter().position(ended) > Some(0),
            "the link lands before the call's end: {launched:?}"
        );
        assert_eq!(
            background_links(&post(RUNS_ON, Some("a0"))),
            [(child("a1"), child("a0"))],
            "a subagent's own dispatch"
        );
        assert_eq!(background_links(&post("completed", None)), []);
    }

    /// A subagent's meta file (`C$n` in the 2.1.332 bundle) names the call that
    /// runs it in the foreground, in its own parent's transcript.
    #[test]
    fn a_foreground_runs_meta_file_names_its_dispatch() {
        let transcript = "/h/.claude/projects/-p/s/subagents/agent-a1.jsonl";
        let meta = PathBuf::from("/h/.claude/projects/-p/s/subagents/agent-a1.meta.json");
        assert_eq!(
            SUBAGENT_META.path_for(Path::new(transcript)),
            Some(meta.clone())
        );
        assert_eq!(
            SUBAGENT_META.transcript_of(&meta),
            Some(PathBuf::from(transcript))
        );
        let root = Path::new("/h/.claude/projects/-p/s.jsonl");
        assert_eq!(SUBAGENT_META.path_for(root), None);
        assert_eq!(
            SUBAGENT_META.transcript_of(&root.with_file_name("s.meta.json")),
            None
        );
        let decoded = |meta: Value| decode_meta(transcript, SOURCE_NAME, &meta);
        let dispatched = |parent: AgentId| {
            vec![AgentEvent::Dispatched {
                agent_id: child("a1"),
                parent_id: parent,
                tool_use_id: "toolu_a".into(),
            }]
        };
        let root = AgentId::from_parts(SOURCE_NAME, "s");
        assert_eq!(
            decoded(
                json!({"agentType": "web-fetch", "requestShape": "foreground",
                           "toolUseId": "toolu_a"})
            ),
            dispatched(root)
        );
        assert_eq!(
            decoded(json!({"requestShape": "foreground", "toolUseId": "toolu_a",
                           "parentAgentId": "a0"})),
            dispatched(child("a0"))
        );
        for quiet in [
            json!({"requestShape": "background", "toolUseId": "toolu_a"}),
            json!({"requestShape": "foreground", "inWorkflowRun": true}),
        ] {
            assert_eq!(decoded(quiet.clone()), [], "{quiet}");
        }
        for (meta, field) in [
            (json!({"agentType": "x"}), "requestShape"),
            (json!({"requestShape": "foreground"}), "toolUseId"),
        ] {
            let logs = crate::test_capture::capture_logs(|| {
                assert_eq!(decoded(meta.clone()), []);
            });
            let fields = [("event", META_SUFFIX), ("field", field)];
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
        let unknown = |meta: Value| {
            let logs = crate::test_capture::capture_logs(|| assert_eq!(decoded(meta), []));
            let name = [("name", "requestShape:detached")];
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::UnknownEvent,
                &name,
            )
        };
        assert!(unknown(
            json!({"requestShape": "detached", "toolUseId": "toolu_a"})
        ));
        assert!(!unknown(json!({"requestShape": "detached"})));
    }

    #[test]
    fn a_path_names_only_a_subagent() {
        let child = Path::new("/x/projects/proj/subagents/agent-1.jsonl");
        assert_eq!(cc_path_label(child).as_deref(), Some("subagent"));
        let root = "/Users/me/.claude/projects/-Users-me-subagents-paper/abc.jsonl";
        assert_eq!(cc_path_label(Path::new(root)), None);
    }

    // If the per-line decode ever keys differently from the registry row's
    // `id_from_path` deriver, one CC session splits into two sprites.
    #[test]
    fn decode_cc_line_keys_agent_id_on_cc_id_from_path() {
        let path = "/Users/me/.claude/projects/p/01000000-0000-7000-8000-0000000000cc.jsonl";
        let events = decode_cc_line(
            path,
            "claude-code",
            serde_json::json!({"type":"assistant","attributionAgent":"explorer","message":{"content":[]}}),
        );
        let expected =
            AgentId::from_parts("claude-code", &cc_id_from_path(std::path::Path::new(path)));
        assert_eq!(
            events[0].agent_id(),
            expected,
            "decode_cc_line must key its AgentId on cc_id_from_path (the deriver)"
        );
    }

    #[test]
    fn quoted_exit_wrapper_in_user_content_never_ends_the_session() {
        let prose =
            "the transcript shows <command-name>/exit</command-name> as a wrapped line — why?";
        let v = serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": prose }
        });
        let events = decode_cc_line("/x/.claude/projects/p/s.jsonl", "claude-code", v);
        assert!(
            events.is_empty(),
            "quoting the wrapper must not emit SessionEnd: {events:?}"
        );
    }

    #[test]
    fn string_content_turns_emit_no_tool_events() {
        for ty in ["assistant", "user"] {
            let v = serde_json::json!({
                "type": ty,
                "message": { "role": ty, "content": "just some prose, no tool blocks" }
            });
            let out = decode_cc_line("/x/.claude/projects/p/s.jsonl", "claude-code", v);
            assert!(
                out.is_empty(),
                "{ty} turn with string content must emit no events"
            );
        }
        let exit = serde_json::json!({
            "type": "user",
            "message": { "role": "user", "content": "<command-name>/exit</command-name>" }
        });
        let out = decode_cc_line("/x/.claude/projects/p/s.jsonl", "claude-code", exit);
        assert!(
            out.is_empty(),
            "slash-command content must not emit lifecycle events: {out:?}"
        );
    }

    #[test]
    fn decode_cc_line_non_object_value_decodes_to_nothing() {
        let path = "/x/.claude/projects/p/s.jsonl";
        assert!(
            decode_cc_line(path, "claude-code", serde_json::json!([1, 2, 3])).is_empty(),
            "a bare array line must emit no events"
        );
        assert!(
            decode_cc_line(path, "claude-code", serde_json::json!("raw string line")).is_empty(),
            "a bare string line must emit no events"
        );
    }

    #[test]
    fn no_sidecar_line_breadcrumbs_whether_or_not_we_have_seen_its_type() {
        let path = "/x/.claude/projects/p/s.jsonl";
        let quiet = crate::test_capture::capture_logs(|| {
            for v in [
                json!({"type": "quantum-line", "foo": 1}),
                // #935's instance: shipped by CC and read by nothing here.
                json!({"type": "history-suppression", "cause": "x"}),
                // #959's instances — message-less sidecars seen since CC 2.1.211
                // (atis-latch is in the hermetic recordings' `dropped`; cost-state is
                // corpus-sampled and abridged).
                json!({"type": "atis-latch", "atis": "", "sessionId": "s"}),
                json!({"type": "cost-state", "totalCostUSD": 0.5, "sessionId": "s"}),
                // #1694's: a request message stored by hash since CC 2.1.300,
                // message-shaped but untimestamped.
                json!({"type": "api-request-blob", "hash": "h", "sessionId": "s",
                       "message": {"role": "user", "content": [{"type": "text", "text": "hi"}]}}),
                // TYPELESS but payload-carrying: the `!ty.is_empty()` guard, or
                // the breadcrumb names nothing at all.
                json!({"timestamp": "t", "message": {"role": "assistant", "content": []}}),
                json!({"type": "mode", "mode": "acceptEdits"}),
                json!({"type": "last-prompt", "prompt": "hi"}),
                json!({"type": "worktree-state"}),
                json!({"type": "frame-link", "url": "x"}),
                json!({"type": "pr-link"}),
                json!({"type": "bridge-session"}),
                json!({"type": "system", "subtype": "brand_new_subtype_2027"}),
                // INNER discriminator: the guard reads the top-level `type`.
                json!({"type": "attachment", "attachment": {"type": "brand_new_kind_2027"}}),
            ] {
                assert!(
                    decode_cc_line(path, "claude-code", v).is_empty(),
                    "a sidecar line decodes to no events"
                );
            }
        });
        assert!(
            !quiet.contains(crate::source::drift::TARGET),
            "a line carrying nothing we read reached the drift log, got:\n{quiet}"
        );
    }

    #[test]
    fn tool_use_without_name_emits_tool_use_start_with_question_mark_detail() {
        let out = decode_cc_line(
            "/x/.claude/projects/p/s.jsonl",
            "claude-code",
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"tu1"}]}}),
        );
        assert_eq!(out.len(), 1, "one tool_use block → one ToolUseStart");
        match &out[0] {
            AgentEvent::ToolUseStart {
                tool_use_id,
                detail,
                ..
            } => {
                assert_eq!(tool_use_id.as_deref(), Some("tu1"));
                assert_eq!(
                    detail.as_ref(),
                    Some(&generic_keyed_detail(SOURCE_NAME, "?", None)),
                    "a name-less tool_use substitutes the \"?\" fallback name"
                );
            }
            other => panic!("expected ToolUseStart, got {other:?}"),
        }
    }

    #[test]
    fn assistant_content_skips_non_object_and_non_tool_use_blocks() {
        let out = decode_cc_line(
            "/x/.claude/projects/p/s.jsonl",
            "claude-code",
            json!({"type":"assistant","message":{"content":[
                42,
                {"type":"text","text":"hi"},
                {"type":"tool_use","id":"tu","name":"Read","input":{"file_path":"/a"}}
            ]}}),
        );
        assert_eq!(
            out.len(),
            1,
            "only the real tool_use block decodes; the int + text block are skipped: {out:?}"
        );
        match &out[0] {
            AgentEvent::ToolUseStart {
                tool_use_id,
                detail,
                ..
            } => {
                assert_eq!(tool_use_id.as_deref(), Some("tu"));
                assert_eq!(
                    detail.as_ref(),
                    Some(&generic_keyed_detail(
                        SOURCE_NAME,
                        "Read",
                        Some(&json!({"file_path":"/a"}))
                    )),
                    "the surviving block is the Read tool_use"
                );
            }
            other => panic!("expected ToolUseStart, got {other:?}"),
        }
    }

    #[test]
    fn user_content_skips_every_block_but_a_tool_result_naming_its_call() {
        let ends = |content| {
            let line = json!({"type":"user","message":{"content":content}});
            decode_cc_line("/x/.claude/projects/p/s.jsonl", "claude-code", line)
        };
        let out = ends(json!([
            "str",
            {"type":"text","text":"hi"},
            {"type":"tool_result","tool_use_id":"tu"}
        ]));
        assert_eq!(out.len(), 1, "{out:?}");
        match &out[0] {
            AgentEvent::ToolUseEnd { tool_use_id, .. } => {
                assert_eq!(tool_use_id.as_deref(), Some("tu"));
            }
            other => panic!("expected ToolUseEnd, got {other:?}"),
        }
        for unnamed in [
            json!({"type":"tool_result"}),
            json!({"type":"tool_result","tool_use_id":""}),
        ] {
            let logs = crate::test_capture::capture_logs(|| {
                let out = ends(json!([unnamed]));
                assert!(out.is_empty(), "{unnamed}: {out:?}");
            });
            let fields = [("event", "tool_result"), ("field", "tool_use_id")];
            assert!(
                crate::source::drift::breadcrumbed(
                    &logs,
                    SOURCE_NAME,
                    crate::source::drift::DriftKind::MissingField,
                    &fields
                ),
                "{unnamed}: {logs}"
            );
        }
    }
}

#[cfg(test)]
mod cc_id_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn cc_id_from_path_root_is_filename_uuid() {
        let p = Path::new(
            "/Users/me/.claude/projects/-Users-me-proj/01000000-0000-7000-8000-0000000000cc.jsonl",
        );
        assert_eq!(cc_id_from_path(p), "01000000-0000-7000-8000-0000000000cc");
    }

    #[test]
    fn cc_id_from_path_subagent_is_agent_stem() {
        let p = Path::new(
            "/Users/me/.claude/projects/-Users-me-proj/01000000-0000-7000-8000-0000000000cc/subagents/agent-a0a7dc28dd772bd0d.jsonl",
        );
        assert_eq!(cc_id_from_path(p), "agent-a0a7dc28dd772bd0d");
    }

    #[test]
    fn cc_id_from_path_empty_for_no_stem() {
        assert_eq!(cc_id_from_path(Path::new("")), "");
    }

    #[test]
    fn attribution_agent_label_is_capped_at_the_decode_boundary() {
        let path = "/p/x/s.jsonl";
        let long = "é".repeat(MAX_DECODED_FIELD_CHARS * 10);
        let events = decode_cc_line(
            path,
            "claude-code",
            serde_json::json!({"type":"assistant","attributionAgent": long, "message":{"content":[]}}),
        );
        match &events[0] {
            AgentEvent::Rename { label, .. } => {
                assert_eq!(label.chars().count(), MAX_DECODED_FIELD_CHARS + 1);
                assert!(label.ends_with('…'));
            }
            other => panic!("expected Rename, got {other:?}"),
        }

        let events = decode_cc_line(
            path,
            "claude-code",
            serde_json::json!({"type":"assistant","attributionAgent":"explorer","message":{"content":[]}}),
        );
        assert!(
            matches!(&events[0], AgentEvent::Rename { label, .. } if label == "explorer"),
            "a short label must pass through unchanged, got {events:?}"
        );
    }
}
