//! Reasonix source — HOOK-ONLY (no JSONL watcher).
//!
//! Reasonix (<https://github.com/esengine/DeepSeek-Reasonix>) ships a hook system on CC's
//! event names (`internal/ext/hook/hook.go:41-66` @ v2.61.0); connecting it
//! links a GLOBAL plugin whose hooks run the shim —
//! project hooks run only once approved (`internal/ext/hook/hook.go:228-229`
//! @ v2.61.0), so those would silently not fire. Payloads
//! arrive on the shared hook socket stamped
//! `_pixtuoid_source: "reasonix"` in Reasonix's own payload shape, NOT CC's:
//!
//! ```json
//! {"event":"PreToolUse","sessionId":"s1","cwd":"/repo","toolName":"bash","toolArgs":{"command":"ls"}}
//! ```
//!
//! camelCase fields, `event` discriminator (not `hook_event_name`), no
//! transcript path, and no tool-call id on any event we register
//! (`internal/ext/hook/hook.go:828-848` Payload @ v2.61.0).
//! Every recorded payload carries `sessionId` (`reasonix/fixtures`), though
//! `Payload` declares it `omitempty`, so that is the AgentId key. Keying on the
//! workspace instead would merge two sessions in ONE project into a single
//! sprite.

use crate::source::decoder::DecodeResult as Result;
use serde_json::Value;

use crate::AgentId;
use crate::source::decoder::{
    Hook, MAX_DECODED_FIELD_CHARS, TargetKey, Tools, ellipsize, generic_keyed_detail, non_empty,
    required, required_or_err,
};
use crate::source::registry::{
    ChildEndInference, Corroboration, Envelope, FocusChannel, HookDecoding, SessionField,
    SourceCaps, SourceDescriptor, SourceKind,
};
use crate::source::{AgentEvent, RequestKeys, ToolDetail};

/// The Reasonix CLI source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "reasonix";

/// <https://github.com/esengine/DeepSeek-Reasonix/tree/v2.61.0/internal/tools/builtin>.
const TOOLS: Tools = Tools {
    // A question fires `Notification`.
    asking: &[],
    edit: &[
        "edit_file",
        "write_file",
        "multi_edit",
        "notebook_edit",
        "delete_range",
        "delete_symbol",
    ],
    read: &["read_file"],
    search: &["glob", "grep", "code_index"],
    shell: &["bash"],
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
    display_name: "Reasonix",
    label_prefix: "rx",
    verified_version: "2.61.0",
    version_probe: Some(&["reasonix", "--version"]),
    home_env: None,
    kind: SourceKind::Agent {
        transcript: None,
        hook: Some(HookDecoding::ClaimsAll {
            envelope: ENVELOPE,
            decode: decode_rx_hook_payload,
            cross_fired: None,
        }),
        caps: SourceCaps {
            // `SessionEnd` fires as a session closes (`internal/ext/hook/hook.go:56-57`
            // at v2.61.0; every `reasonix/fixtures` recording), and `hook::HookPidWatch`
            // ends one killed on the shim-stamped pid.
            exits_can_go_unseen: false,
            // UserPromptSubmit fires before every turn (`internal/ext/hook/hook.go:1-3`
            // at v2.61.0), the desktop's included (`:84-86`), and re-emits
            // SessionStart.
            re_registers_each_turn: true,
            // A subagent's hooks carry its own session id, the parent's
            // suffixed with its role (`internal/ext/hook/runner.go:57-66` at
            // v2.61.0), so the parent's slot emits NOTHING until the dispatch
            // tool's PostToolUse.
            delegations_are_hook_silent: true,
            // A child's session fires no end, and is keyed by a call id its
            // parent's tool hooks don't carry
            // (`internal/assembly/boot/delegation.go:96-108`,
            // `internal/ext/hook/hook.go:828-834` @ v2.61.0).
            child_end_inference: ChildEndInference::AnyTaskEnd,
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

/// Reasonix tools that spawn a subagent, so the slot reads "Delegating" while
/// it works (`internal/runtime/delegation/spawn.go:15`,
/// `internal/ext/skill/tools.go:413-425` @ v2.60.0).
const SUBAGENT_TOOLS: &[&str] = &[
    "spawn_agents",
    "explore",
    "locate",
    "research",
    "review",
    "security_review",
];

/// Reasonix's skill entry points: a `[subagent]` skill runs as a child through
/// a subagent runner, an inline one returns as a tool result
/// (`internal/ext/skill/tools.go:116-127`, `:217-228`,
/// `internal/assembly/boot/tool_wiring.go:139-140` @ v2.60.0). Their args
/// don't say which, so only the return re-states their Task. The return names
/// no call (`internal/ext/hook/runner.go:177-184`), and a subagent skill's
/// result is the child model's own answer
/// (`internal/runtime/delegation/runner.go:141-148` @ v2.60.0), which REVIEW.md's
/// Lifecycle authority keeps from gating it: an inline skill returning beside a
/// live child walks that child out until its next hook.
const SKILL_RUNNERS: &[&str] = &["run_skill", "read_only_skill"];

/// A role's hooks carry its parent's session id suffixed `:<role>`
/// (`internal/ext/hook/runner.go:57-66`), a subagent's `subagent:<call id>`
/// (`internal/assembly/boot/delegation.go:101-108` @ v2.60.0).
const SUBAGENT_ROLE: &str = ":subagent:";
/// The planner's and guardian's roles
/// (<https://github.com/esengine/DeepSeek-Reasonix/blob/v2.61.0/internal/assembly/boot/roles.go#L77>,
/// `#L112`): phases of the parent's own turn, not delegations.
const TURN_ROLES: &[&str] = &[":planner", ":guardian"];

/// The agent a session id names, and its parent's id when it is a subagent's:
/// every role hangs off the session's root runner
/// (`internal/assembly/boot/delegation.go:96` @ v2.60.0), so a subagent's own
/// subagent is the root's too.
fn session_of(id: &str) -> (&str, Option<&str>) {
    let own = TURN_ROLES
        .iter()
        .find_map(|role| id.strip_suffix(role))
        .unwrap_or(id);
    (own, own.split_once(SUBAGENT_ROLE).map(|(root, _)| root))
}

/// Where Reasonix's payload, the module doc's `Payload`, names its event and session.
const ENVELOPE: Envelope = Envelope {
    event_field: "event",
    session_field: SessionField {
        within: None,
        field: "sessionId",
    },
};

/// Decode one Reasonix hook payload (already identified by
/// `_pixtuoid_source == "reasonix"`); an unregistered event has no arm.
///
/// The activity arms prepend a registration, an [`AgentEvent::Identity`] (#221)
/// or a subagent's parented `SessionStart`, because Reasonix is HOOK-ONLY: it is
/// the one claim on a session first seen mid-turn short of the next
/// `UserPromptSubmit`.
///
/// # Errors
///
/// If the payload lacks a non-empty `cwd` or `sessionId`.
pub(crate) fn decode_rx_hook_payload(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    let (obj, event) = (hook.obj, hook.event);
    // An empty cwd would mint a phantom agent that nothing else coalesces with.
    let cwd = required_or_err(SOURCE_NAME, Some(event), "cwd", |k| non_empty(obj, k))?;
    let key = hook.session()?;
    let (key, parent) = session_of(key);
    let agent_id = AgentId::from_parts(SOURCE_NAME, key);
    let parent_id = parent.map(|p| AgentId::from_parts(SOURCE_NAME, p));
    let start = || AgentEvent::SessionStart {
        agent_id,
        source: SOURCE_NAME.to_string(),
        session_id: key.to_string(),
        cwd: cwd.into(),
        parent_id,
    };
    let identity = || AgentEvent::identity(agent_id, SOURCE_NAME, key, Some(cwd.into()));
    // A subagent fires no start of its own (`reasonix/fixtures/subagent-hermetic`),
    // so each of its events carries the link to its parent.
    let register = || match parent_id {
        Some(_) => start(),
        None => identity(),
    };

    Ok(Some(match event {
        // The `UserPromptSubmit` duplicate re-registers a swept session on its
        // next prompt. The focus pid rides an `Identity`, so a session that only
        // talks still names it.
        "SessionStart" | "UserPromptSubmit" => vec![start(), identity()],
        "PreToolUse" => {
            let tool = required(SOURCE_NAME, event, "toolName", |k| obj.get(k)?.as_str())
                .unwrap_or_default();
            vec![
                register(),
                AgentEvent::ToolUseStart {
                    agent_id,
                    tool_use_id: None,
                    detail: Some(rx_tool_detail(tool, obj.get("toolArgs"))),
                    copy_id: None,
                },
            ]
        }
        "PostToolUse" => {
            let mut events = vec![register()];
            // It names its call's tool, on a failure too
            // (`internal/ext/hook/runner.go:175-205` @ v2.61.0), and a
            // dispatch's return is its child's end: re-stating the Task makes
            // this End close one, whatever the parent started since.
            let tool = required(SOURCE_NAME, event, "toolName", |k| obj.get(k)?.as_str());
            if tool.is_some_and(|t| SUBAGENT_TOOLS.contains(&t) || SKILL_RUNNERS.contains(&t)) {
                events.push(AgentEvent::ToolUseStart {
                    agent_id,
                    tool_use_id: None,
                    detail: Some(ToolDetail::Task),
                    copy_id: None,
                });
            }
            events.push(AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id: None,
            });
            events
        }
        // Identity-less: an end alone registers nothing; the next
        // `UserPromptSubmit` does.
        "Stop" => vec![AgentEvent::turn_end(agent_id)],
        "Notification" => {
            // Every producer waits on the user: the approval gate, a question,
            // Auto Guard (`internal/session/control/approval_orchestration.go:328`,
            // `:640`, `recovery.go:355` @ v2.61.0).
            let msg = obj.get("message").and_then(|s| s.as_str());
            vec![
                register(),
                AgentEvent::user_action_request(
                    agent_id,
                    msg.map(|m| ellipsize(m, MAX_DECODED_FIELD_CHARS)),
                    RequestKeys::default(),
                ),
            ]
        }
        // The STRUCTURED approval gate: it names the tool + subject and precedes
        // the `Notification` for the same approval
        // (`reasonix/fixtures/permission-hermetic`) — both →
        // RequiresAction is idempotent (the gated tool's PostToolUse/Stop resolves it).
        "PermissionRequest" => {
            let tool = required(SOURCE_NAME, event, "toolName", |k| non_empty(obj, k));
            let subject = non_empty(obj, "subject");
            // Pre-cap each component before concatenating so an oversized
            // `subject` can't force a large intermediate allocation; the outer
            // `ellipsize` stays the authoritative cap.
            let reason = match (tool, subject) {
                (Some(t), Some(s)) => format!(
                    "approval: {} {}",
                    ellipsize(t, MAX_DECODED_FIELD_CHARS),
                    ellipsize(s, MAX_DECODED_FIELD_CHARS),
                ),
                (Some(t), None) => format!("approval: {}", ellipsize(t, MAX_DECODED_FIELD_CHARS)),
                (None, _) => "approval required".to_string(),
            };
            vec![
                register(),
                AgentEvent::user_action_request(
                    agent_id,
                    Some(ellipsize(&reason, MAX_DECODED_FIELD_CHARS)),
                    RequestKeys::default(),
                ),
            ]
        }
        "SessionEnd" => vec![AgentEvent::SessionEnd {
            agent_id,
            as_child: parent_id.is_some(),
        }],
        _ => return Ok(None),
    }))
}

/// Reasonix-side tool detail: the dispatch family is name-keyed because Reasonix
/// args carry no `subagent_type` for the shared semantic detection to see.
fn rx_tool_detail(tool: &str, args: Option<&Value>) -> ToolDetail {
    if SUBAGENT_TOOLS.contains(&tool) {
        return ToolDetail::Task;
    }
    generic_keyed_detail(SOURCE_NAME, tool, args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::decoder::{DecodeError, test_decode};
    use serde_json::json;

    fn decode_all(v: Value) -> Vec<AgentEvent> {
        test_decode(SOURCE_NAME, &v).expect("decodes")
    }

    fn decode(v: Value) -> AgentEvent {
        decode_all(v).pop().expect("at least one event")
    }

    /// An absent `sessionId` is a breadcrumbed decode error: an upstream RENAME
    /// looks identical to a build that omits it.
    #[test]
    fn a_missing_session_id_breadcrumbs_and_is_malformed() {
        let payload = json!({"event": "SessionStart", "cwd": "/repo"});
        let logs = crate::test_capture::capture_logs(|| {
            assert!(test_decode(SOURCE_NAME, &payload).is_err());
        });
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &[("field", "sessionId")]
            ),
            "an absent sessionId must breadcrumb; got {logs:?}"
        );

        let with_id = json!({"event": "SessionStart", "cwd": "/repo", "sessionId": "s1"});
        let quiet = crate::test_capture::capture_logs(|| {
            test_decode(SOURCE_NAME, &with_id).expect("decodes");
        });
        assert!(
            !quiet.contains(crate::source::drift::TARGET),
            "a present sessionId must stay quiet; got {quiet:?}"
        );
    }

    #[test]
    fn two_sessions_in_one_workspace_stay_two_agents() {
        let ev = |sid: &str| {
            test_decode(
                SOURCE_NAME,
                &json!({
                    "event": "SessionStart", "cwd": "/repo", "sessionId": sid
                }),
            )
            .expect("decodes")
            .remove(0)
        };
        let (a, b) = (ev("s-1"), ev("s-2"));
        assert_ne!(a.agent_id(), b.agent_id(), "one project, two sessions");
        assert_eq!(a.agent_id(), AgentId::from_parts(SOURCE_NAME, "s-1"));
    }

    #[test]
    fn a_start_and_a_prompt_register_their_session_and_trail_the_pid_carrier() {
        for event in ["SessionStart", "UserPromptSubmit"] {
            let cwd = "/Users/dev/zirs";
            let evs = decode_all(json!({"event": event, "sessionId": "s", "cwd": cwd}));
            let agent_id = AgentId::from_parts(SOURCE_NAME, "s");
            let start = AgentEvent::SessionStart {
                agent_id,
                source: SOURCE_NAME.to_string(),
                session_id: "s".to_string(),
                cwd: cwd.into(),
                parent_id: None,
            };
            let identity = AgentEvent::identity(agent_id, SOURCE_NAME, "s", Some(cwd.into()));
            assert_eq!(evs, [start, identity], "{event}");
        }
    }

    #[test]
    fn tool_target_uses_reasonix_arg_vocabulary() {
        let bash = decode(json!({
            "event": "PreToolUse", "sessionId": "s", "cwd": "/r",
            "toolName": "bash", "toolArgs": {"command": "go test ./..."}
        }));
        assert!(
            matches!(bash, AgentEvent::ToolUseStart { detail: Some(d), .. }
            if d.display() == "bash: go test ./...")
        );
        let grep = decode(json!({
            "event": "PreToolUse", "sessionId": "s", "cwd": "/r",
            "toolName": "grep", "toolArgs": {"pattern": "TODO", "path": "src"}
        }));
        assert!(
            matches!(grep, AgentEvent::ToolUseStart { detail: Some(d), .. }
            if d.display() == "grep: TODO")
        );
    }

    #[test]
    fn subagent_dispatch_family_maps_to_task() {
        for tool in [
            "spawn_agents",
            "explore",
            "locate",
            "research",
            "review",
            "security_review",
        ] {
            let ev = decode(json!({
                "event": "PreToolUse", "sessionId": "s", "cwd": "/r",
                "toolName": tool, "toolArgs": {"prompt": "do a thing"}
            }));
            assert!(
                matches!(&ev, AgentEvent::ToolUseStart { detail: Some(d), .. } if d.is_task()),
                "{tool} must map to ToolDetail::Task"
            );
        }
        for tool in SKILL_RUNNERS {
            let ev = decode(json!({
                "event": "PreToolUse", "sessionId": "s", "cwd": "/r",
                "toolName": tool, "toolArgs": {"name": "lint"}
            }));
            assert!(
                matches!(&ev, AgentEvent::ToolUseStart { detail: Some(d), .. } if !d.is_task()),
                "{tool} must not map to ToolDetail::Task"
            );
        }
    }

    #[test]
    fn a_post_tool_use_without_its_tool_name_breadcrumbs() {
        let post = |v: Value| crate::test_capture::capture_logs(|| drop(decode_all(v)));
        let bare = post(json!({"event": "PostToolUse", "sessionId": "s", "cwd": "/r"}));
        assert!(
            crate::source::drift::breadcrumbed(
                &bare,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &[("field", "toolName")]
            ),
            "{bare:?}"
        );
        let named = post(
            json!({"event": "PostToolUse", "sessionId": "s", "cwd": "/r", "toolName": "bash"}),
        );
        assert!(!named.contains(crate::source::drift::TARGET), "{named:?}");
    }

    #[test]
    fn a_dispatch_calls_return_restates_its_task_before_the_end() {
        let post = |tool| {
            decode_all(
                json!({"event": "PostToolUse", "sessionId": "s", "cwd": "/r", "toolName": tool}),
            )
        };
        for tool in ["explore", "spawn_agents", "run_skill", "read_only_skill"] {
            assert!(
                matches!(
                    post(tool).as_slice(),
                    [
                        _,
                        AgentEvent::ToolUseStart { tool_use_id: None, detail: Some(d), .. },
                        AgentEvent::ToolUseEnd { tool_use_id: None, .. },
                    ] if d.is_task()
                ),
                "{tool}: {:?}",
                post(tool)
            );
        }
        assert!(
            matches!(
                post("read_file").as_slice(),
                [_, AgentEvent::ToolUseEnd { .. }]
            ),
            "{:?}",
            post("read_file")
        );
    }

    #[test]
    fn permission_request_maps_to_user_action_request_with_tool_and_subject() {
        let ev = decode(json!({
            "event": "PermissionRequest",
            "sessionId": "s", "cwd": "/r",
            "toolName": "bash",
            "subject": "rm -rf ./build",
            "toolArgs": {"command": "rm -rf ./build"}
        }));
        assert!(matches!(ev, AgentEvent::UserActionRequest { reason, .. }
            if reason.as_deref() == Some("approval: bash rm -rf ./build")));
    }

    #[test]
    fn permission_request_without_subject_uses_tool_only() {
        let ev = decode(json!({
            "event": "PermissionRequest", "sessionId": "s", "cwd": "/r", "toolName": "write_file"
        }));
        assert!(matches!(ev, AgentEvent::UserActionRequest { reason, .. }
            if reason.as_deref() == Some("approval: write_file")));
    }

    #[test]
    fn permission_request_without_tool_falls_back() {
        let ev = decode(json!({"event": "PermissionRequest", "sessionId": "s", "cwd": "/r"}));
        assert!(matches!(ev, AgentEvent::UserActionRequest { reason, .. }
            if reason.as_deref() == Some("approval required")));
    }

    #[test]
    fn permission_request_reason_is_capped_at_the_decode_boundary() {
        let long = "é".repeat(MAX_DECODED_FIELD_CHARS * 10);
        let ev = decode(json!({
            "event": "PermissionRequest", "sessionId": "s", "cwd": "/r",
            "toolName": "bash", "subject": long
        }));
        match &ev {
            AgentEvent::UserActionRequest { reason, .. } => {
                let reason = reason.as_deref().expect("a reason");
                assert_eq!(reason.chars().count(), MAX_DECODED_FIELD_CHARS + 1);
                assert!(reason.ends_with('…'));
            }
            other => panic!("expected UserActionRequest, got {other:?}"),
        }
    }

    #[test]
    fn one_session_is_one_agent() {
        let events = [
            json!({"event": "SessionStart", "sessionId": "s", "cwd": "/Users/dev/p"}),
            json!({"event": "UserPromptSubmit", "sessionId": "s", "cwd": "/Users/dev/p"}),
            json!({"event": "PreToolUse", "sessionId": "s", "cwd": "/Users/dev/p", "toolName": "bash",
                   "toolArgs": {"command": "ls"}}),
            json!({"event": "PostToolUse", "sessionId": "s", "cwd": "/Users/dev/p", "toolName": "bash"}),
            json!({"event": "PermissionRequest", "sessionId": "s", "cwd": "/Users/dev/p", "toolName": "bash", "subject": "ls"}),
            json!({"event": "Notification", "sessionId": "s", "cwd": "/Users/dev/p", "message": "approval needed: bash ls"}),
            json!({"event": "Stop", "sessionId": "s", "cwd": "/Users/dev/p"}),
            json!({"event": "SessionEnd", "sessionId": "s", "cwd": "/Users/dev/p"}),
        ];
        let ids: std::collections::BTreeSet<_> = events
            .iter()
            .flat_map(|v| test_decode(SOURCE_NAME, v).unwrap())
            .map(|e| e.agent_id())
            .collect();
        assert_eq!(ids.len(), 1, "all events must coalesce to one AgentId");
    }

    #[test]
    fn empty_or_missing_cwd_is_malformed() {
        let event = "Stop";
        for payload in [
            json!({"event": event, "sessionId": "s", "cwd": ""}),
            json!({"event": event}),
        ] {
            let err = test_decode(SOURCE_NAME, &payload).err();
            assert!(
                matches!(
                    &err,
                    Some(DecodeError::Missing { context: Some(c), field: "cwd", .. }) if c == event
                ),
                "{payload}: {err:?}"
            );
        }
    }

    #[test]
    fn unknown_event_bails_loudly() {
        for ev in ["PostLLMCall", "PreCompact", "PostToolUseFailure", "Bogus"] {
            assert!(
                test_decode(
                    SOURCE_NAME,
                    &json!({"event": ev, "sessionId": "s", "cwd": "/r"})
                )
                .is_err(),
                "{ev} must bail (not registered, must not decode silently)"
            );
        }
    }

    #[test]
    fn notification_without_message_carries_no_reason() {
        let ev = decode(json!({"event": "Notification", "sessionId": "s", "cwd": "/r"}));
        assert!(matches!(
            ev,
            AgentEvent::UserActionRequest { reason: None, .. }
        ));
    }

    #[test]
    fn pre_tool_use_without_tool_name_displays_question_mark() {
        let ev = decode(json!({"event": "PreToolUse", "sessionId": "s", "cwd": "/r"}));
        assert!(
            matches!(ev, AgentEvent::ToolUseStart { detail: Some(d), .. }
            if d.display() == "?")
        );
    }

    #[test]
    fn tool_args_spoofed_subagent_type_does_not_make_task() {
        let ev = decode(json!({
            "event": "PreToolUse", "sessionId": "s", "cwd": "/r",
            "toolName": "read_file",
            "toolArgs": {"path": "x.go", "subagent_type": null}
        }));
        assert!(
            matches!(&ev, AgentEvent::ToolUseStart { detail: Some(d), .. } if !d.is_task()),
            "spoofed subagent_type must stay Generic"
        );
    }

    #[test]
    fn a_subagents_events_register_it_under_its_parent() {
        let child = AgentId::from_parts(SOURCE_NAME, "p:subagent:call_1");
        let evs = decode_all(json!({
            "event": "PreToolUse", "cwd": "/r", "sessionId": "p:subagent:call_1",
            "toolName": "read_file", "toolArgs": {"path": "NOTE.txt"}
        }));
        assert!(
            evs.iter().any(
                |e| matches!(e, AgentEvent::SessionStart { agent_id, parent_id, .. }
                if *agent_id == child && *parent_id == Some(AgentId::from_parts(SOURCE_NAME, "p")))
            ),
            "{evs:?}"
        );
        assert!(
            evs.iter().any(
                |e| matches!(e, AgentEvent::ToolUseStart { agent_id, .. } if *agent_id == child)
            ),
            "{evs:?}"
        );
    }

    #[test]
    fn a_planner_or_guardian_is_its_parents_own_turn() {
        for role in ["planner", "guardian"] {
            let evs = decode_all(json!({
                "event": "PreToolUse", "cwd": "/r", "sessionId": format!("p:{role}"),
                "toolName": "read_file", "toolArgs": {"path": "NOTE.txt"}
            }));
            assert!(
                evs.iter()
                    .all(|e| e.agent_id() == AgentId::from_parts(SOURCE_NAME, "p")),
                "{role}: {evs:?}"
            );
        }
    }
}
