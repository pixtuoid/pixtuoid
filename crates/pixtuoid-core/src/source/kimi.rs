//! Kimi Code CLI (`kimi`, MoonshotAI) source — HOOK-ONLY (no transcript watcher).
//!
//! Session transcripts DO exist (`<KIMI_CODE_HOME>/sessions/<workDirKey>/
//! <sessionId>/agents/main/wire.jsonl`, default home `~/.kimi-code`:
//! <https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.8.1/docs/en/guides/sessions.md?plain=1#L7-L21>)
//! but the wire format is EXPLICITLY unstable: a `WIRE_PROTOCOL_VERSION` in a first-line
//! `metadata` record from a `wire/migration/` module
//! (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.8.1/packages/agent-core-v2/src/wire/record.ts#L6-L10>,
//! `#L60-L67`, `#L80-L87`), docs saying *"do not manually edit files inside
//! `sessions/`"*
//! (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.8.1/docs/en/guides/sessions.md?plain=1#L7-L28>),
//! and undocumented version-specific op `type` strings. So pixtuoid does NOT
//! tail it. The seam is **hooks** (`<KIMI_CODE_HOME>/config.toml` `[[hooks]]`:
//! <https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.8.1/docs/en/customization/hooks.md?plain=1#L42>), whose payload is
//! CLAUDE-CODE-SHAPED: snake_case
//! `hook_event_name`/`session_id`/`cwd`/`tool_name`/`tool_input` with PascalCase
//! event VALUES — **except the per-call id, which Kimi spells `tool_call_id`**
//! (capture-verified: `kimi/fixtures/tool-run-hermetic` never carries `tool_use_id`). That
//! is a registry row, `ToolIdKey::ToolCall`, and NOT a reason to re-implement the
//! tool arms here: the name is the whole difference, and a copy of those arms
//! would silently stop tracking whatever they learn next.
//!
//! So every CC-shaped event rides the SHARED arms
//! (`decoder::decode_hook_payload`), keyed on `session_id`;
//! `decode_kimi_hook_custom` claims only what Kimi needs read unlike CC and
//! DECLINES (`Ok(None)`) for everything else.
//!
//! **Subagents** (Kimi's "agent swarm") are deliberately NOT modeled: the
//! `SubagentStart`/`SubagentStop` payload shape is uncaptured, so sessions render
//! FLAT until a byte-real capture can add nesting.

use crate::source::decoder::{
    DecodeResult as Result, Hook, TargetKey, Tools, approved, hook_identity, non_empty,
    refuse_unknown_event, required, required_or_err, shared_hook_arms,
};

use crate::AgentId;
use crate::source::registry::{
    ChildEndInference, Corroboration, FocusChannel, HookDecoding, SourceCaps, SourceDescriptor,
    SourceKind, ToolIdKey,
};
use crate::source::{AgentEvent, registry};

/// The Kimi CLI source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "kimi";

/// <https://github.com/MoonshotAI/kimi-code/blob/%40moonshot-ai/kimi-code%402.10.1/docs/en/reference/tools.md>.
const TOOLS: Tools = Tools {
    // The call awaits its answer, and no approval precedes it
    // (`packages/agent-core-v2/src/features/interaction/tools/ask-user-question/askUserQuestionTool.ts:167`,
    // `packages/agent-core-v2/src/agent/permissionPolicy/policies/default-tool-approve.ts:22`).
    // `ExitPlanMode` asks through an approval, a `PermissionRequest`
    // (`packages/agent-core-v2/src/features/plan/exitPlanModeReview.ts:34`), all at
    // `@moonshot-ai/kimi-code@2.10.1`.
    asking: &["AskUserQuestion"],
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
            // A TUI turn's end carries an `Identity` (`decode_kimi_hook_custom`), but
            // `-p` can dispose its agent before `Stop` (`kimi/fixtures/tool-run-hermetic`
            // has none), so a tool-less `-p` turn can re-register nothing.
            re_registers_each_turn: false,
            // Consumed via the `Agent` tool, which `make_tool_detail` mints Task by
            // name. `AgentSwarm`'s `subagent_type` is optional and defaulted only
            // as it runs
            // (https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.8.1/packages/agent-core-v2/src/features/swarm/tools/agent-swarm/agent-swarm.ts#L16-L23),
            // so a swarm call omitting it mints Generic instead; `true` can only
            // over-retain a dead slot.
            delegations_are_hook_silent: true,
            child_end_inference: ChildEndInference::TaskDrain,
            // A subagent's tool hooks carry the session's id alone
            // (kimi-code@2.2.0 `agentExternalHooksService.ts:301-313`).
            child_hooks_unnamed: true,
            brackets_turns: false,
            asking_calls_run_alone: false,
        },
        tools: &TOOLS,
        // kimi-code 2.2.0 spawns every hook with `shell: true`, which Node runs as
        // `/bin/sh -c` on Unix and `%ComSpec%` on Windows
        // (`packages/agent-core-v2/src/features/externalHooks/internal/runHook.ts:66-67`,
        // https://nodejs.org/docs/v26.14.0/api/child_process.html#child_processspawncommand-args-options):
        // re-check both if either changes.
        focus: FocusChannel::ShimStamp(Corroboration::OnceViaShell),
    },
    #[cfg(feature = "native")]
    native: crate::source::registry::Native::NONE,
};

/// Decode the hook events Kimi needs read unlike CC's, and DECLINE
/// (`Ok(None)`) for the rest, so the CC-shaped remainder falls through to
/// `decoder::decode_hook_payload`'s shared arms.
///
/// `Stop`, and `StopFailure` and `Interrupt`, a failed and a cancelled turn
/// end decoded as `Stop` — kimi's only per-turn hooks (`KIMI_EVENTS`), so each
/// claims its session: a chat-only session running before the office, or
/// swept since, registers on its next turn end. Claimed here, not in the
/// shared `Stop` arm, whose CC children an `Identity` would re-create past
/// their cascade.
pub(crate) fn decode_kimi_hook_custom(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    match hook.event {
        // A cancelled turn fires `Interrupt` and a failed one `StopFailure` in place
        // of `Stop`
        // (`packages/agent-core-v2/src/features/externalHooks/agent/agentExternalHooksService.ts:423-429`
        // at `@moonshot-ai/kimi-code@2.8.0`; `kimi/fixtures/model-error-hermetic`).
        "Stop" | "StopFailure" | "Interrupt" => {}
        "PermissionResult" => return approval(hook).map(Some),
        _ => return Ok(None),
    }
    // Read under the event's own name, so a missing id breadcrumbs as sent.
    let session_id = hook.session()?;
    let agent_id = AgentId::from_parts(SOURCE_NAME, session_id);
    let mut evs = vec![hook_identity(agent_id, SOURCE_NAME, session_id, hook.obj)];
    let stop = Hook {
        event: "Stop",
        ..*hook
    };
    let desc = registry::descriptor_for(SOURCE_NAME);
    evs.extend(shared_hook_arms(&stop, desc)?.ok_or_else(|| refuse_unknown_event(&stop))?);
    Ok(Some(evs))
}

/// The answer to a `PermissionRequest`, which an approved call runs on past.
/// Any other decision ends the call
/// (`packages/agent-core-v2/src/agent/toolApproval/toolApprovalService.ts:246-250`
/// at `@moonshot-ai/kimi-code@2.12.0`), whose own end answers the wait.
fn approval(hook: &Hook<'_>) -> Result<Vec<AgentEvent>> {
    let field = |k| non_empty(hook.obj, k);
    if required(SOURCE_NAME, hook.event, "decision", field) != Some("approved") {
        return Ok(Vec::new());
    }
    let id_key = ToolIdKey::ToolCall.wire_name();
    let call = required_or_err(SOURCE_NAME, Some(hook.event), id_key, field)?.to_owned();
    let agent_id = AgentId::from_parts(SOURCE_NAME, hook.session()?);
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
    use crate::source::decoder::{test_decode, test_hook};
    use serde_json::json;

    /// A failed or a cancelled turn's end decodes as `Stop` does.
    #[test]
    fn a_failure_or_cancel_decodes_as_its_shared_arm() {
        for variant in ["StopFailure", "Interrupt"] {
            let decode = |event| {
                crate::source::decoder::decode_hook_payload(json!({
                    "hook_event_name": event,
                    "session_id": "s",
                    "cwd": "/repo",
                    "_pixtuoid_source": SOURCE_NAME,
                }))
                .expect("decodes")
            };
            assert_eq!(decode(variant), decode("Stop"), "{variant}");
        }
    }

    #[test]
    fn unclaimed_events_decline_to_the_shared_arms() {
        // SubagentStart is deliberately UNregistered — included to pin that the
        // custom decoder declines it too.
        for ev in [
            "SessionStart",
            "PreToolUse",
            "PostToolUse",
            "PostToolUseFailure",
            "PermissionRequest",
            "SessionEnd",
            "UserPromptSubmit",
            "SubagentStart",
        ] {
            let v = json!({"hook_event_name": ev, "session_id": "s", "cwd": "/repo"});
            let out = decode_kimi_hook_custom(&test_hook(SOURCE_NAME, &v)).expect("decodes");
            assert!(
                out.is_none(),
                "{ev} must be declined (Ok(None)) by the custom decoder, got {out:?}"
            );
        }
    }

    /// Any other decision ends the call, whose own failure ends the wait.
    #[test]
    fn an_approval_alone_answers_its_calls_wait() {
        for decision in ["approved", "rejected", "cancelled", "error"] {
            let evs = crate::source::decoder::decode_hook_payload(json!({
                "hook_event_name": "PermissionResult",
                "session_id": "s",
                "cwd": "/repo",
                "tool_name": "Bash",
                "tool_call_id": "call_1",
                "decision": decision,
                "_pixtuoid_source": SOURCE_NAME,
            }))
            .expect("decodes");
            let answer = AgentEvent::UserActionResolved {
                agent_id: AgentId::from_parts(SOURCE_NAME, "s"),
                by: Resolution::Approved("call_1".into()),
            };
            let want = (decision == "approved").then_some(answer);
            assert_eq!(evs, Vec::from_iter(want), "{decision}");
        }
    }

    /// The hook plane's `session_id` chokepoint: its drift breadcrumb too.
    #[test]
    fn a_claimed_event_without_session_id_errs_and_breadcrumbs() {
        use crate::source::drift::{DriftKind, breadcrumbed};
        for ev in ["Stop", "StopFailure", "Interrupt"] {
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
