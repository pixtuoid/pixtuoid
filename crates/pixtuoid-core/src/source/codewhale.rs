//! CodeWhale source — HOOK-ONLY. There is no tailable per-session transcript
//! to watch: a saved session is its `{id}.json`, rewritten whole
//! (`crates/engine/src/session_manager.rs:2947-2950`, `:5228-5230`), and headless
//! `codewhale exec` fires no session lifecycle (`docs/HOOKS.md:49-57`). Cites are
//! `codewhale-hq/Codewhale` at `v0.10.6`.
//!
//! CodeWhale's hooks DON'T hand the command a CC-shaped JSON payload on stdin —
//! identity travels as ENV VARS (`docs/HOOKS.md:308-332`). So the shim runs in
//! **env-mode** (`pixtuoid-hook --event <name>`): it reads the env vars and
//! synthesizes this payload, stamped `_pixtuoid_source: "codewhale"`:
//!
//! ```json
//! {"event":"tool_call_before","session_id":"sess_1a2b3c4d","cwd":"/repo","tool":"bash","tool_args":"{\"command\":\"ls -la\"}","tool_call_id":"7f7a…"}
//! ```
//!
//! - **Key on `session_id`.** Every event of one TUI session carries the same
//!   `CODEWHALE_SESSION_ID` (`crates/engine/src/hooks/executor.rs:416-419`), so two
//!   sessions in one workspace are two sprites. A tool call's before and after share
//!   `CODEWHALE_TOOL_CALL_ID` (`:372-375`). A desktop or web thread's calls start
//!   under the `codewhale app-server`'s one id
//!   (`crates/engine/src/runtime_threads/manager.rs:4262-4282`) and end under the
//!   thread's own (`:332-384`), so its threads share one sprite.
//!
//! - **[`AgentEvent::UserActionRequest`].** `waiting_for_user` fires as an approval prompt opens, a
//!   question is asked or a goal continuation parks (`docs/HOOKS.md:264`); its
//!   `reason` rides stdin (`:268-269`), which env-mode never reads, so every wait
//!   reads alike. An answer the turn goes on after fires `session_busy`, and one
//!   that leaves nothing to do `session_idle`
//!   (`crates/tui/src/tui/ui/observer_hooks.rs:178-196`).
//!
//! - **Exit profile.** `session_end` fires on a graceful shutdown
//!   (`docs/HOOKS.md:252`). An ABRUPT exit fires none — the shim resolves
//!   CodeWhale's pid by walking past the runner's shell (`sh -c`, or `cmd /C` on
//!   Windows: `crates/engine/src/hooks/executor.rs:1662-1677`; #528) and
//!   `hook::HookPidWatch` ends the sprite when that pid dies. A desktop or web
//!   thread fires only engine events, none at its end (`docs/HOOKS.md:26-36`), and
//!   runs in the `codewhale app-server` (`docs/RUNTIME_API.md:5-9`), which
//!   outlives it. An editor's ACP session and `codewhale exec --hooks` fire
//!   `tool_call_before` and no tool end (`docs/HOOKS.md:39`, `:35`), so their last
//!   tool shows until the next, the stale sweep or their process's exit, which
//!   [`Corroboration::Twice`](crate::source::registry::Corroboration::Twice) sees
//!   only after a second hook: a run of one call stays until the sweep.

use crate::source::decoder::{
    DecodeResult as Result, Hook, TargetKey, Tools, generic_keyed_detail, non_empty, required,
    required_or_err,
};
use serde_json::Value;

use crate::AgentId;
use crate::source::registry::{
    ChildEndInference, Corroboration, Envelope, FocusChannel, HookDecoding, SessionField,
    SourceCaps, SourceDescriptor, SourceKind,
};
use crate::source::{AgentEvent, RequestKeys, Resolution, ToolDetail};

/// The CodeWhale CLI source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "codewhale";

/// `crates/engine/src/tools/registry.rs:978-1081`, which reserves retired names too
/// (`js_execution`: `CHANGELOG.md:1042`).
const TOOLS: Tools = Tools {
    // A question fires `waiting_for_user`.
    asking: &[],
    edit: &[
        "edit",
        "write",
        "edit_file",
        "write_file",
        "apply_patch",
        "fim_edit",
    ],
    read: &["read", "read_file"],
    search: &["file_search", "grep_files"],
    shell: &[
        "Run",
        "bash",
        "code_execution",
        "execute_tools",
        "terminal_run",
        "terminal_send",
    ],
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
    display_name: "CodeWhale",
    label_prefix: "cw",
    verified_version: "0.10.6",
    version_probe: Some(&["codewhale", "--version"]),
    home_env: None,
    kind: SourceKind::Agent {
        transcript: None,
        hook: Some(HookDecoding::ClaimsAll {
            envelope: ENVELOPE,
            decode: decode_cw_hook_payload,
            cross_fired: None,
        }),
        caps: SourceCaps {
            // The module doc's exit profile.
            exits_can_go_unseen: true,
            // A TUI's `message_submit` re-emits SessionStart, but a desktop or web
            // thread fires only engine events (`docs/HOOKS.md:26-36`), so a swept
            // one returns on its next tool call alone.
            re_registers_each_turn: false,
            // The recorded dispatch (`codewhale/fixtures/child-error-hermetic`)
            // fires nothing of the child's own between `subagent_spawn` and
            // `subagent_complete`.
            delegations_are_hook_silent: true,
            // `agent start` returns at dispatch, its child running on until its
            // own `subagent_complete` (the same recording).
            child_end_inference: ChildEndInference::None,
            child_hooks_unnamed: false,
            brackets_turns: false,
            asking_calls_run_alone: false,
        },
        tools: &TOOLS,
        focus: FocusChannel::ShimStamp(Corroboration::Twice),
    },
    #[cfg(feature = "native")]
    native: crate::source::registry::Native::NONE,
};

/// CodeWhale's one sub-agent tool; its `action` picks the verb
/// (`parse_agent_tool_action`, `codewhale-hq/Codewhale`
/// `crates/engine/src/tools/subagent/mod.rs:14613`). The CHILD gets its own sprite from the
/// `subagent_spawn`/`subagent_complete` observer hooks.
pub(crate) const SUBAGENT_TOOL: &str = "agent";

/// The [`SUBAGENT_TOOL`] actions that hand the turn to a child, so the PARENT
/// reads "Delegating": upstream's `Start` aliases dispatch one, its `Wait` aliases
/// block on it and its `WaitBoard` aliases on what one posts
/// (`crates/engine/src/tools/subagent/mod.rs:14617-14631`), while the other
/// actions only read or steer one.
pub(crate) const DELEGATING_ACTIONS: &[&str] = &[
    "start",
    "spawn",
    "run",
    "wait",
    "join",
    "await",
    "block",
    "wait_board",
    "board_wait",
    "park",
];

/// Whether an [`SUBAGENT_TOOL`] call is one of the [`DELEGATING_ACTIONS`].
/// Mirrors upstream's resolver: the first non-null, non-blank `action`/`op`,
/// case-folded, and start when absent
/// (`crates/engine/src/tools/subagent/mod.rs:14613-14617`, `:20302-20326`).
fn agent_call_delegates(args: Option<&Value>) -> bool {
    let action = ["action", "op"]
        .into_iter()
        .find_map(|k| match args?.get(k)? {
            Value::Null => None,
            Value::String(s) if s.trim().is_empty() => None,
            v => Some(v),
        });
    action.is_none_or(|v| {
        v.as_str()
            .is_some_and(|a| DELEGATING_ACTIONS.contains(&a.trim().to_ascii_lowercase().as_str()))
    })
}

/// Where env-mode's synthesized payload names its event and session: field
/// names the raw subagent hooks share too (`docs/HOOKS.md:672-679`).
const ENVELOPE: Envelope = Envelope {
    event_field: "event",
    session_field: SessionField {
        within: None,
        field: "session_id",
    },
};

/// Decode one CodeWhale hook payload (already identified by
/// `_pixtuoid_source == "codewhale"`), keyed on `session_id`.
///
/// Every activity arm but a tool's end prepends an [`AgentEvent::Identity`]:
/// CodeWhale is HOOK-ONLY, so the identity is the one claim that registers a
/// session first seen mid-turn.
///
/// # Errors
///
/// If the payload lacks a non-empty field its event carries.
pub(crate) fn decode_cw_hook_payload(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    let (obj, event) = (hook.obj, hook.event);

    // Subagent observer hooks are forwarded RAW from CodeWhale's stdin, so they
    // carry CodeWhale's OWN field names and no `cwd` at all
    // (`codewhale/fixtures/child-error-hermetic`) — they must be handled before
    // the requirements below.
    if let Some(events) = decode_cw_subagent(hook)? {
        return Ok(Some(events));
    }

    let session = hook.session()?;
    let cwd = required_or_err(SOURCE_NAME, Some(event), "cwd", |k| non_empty(obj, k))?;
    let agent_id = AgentId::from_parts(SOURCE_NAME, session);
    let identity = || AgentEvent::identity(agent_id, SOURCE_NAME, session, Some(cwd.into()));
    let tool_use_id = || {
        obj.get("tool_call_id")
            .and_then(|s| s.as_str())
            .map(str::to_owned)
    };

    Ok(Some(match event {
        // message_submit (every TUI prompt: `docs/HOOKS.md:254`) re-registers a swept TUI
        // session. The focus pid rides an `Identity`, so a session no prompt has
        // reached still names it.
        "session_start" | "message_submit" => vec![
            AgentEvent::SessionStart {
                agent_id,
                source: SOURCE_NAME.to_string(),
                session_id: session.to_string(),
                cwd: cwd.into(),
                parent_id: None,
            },
            identity(),
        ],
        "tool_call_before" => {
            let tool =
                required(SOURCE_NAME, event, "tool", |k| obj.get(k)?.as_str()).unwrap_or_default();
            vec![
                identity(),
                AgentEvent::ToolUseStart {
                    agent_id,
                    tool_use_id: tool_use_id(),
                    detail: Some(cw_tool_detail(tool, obj.get("tool_args"))),
                    copy_id: None,
                },
            ]
        }
        // No `Identity`: a desktop or web thread's call ends under the thread's own
        // id (the module doc), which one would register as a second sprite.
        "tool_call_after" => vec![AgentEvent::ToolUseEnd {
            agent_id,
            tool_use_id: tool_use_id(),
        }],
        // Its exit hook is submitted at least one loop pass later, and both drain one FIFO across
        // `OBSERVER_DISPATCH_WORKERS` threads (`event_loop.rs:2467`, `observer_hooks.rs:178-196`,
        // `hooks/executor.rs:1187-1248`), so only a cancel pending as the dialog opens can land
        // this after its exit; the next `session_busy`, `session_idle` or end clears that
        // RequiresAction.
        "waiting_for_user" => vec![
            identity(),
            AgentEvent::user_action_request(agent_id, None, RequestKeys::default()),
        ],
        // Each turn's opening fires it too, when nothing waits (`docs/HOOKS.md:265`).
        "session_busy" => vec![
            identity(),
            AgentEvent::UserActionResolved {
                agent_id,
                by: Resolution::Answered,
            },
        ],
        "session_idle" => vec![identity(), AgentEvent::turn_end(agent_id)],
        "session_end" => vec![AgentEvent::SessionEnd {
            agent_id,
            as_child: false,
        }],
        _ => return Ok(None),
    }))
}

/// CodeWhale's `subagent_spawn` / `subagent_complete` observer hooks, forwarded
/// RAW from stdin so the payload is CodeWhale's own shape: `agent_id` = the
/// CHILD, `session_id` = its parent's session, `workspace` = the parent's cwd
/// (`docs/HOOKS.md:672-689`). `Ok(None)` for any other event.
fn decode_cw_subagent(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    let (obj, event) = (hook.obj, hook.event);
    let is_spawn = match event {
        "subagent_spawn" => true,
        "subagent_complete" => false,
        _ => return Ok(None),
    };
    let child = required_or_err(SOURCE_NAME, Some(event), "agent_id", |k| non_empty(obj, k))?;
    let child_id = AgentId::from_parts(SOURCE_NAME, child);

    if !is_spawn {
        // `as_child: true` puts the parent link + cascade on the reducer's
        // child ledger / scope tree.
        return Ok(Some(vec![AgentEvent::SessionEnd {
            agent_id: child_id,
            as_child: true,
        }]));
    }

    let parent = hook.session()?;
    Ok(Some(vec![AgentEvent::SessionStart {
        agent_id: child_id,
        source: SOURCE_NAME.to_string(),
        session_id: child.to_string(),
        cwd: required_or_err(SOURCE_NAME, Some(event), "workspace", |k| non_empty(obj, k))?.into(),
        parent_id: Some(AgentId::from_parts(SOURCE_NAME, parent)),
    }]))
}

/// CodeWhale-side tool detail: the dispatch is keyed on tool name and action,
/// because CodeWhale args carry no `subagent_type` for the shared semantic
/// detection to see. `tool_args` arrives as the raw `DEEPSEEK_TOOL_ARGS` JSON
/// STRING, so it is parsed first.
fn cw_tool_detail(tool: &str, raw_args: Option<&Value>) -> ToolDetail {
    let parsed: Option<Value> = raw_args
        .and_then(Value::as_str)
        .and_then(|s| serde_json::from_str(s).ok());
    if tool == SUBAGENT_TOOL && agent_call_delegates(parsed.as_ref()) {
        return ToolDetail::Task;
    }
    generic_keyed_detail(SOURCE_NAME, tool, parsed.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::decoder::test_decode;
    use serde_json::json;

    fn decode_all(v: Value) -> Vec<AgentEvent> {
        test_decode(SOURCE_NAME, &v).expect("decodes")
    }

    /// The payload's MAIN event: the LAST decoded one, since activity arms
    /// prepend an `Identity`.
    fn decode(v: Value) -> AgentEvent {
        decode_all(v).pop().expect("at least one event")
    }

    #[test]
    fn only_an_agent_call_that_hands_off_the_turn_is_a_task() {
        let is_task = |tool: &str, args: Value| {
            matches!(
                decode(json!({
                    "event": "tool_call_before", "session_id": "s", "cwd": "/r",
                    "tool": tool, "tool_args": args.to_string()
                })),
                AgentEvent::ToolUseStart { detail: Some(d), .. } if d.is_task()
            )
        };
        for args in [
            json!({"prompt": "x"}),
            json!({"action": "start"}),
            json!({"action": " Wait "}),
            json!({"action": "", "op": "join"}),
            json!({"action": null, "op": "spawn"}),
            json!({"action": "wait_board"}),
        ] {
            assert!(is_task("agent", args.clone()), "{args}");
        }
        for args in [
            json!({"action": "status"}),
            json!({"action": "peek"}),
            json!({"action": "cancel"}),
            json!({"op": "roster"}),
            json!({"action": 1}),
        ] {
            assert!(!is_task("agent", args.clone()), "{args}");
        }
        for tool in ["agent_spawn", "spawn_agent", "read_file"] {
            assert!(!is_task(tool, json!({"prompt": "x"})), "{tool}");
        }
    }

    #[test]
    fn a_tool_s_end_registers_no_session() {
        let thread_end = json!({
            "event": "tool_call_after", "session_id": "thr_1", "cwd": "/r", "tool_call_id": "c1"
        });
        let events = decode_all(thread_end);
        assert!(
            matches!(events.as_slice(), [AgentEvent::ToolUseEnd { .. }]),
            "{events:?}"
        );
    }

    #[test]
    fn an_empty_or_missing_session_or_cwd_is_malformed() {
        for v in [
            json!({"event": "session_end", "session_id": "s", "cwd": ""}),
            json!({"event": "session_end", "session_id": "s"}),
            json!({"event": "session_end", "session_id": "", "cwd": "/r"}),
            json!({"event": "session_end", "cwd": "/r"}),
        ] {
            assert!(test_decode(SOURCE_NAME, &v).is_err(), "{v}");
        }
    }

    #[test]
    fn unknown_event_bails_loudly() {
        for ev in ["turn_end", "mode_change", "on_error", "shell_env", "Bogus"] {
            assert!(
                test_decode(
                    SOURCE_NAME,
                    &json!({"event": ev, "session_id": "s", "cwd": "/r"})
                )
                .is_err(),
                "{ev} must bail (not registered, must not decode silently)"
            );
        }
    }

    #[test]
    fn subagent_spawn_registers_a_child_parented_to_its_session_sprite() {
        let ev = decode(json!({
            "event": "subagent_spawn",
            "agent_id": "agent-abc123",
            "session_id": "sess_dead",
            "workspace": "/Users/dev/cwproj",
            "prompt_preview": "investigate X"
        }));
        match ev {
            AgentEvent::SessionStart {
                agent_id,
                source,
                cwd,
                parent_id,
                ..
            } => {
                assert_eq!(source, SOURCE_NAME);
                assert_eq!(agent_id, AgentId::from_parts(SOURCE_NAME, "agent-abc123"));
                assert_eq!(
                    parent_id,
                    Some(AgentId::from_parts(SOURCE_NAME, "sess_dead")),
                    "parent link is the session-keyed sprite (= the session_start/message_submit agent)"
                );
                assert_eq!(cwd, std::path::PathBuf::from("/Users/dev/cwproj"));
            }
            other => panic!("expected SessionStart, got {other:?}"),
        }
    }

    #[test]
    fn subagent_complete_ends_the_child_as_a_child() {
        let ev = decode(json!({
            "event": "subagent_complete",
            "agent_id": "agent-abc123",
            "session_id": "sess_dead",
            "workspace": "/Users/dev/cwproj",
            "status": "completed"
        }));
        match ev {
            AgentEvent::SessionEnd { agent_id, as_child } => {
                assert_eq!(agent_id, AgentId::from_parts(SOURCE_NAME, "agent-abc123"));
                assert!(
                    as_child,
                    "subagent_complete is a CHILD end (drives the scope cascade)"
                );
            }
            other => panic!("expected SessionEnd, got {other:?}"),
        }
    }

    #[test]
    fn a_subagent_event_missing_a_field_it_carries_is_malformed() {
        let spawn = json!({
            "event": "subagent_spawn", "agent_id": "agent-xy",
            "session_id": "sess_dead", "workspace": "/r"
        });
        assert!(test_decode(SOURCE_NAME, &spawn).is_ok());
        for key in ["agent_id", "session_id", "workspace"] {
            let mut v = spawn.clone();
            v[key] = json!("");
            assert!(test_decode(SOURCE_NAME, &v).is_err(), "{key}");
        }
        assert!(test_decode(SOURCE_NAME, &json!({"event": "subagent_complete"})).is_err());
    }

    #[test]
    fn tool_call_before_without_tool_displays_question_mark() {
        let ev = decode(json!({"event": "tool_call_before", "session_id": "s", "cwd": "/r"}));
        assert!(
            matches!(ev, AgentEvent::ToolUseStart { detail: Some(d), .. }
            if d.display() == "?")
        );
    }

    #[test]
    fn malformed_tool_args_string_degrades_to_no_target() {
        let ev = decode(json!({
            "event": "tool_call_before", "session_id": "s", "cwd": "/r",
            "tool": "bash", "tool_args": "not json {"
        }));
        assert!(
            matches!(ev, AgentEvent::ToolUseStart { detail: Some(d), .. }
            if d.display() == "bash")
        );
    }
}
