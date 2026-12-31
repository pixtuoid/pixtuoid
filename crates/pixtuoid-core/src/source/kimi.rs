//! Kimi Code CLI (`kimi`, MoonshotAI) source — HOOK-ONLY (no transcript watcher).
//!
//! Session transcripts DO exist (`<KIMI_CODE_HOME>/sessions/<workDirKey>/
//! <sessionId>/agents/main/wire.jsonl`, default home `~/.kimi-code`:
//! <https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.12.0/docs/en/guides/sessions.md?plain=1#L7-L21>)
//! but the wire format is EXPLICITLY unstable: a `WIRE_PROTOCOL_VERSION` in a first-line
//! `metadata` record from a `wire/migration/` module
//! (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.12.0/packages/agent-core-v2/src/wire/record.ts#L7-L11>,
//! `#L66-L73`, `#L86-L93`), docs saying *"do not manually edit files inside
//! `sessions/`"*
//! (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.12.0/docs/en/guides/sessions.md?plain=1#L7-L28>),
//! and undocumented version-specific op `type` strings. So pixtuoid does NOT
//! tail it. The seam is **hooks** (`<KIMI_CODE_HOME>/config.toml` `[[hooks]]`:
//! <https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.12.0/docs/en/customization/hooks.md?plain=1#L42>), whose payload is
//! CLAUDE-CODE-SHAPED: snake_case
//! `hook_event_name`/`session_id`/`cwd`/`tool_name`/`tool_input` with PascalCase
//! event VALUES — **except the per-call id, which Kimi spells `tool_call_id`**
//! (capture-verified: `kimi/fixtures/tool-run-hermetic` never carries `tool_use_id`). That
//! is a registry row, `ToolIdKey::ToolCall`, and NOT a reason to re-implement the
//! tool arms here: the name is the whole difference, and a copy of those arms
//! would silently stop tracking whatever they learn next.
//!
//! So every CC-shaped event rides the SHARED arms
//! (`decoder::decode_hook_payload`); `decode_kimi_hook_custom` renames the turn
//! events Kimi names unlike CC, and decodes a subagent's end and
//! `PermissionResult`, which no shared arm reads.
//!
//! **Subagents**: an event an agent fires names it in `agent_id` beside the
//! session's `session_id`, the session's own agent too
//! (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.12.0/docs/en/customization/hooks.md?plain=1#L84>),
//! so each subagent is a session of its own (`kimi/fixtures/subagent-hermetic`).
//! `SubagentStart` and `SubagentStop` stay unregistered: they name no `agent_id`
//! (the same line).

use crate::source::decoder::{
    DecodeResult as Result, Hook, SUBAGENT_ID, TargetKey, Tools, approved, hook_identity,
    hook_tool_id_key, non_empty, required, required_or_err, shared_hook_arms, subagent_fired,
};

use crate::AgentId;
use crate::source::registry::{
    ChildEndInference, Corroboration, FocusChannel, HookDecoding, SourceCaps, SourceDescriptor,
    SourceKind, ToolIdKey,
};
use crate::source::{AgentEvent, registry};

/// The Kimi CLI source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "kimi";

/// <https://github.com/MoonshotAI/kimi-code/blob/%40moonshot-ai/kimi-code%402.12.0/docs/en/reference/tools.md>.
const TOOLS: Tools = Tools {
    // The call awaits its answer, and no approval precedes it
    // (`packages/agent-core-v2/src/features/interaction/tools/ask-user-question/askUserQuestionTool.ts:162`,
    // `packages/agent-core-v2/src/agent/permissionPolicy/policies/default-tool-approve.ts:22`).
    // `ExitPlanMode` asks through an approval, a `PermissionRequest`
    // (`packages/agent-core-v2/src/features/plan/exitPlanModeReview.ts:32`), all at
    // `@moonshot-ai/kimi-code@2.12.0`.
    asking: &["AskUserQuestion"],
    dispatch: &["Agent", "AgentSwarm"],
    edit: &["Edit", "Write"],
    read: &["Read"],
    search: &["Glob", "Grep"],
    shell: &["Bash"],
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
    display_name: "Kimi Code CLI",
    label_prefix: "km",
    verified_version: "2.12.0",
    version_probe: Some(&["kimi", "--version"]),
    home_env: None,
    kind: SourceKind::Agent {
        transcript: None,
        hook: Some(HookDecoding::Shared {
            // The ONE source that does not spell the per-call id `tool_use_id`.
            tool_id_key: ToolIdKey::ToolCall,
            extend: decode_kimi_hook_custom,
            cross_fired: None,
        }),
        caps: SourceCaps {
            // `SessionEnd` fires as the TUI exits (`kimi/fixtures/cancel-hermetic`)
            // but never under `-p` (`tool-run-hermetic`); either exit, and a kill,
            // ends through `hook::HookPidWatch` on the pid it arms on sight.
            exits_can_go_unseen: false,
            // `TurnStarted` fires "when a new turn begins"
            // (https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.12.0/docs/en/customization/hooks.md?plain=1#L136).
            re_registers_each_turn: true,
            delegations_are_hook_silent: false,
            // A hook that blocks a subagent's stop starts it a further turn, which
            // can follow its dispatch's end (`kimi/fixtures/subagent-stop-hook-hermetic`).
            child_end_inference: ChildEndInference::None,
            brackets_turns: false,
            asking_calls_run_alone: false,
        },
        tools: &TOOLS,
        // kimi-code 2.12.0 spawns every hook with `shell: true`, which Node runs as
        // `/bin/sh -c` on Unix and `%ComSpec%` on Windows
        // (`packages/agent-core-v2/src/features/externalHooks/internal/runHook.ts:54-55`,
        // https://nodejs.org/docs/v26.14.0/api/child_process.html#child_processspawncommand-args-options):
        // re-check both if either changes.
        focus: FocusChannel::ShimStamp(Corroboration::OnceViaShell),
    },
    #[cfg(feature = "native")]
    native: crate::source::registry::Native::NONE,
};

/// The `agent_id` of the session's own agent
/// (`packages/agent-core-v2/src/session/agentLifecycle/agentLifecycle.ts:15` at
/// `@moonshot-ai/kimi-code@2.12.0`).
const MAIN_AGENT: &str = "main";

/// Kimi's events as the shared arms read them, a subagent's under a session of
/// its own and a turn's under CC's names, except a subagent's turn end, which
/// ends it, and `PermissionResult`, which they don't read.
pub(crate) fn decode_kimi_hook_custom(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    // Read under the event's own name, so a missing id breadcrumbs as sent.
    let session = hook.session()?;
    // Two sessions can each run an `agent-0`
    // (`packages/agent-core-v2/src/session/agentLifecycle/agentLifecycleService.ts:76`,
    // `:186-200` at `@moonshot-ai/kimi-code@2.12.0`).
    let child_session = |agent: &str| format!("{session}/{agent}");
    let child = non_empty(hook.obj, SUBAGENT_ID).filter(|agent| *agent != MAIN_AGENT);
    let root = AgentId::from_parts(SOURCE_NAME, session);
    let agent_id = child.map_or(root, |c| {
        AgentId::from_parts(SOURCE_NAME, &child_session(c))
    });
    let (event, is_turn_edge) = match hook.event {
        "PermissionResult" => return approval(hook, agent_id).map(Some),
        "TurnStarted" => ("UserPromptSubmit", true),
        // A cancelled turn fires `Interrupt` and a failed one `StopFailure` in place
        // of `Stop`
        // (`packages/agent-core-v2/src/features/externalHooks/agent/agentExternalHooksService.ts:684-690`
        // at `@moonshot-ai/kimi-code@2.12.0`; `kimi/fixtures/model-error-hermetic`).
        "Stop" | "StopFailure" | "Interrupt" => {
            // A subagent leaves with its turn. A hook that blocks its `Stop`
            // "starts a new continuation turn"
            // (https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.12.0/docs/en/customization/hooks.md?plain=1#L135),
            // whose `TurnStarted` brings it back
            // (`kimi/fixtures/subagent-stop-hook-hermetic`).
            if child.is_some() {
                return Ok(Some(vec![AgentEvent::SessionEnd {
                    agent_id,
                    as_child: true,
                }]));
            }
            ("Stop", true)
        }
        event => (event, false),
    };
    let shared = Hook { event, ..*hook };
    if child.is_some() {
        let evs = subagent_fired(&shared, child_session)?;
        // Kimi names the session on every event, so a child first heard mid-turn
        // links too. None names the agent that dispatched it, so a nested one (a
        // custom agent's `subagents` allowlist) links to the root as well. Last,
        // once that event has registered it: a sweep between the two drops a link
        // whose child and parent both hold no slot.
        let link = AgentEvent::ParentLink {
            agent_id,
            parent_id: root,
        };
        return Ok(evs.map(|evs| evs.into_iter().chain([link]).collect()));
    }
    // The shared arms of a turn's edges carry no `Identity`, which alone stamps the
    // pid a click focuses and registers a session first heard at a turn's end.
    let identity = is_turn_edge.then(|| hook_identity(root, SOURCE_NAME, session, hook.obj));
    let evs = shared_hook_arms(&shared, registry::descriptor_for(SOURCE_NAME))?;
    Ok(evs.map(|evs| identity.into_iter().chain(evs).collect()))
}

/// The answer to a `PermissionRequest`, which an approved call runs on past.
/// Any other decision ends the call
/// (`packages/agent-core-v2/src/agent/toolApproval/toolApprovalService.ts:246-250`
/// at `@moonshot-ai/kimi-code@2.12.0`), whose own end answers the wait.
fn approval(hook: &Hook<'_>, agent_id: AgentId) -> Result<Vec<AgentEvent>> {
    let field = |k| non_empty(hook.obj, k);
    if required(SOURCE_NAME, hook.event, "decision", field) != Some("approved") {
        return Ok(Vec::new());
    }
    let id_key = hook_tool_id_key(registry::descriptor_for(SOURCE_NAME));
    let call = required_or_err(SOURCE_NAME, Some(hook.event), id_key, field)?.to_owned();
    Ok(Vec::from_iter(approved(
        SOURCE_NAME,
        agent_id,
        field("tool_name"),
        call,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Resolution;
    use crate::source::decoder::test_decode;
    use serde_json::json;

    /// One payload of `agent`'s, or one naming no agent, through the real entry.
    fn decode(event: &str, agent: Option<&str>) -> Vec<AgentEvent> {
        let mut v = json!({
            "hook_event_name": event,
            "session_id": "s",
            "cwd": "/repo",
            "_pixtuoid_source": SOURCE_NAME,
        });
        if let Some(agent) = agent {
            v[SUBAGENT_ID] = agent.into();
        }
        crate::source::decoder::decode_hook_payload(v).expect("decodes")
    }

    #[test]
    fn a_turn_starts_and_ends_as_its_shared_arms_do() {
        for (kimis, shared, agent) in [
            ("TurnStarted", "UserPromptSubmit", MAIN_AGENT),
            ("TurnStarted", "UserPromptSubmit", "agent-0"),
            ("StopFailure", "Stop", MAIN_AGENT),
            ("Interrupt", "Stop", MAIN_AGENT),
        ] {
            let but_identity = |event| {
                let mut evs = decode(event, Some(agent));
                evs.retain(|e| !matches!(e, AgentEvent::Identity { .. }));
                evs
            };
            assert_eq!(
                but_identity(kimis),
                but_identity(shared),
                "{agent}: {kimis}"
            );
        }
    }

    #[test]
    fn a_subagents_turn_end_ends_it_as_a_child() {
        for event in ["Stop", "StopFailure", "Interrupt"] {
            let end = AgentEvent::SessionEnd {
                agent_id: AgentId::from_parts(SOURCE_NAME, "s/agent-0"),
                as_child: true,
            };
            assert_eq!(decode(event, Some("agent-0")), [end], "{event}");
        }
    }

    #[test]
    fn the_main_agent_is_the_session_itself() {
        for event in ["TurnStarted", "PreToolUse", "Stop"] {
            assert_eq!(
                decode(event, Some(MAIN_AGENT)),
                decode(event, None),
                "{event}"
            );
        }
    }

    #[test]
    fn the_main_agents_turn_edges_alone_carry_an_identity() {
        let identified = |event, agent| {
            (decode(event, agent).iter()).any(|e| matches!(e, AgentEvent::Identity { .. }))
        };
        for event in ["TurnStarted", "Stop", "StopFailure", "Interrupt"] {
            assert!(identified(event, Some(MAIN_AGENT)), "{event}");
            assert!(!identified(event, Some("agent-0")), "{event}");
        }
    }

    /// Any other decision ends the call, whose own failure ends the wait.
    #[test]
    fn an_approval_alone_answers_its_calls_wait() {
        for decision in ["approved", "rejected", "cancelled", "error"] {
            for (agent, session) in [(MAIN_AGENT, "s"), ("agent-0", "s/agent-0")] {
                let evs = crate::source::decoder::decode_hook_payload(json!({
                    "hook_event_name": "PermissionResult",
                    "session_id": "s",
                    "agent_id": agent,
                    "cwd": "/repo",
                    "tool_name": "Bash",
                    "tool_call_id": "call_1",
                    "decision": decision,
                    "_pixtuoid_source": SOURCE_NAME,
                }))
                .expect("decodes");
                let answer = AgentEvent::UserActionResolved {
                    agent_id: AgentId::from_parts(SOURCE_NAME, session),
                    by: Resolution::Approved("call_1".into()),
                };
                let want = (decision == "approved").then_some(answer);
                assert_eq!(evs, Vec::from_iter(want), "{agent}: {decision}");
            }
        }
    }

    /// The hook plane's `session_id` chokepoint: its drift breadcrumb too.
    #[test]
    fn a_claimed_event_without_session_id_errs_and_breadcrumbs() {
        use crate::source::drift::{DriftKind, breadcrumbed};
        for ev in ["TurnStarted", "Stop", "StopFailure", "Interrupt"] {
            for payload in [
                json!({ "hook_event_name": ev, "cwd": "/repo" }),
                json!({ "hook_event_name": ev, "session_id": "" }),
            ] {
                let logs = crate::test_capture::capture_logs(|| {
                    assert!(test_decode(SOURCE_NAME, &payload).is_err(), "{payload}");
                });
                let fields = [("event", ev), ("field", "session_id")];
                assert!(
                    breadcrumbed(&logs, SOURCE_NAME, DriftKind::MissingField, &fields),
                    "{fields:?} in\n{logs}"
                );
            }
        }
    }

    /// The negative control for kimi's `ToolIdKey::ToolCall` registry row: the CC
    /// name kimi never sends must NOT be read, or the row would be decorative.
    #[test]
    fn the_cc_spelling_is_not_read_for_kimi() {
        let evs = crate::source::decoder::decode_hook_payload(json!({
            "hook_event_name": "PreToolUse",
            "session_id": "session_abc",
            "cwd": "/w",
            "tool_name": "Read",
            "tool_use_id": "call_1",
            "_pixtuoid_source": SOURCE_NAME,
        }))
        .expect("decodes");
        assert!(
            evs.iter().any(|e| matches!(
                e,
                AgentEvent::ToolUseStart {
                    tool_use_id: None,
                    ..
                }
            )),
            "kimi must ignore tool_use_id, got {evs:?}"
        );
    }
}
