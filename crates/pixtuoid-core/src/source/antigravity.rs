use crate::source::decoder::DecodeResult as Result;
use serde_json::Value;
use std::path::Path;

use crate::AgentId;
use crate::source::decoder::{
    Hook, PathKind, TargetKey, Tools, asked, extract_top_level_cwd, first_target,
    generic_tool_detail, non_empty, required,
};
use crate::source::registry::{
    ChildEndInference, Corroboration, Envelope, FocusChannel, HookDecoding, HookObject,
    SessionField, SourceCaps, SourceDescriptor, SourceKind, Transcript,
};
use crate::source::{AgentEvent, RequestKeys};

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::AntigravitySource;

/// The Antigravity CLI source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "antigravity";

/// <https://antigravity.google/docs/hooks#tool-matchers>.
const TOOLS: Tools = Tools {
    // That page lists `ask_question` but not `ask_permission`, which agy 1.6.6's
    // linux-x64 binary declares (`cortex/tools/ask_permission_tool_converter.go`).
    asking: &["ask_permission", "ask_question"],
    dispatch: &[],
    edit: &["write_file", "edit_file"],
    read: &["read_file"],
    search: &[],
    shell: &["run_command"],
    targets: &[
        TargetKey::Path("Path"),
        TargetKey::Text("CommandLine"),
        TargetKey::Text("query"),
    ],
};

pub(crate) const DESCRIPTOR: SourceDescriptor = SourceDescriptor {
    name: SOURCE_NAME,
    display_name: "Antigravity CLI",
    label_prefix: "ag",
    verified_version: "1.6.7",
    version_probe: Some(&["agy", "--version"]),
    home_env: None,
    kind: SourceKind::Agent {
        transcript: Some(Transcript {
            line_decoder: decode_ag_line,
            id_from_path: ag_id_from_path,
            classifier: classify_path,
            head_filter: None,
            meta_file: None,
            // AG step lines carry no cwd field at all
            // (`antigravity/fixtures/tool-run-hermetic`); the cwd rides the hooks'
            // `workspacePaths`.
            cwd_extractor: extract_top_level_cwd,
            parent_extractor: None,
            #[cfg(feature = "native")]
            native: native::TRANSCRIPT,
        }),
        hook: Some(HookDecoding::ClaimsAll {
            envelope: ENVELOPE,
            decode: decode_ag_hook_payload,
            cross_fired: Some(cross_fired_by_another_app),
        }),
        caps: SourceCaps {
            // agy has no session-end hook (https://antigravity.google/docs/hooks#lifecycle-events-at-a-glance
            // lists none) and the recordings' transcripts no end line
            // (`antigravity/fixtures/tool-run-hermetic`), so an exit rides the shim-stamped pid,
            // which a session no hook stamped lacks.
            exits_can_go_unseen: true,
            // No `AG_EVENTS` hook fires at a prompt, `Stop` carries no `Identity`,
            // and a `USER_INPUT` step or a tool-less `PLANNER_RESPONSE` decodes to
            // nothing: only a tool call brings a swept session back.
            re_registers_each_turn: false,
            delegations_are_hook_silent: false,
            // No step or hook decodes to a dispatch.
            child_end_inference: ChildEndInference::None,
            brackets_turns: false,
            asking_calls_run_alone: false,
        },
        tools: &TOOLS,
        focus: FocusChannel::ShimStamp(Corroboration::Twice),
    },
    #[cfg(feature = "native")]
    native: native::NATIVE,
};

/// The CLI's app data dir, under [`gemini_dir`]: NOT `antigravity`, the App's,
/// which shares the global hooks file but is not this source.
pub const CLI_APP_DATA_DIR: &str = "antigravity-cli";

/// agy's `.gemini` dir, under Go's `os.UserHomeDir` on every platform, and none
/// where that errs, as agy's own is (agy 1.5.7 `fs/local.GeminiDir`,
/// `local.go:23-30,65-71`): its app data dir and its global `config/` both sit here.
#[cfg(feature = "native")]
pub fn gemini_dir() -> Option<std::path::PathBuf> {
    Some(crate::platform::go_user_home_dir()?.join(".gemini"))
}

/// Antigravity-cli writes one conversation's `step_index` stream several times
/// over: `transcript.jsonl` (truncated), `transcript_full.jsonl` (untruncated)
/// and `chunks/<kind>/<n>.jsonl` pieces. Walking each would decode every step
/// once per copy, so only `transcript.jsonl` is watched; the decoder ignores
/// content length, so the others lose nothing.
pub(crate) fn classify_path(path: &Path) -> PathKind {
    if path.file_name().and_then(|s| s.to_str()) == Some(TRANSCRIPT) {
        PathKind::Session
    } else {
        PathKind::Ignored
    }
}

const TRANSCRIPT: &str = "transcript.jsonl";

/// The session id = the conversation's dir, `<app_data_dir>/brain/<conversationId>/
/// .system_generated/logs/` (<https://antigravity.google/docs/hooks#common-input-fields>,
/// `transcriptPath`): the id a hook names as `conversationId`, whichever log
/// file its `transcriptPath` points at.
pub(crate) fn ag_id_from_path(path: &Path) -> String {
    path.ancestors()
        .nth(3)
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string()
}

/// The one tool-call id both transports mint: the step the call runs as, which a
/// hook names as `stepIdx` and the call's result step carries as `step_index`.
fn step_tool_id(step: i64) -> String {
    format!("ag-{step}")
}

/// Decode one Antigravity CLI transcript line into `AgentEvent`s (the step_index / tool_calls JSONL schema).
pub fn decode_ag_line(transcript_path: &str, source: &str, v: Value) -> Vec<AgentEvent> {
    let agent_id = AgentId::from_parts(source, &ag_id_from_path(Path::new(transcript_path)));
    let Some(obj) = v.as_object() else {
        return vec![];
    };

    // A present-but-non-integer OR negative `step_index` must skip the line: a
    // negative would mint an id no result step can end, leaving the slot stuck
    // Running until the reducer's stale-sweep.
    let Some(step_index) = obj
        .get("step_index")
        .and_then(|v| v.as_i64())
        .filter(|&s| s >= 0)
    else {
        return vec![];
    };
    let step_type = obj.get("type").and_then(|s| s.as_str()).unwrap_or("");

    let mut out = Vec::new();

    if step_type == "PLANNER_RESPONSE" {
        out.push(AgentEvent::Reply {
            agent_id,
            reply_id: step_index.to_string(),
        });
        if let Some(Value::Array(tool_calls)) = obj.get("tool_calls") {
            // agy numbers a step's calls in order, each as the next step: two calls
            // at step 1 ran as steps 2 and 3, the hook's `stepIdx` naming each
            // (`antigravity/fixtures/tool-run-hermetic`, where they overlap).
            // Closed, since `..` overflows at the wire's largest index.
            let steps = (step_index.checked_add(1).into_iter()).flat_map(|next| next..=i64::MAX);
            for (step, tc) in steps.zip(tool_calls) {
                let Some(tc_obj) = tc.as_object() else {
                    continue;
                };
                let name = required(SOURCE_NAME, step_type, "name", |k| tc_obj.get(k)?.as_str())
                    .unwrap_or_default();
                let args = tc_obj.get("args");
                out.extend(decode_ag_tool_call(
                    agent_id,
                    name,
                    args,
                    Some(step_tool_id(step)),
                ));
            }
        }
    } else {
        // Step lines have no fetchable schema, so a breadcrumb and the hermetic
        // replay are their currency backstop. A step carrying `tool_calls` under a
        // type that ISN'T `PLANNER_RESPONSE` is the signal that upstream RENAMED
        // that step. Result/input steps carry no `tool_calls`, so this can't
        // false-positive on them.
        if matches!(obj.get("tool_calls"), Some(Value::Array(a)) if !a.is_empty()) {
            crate::source::drift::unknown_event(SOURCE_NAME, step_type);
        }
        if step_type != "USER_INPUT" && step_type != "CONVERSATION_HISTORY" && step_index > 0 {
            out.push(AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id: Some(step_tool_id(step_index)),
            });
        }
    }

    out
}

fn decode_ag_tool_call(
    agent_id: AgentId,
    name: &str,
    args: Option<&Value>,
    tool_use_id: Option<String>,
) -> Vec<AgentEvent> {
    let keys = RequestKeys::ended_by(tool_use_id.as_deref());
    let wait = asked(SOURCE_NAME, agent_id, name, keys, None);
    let target = ag_tool_target(args);
    let mut evs = vec![AgentEvent::ToolUseStart {
        agent_id,
        tool_use_id,
        detail: Some(generic_tool_detail(SOURCE_NAME, name, target)),
        copy_id: None,
    }];
    evs.extend(wait);
    evs
}

/// Where agy's payload names its event and session: `hookEventName` and
/// `conversationId` (<https://antigravity.google/docs/hooks#common-input-fields>), present on
/// every hook pixtuoid registers (`AG_EVENTS`; `antigravity/fixtures/*/hook-payloads.jsonl`).
pub(crate) const ENVELOPE: Envelope = Envelope {
    event_field: "hookEventName",
    session_field: SessionField {
        within: None,
        field: "conversationId",
    },
};

/// Whether another Antigravity app fired the hook: the App and the IDE load installed plugins
/// too (<https://antigravity.google/docs/hooks#where-hooks-are-configured>,
/// <https://antigravity.google/docs/plugins#standalone-ide-plugin-installation>), each naming
/// transcripts under an app data dir of its own
/// (<https://antigravity.google/docs/hooks#common-input-fields>, which lists `hookEventName`
/// for all of them).
fn cross_fired_by_another_app(obj: &HookObject) -> bool {
    non_empty(obj, "transcriptPath").is_some_and(|p| {
        !Path::new(p)
            .components()
            .any(|c| c.as_os_str() == CLI_APP_DATA_DIR)
    })
}

/// Decode one agy hook payload.
///
/// # Errors
///
/// If the payload lacks `conversationId`.
pub(crate) fn decode_ag_hook_payload(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    let (obj, event) = (hook.obj, hook.event);
    let key = hook.session()?;
    let agent_id = AgentId::from_parts(SOURCE_NAME, key);
    // That a conversation with no workspace lists none is inferred from the
    // payload's own `cwd`, which is empty then
    // (<https://antigravity.google/docs/hooks#common-input-fields>).
    let cwd = required(SOURCE_NAME, event, "workspacePaths", |k| {
        let paths = obj.get(k)?.as_array()?;
        paths.first().map_or(Some(""), Value::as_str)
    })
    .unwrap_or("");
    let identity = || {
        AgentEvent::identity(
            agent_id,
            SOURCE_NAME,
            key,
            (!cwd.is_empty()).then(|| cwd.into()),
        )
    };
    let call_id =
        || required(SOURCE_NAME, event, "stepIdx", |k| obj.get(k)?.as_i64()).map(step_tool_id);
    Ok(Some(match event {
        "SessionStart" => vec![AgentEvent::SessionStart {
            agent_id,
            source: SOURCE_NAME.to_string(),
            session_id: key.to_string(),
            cwd: cwd.into(),
            parent_id: None,
        }],
        "PreToolUse" => {
            let tool_use_id = call_id();
            let tool = required(SOURCE_NAME, event, "toolCall", |k| obj.get(k));
            let name = tool
                .and_then(|t| required(SOURCE_NAME, event, "name", |k| t.get(k)?.as_str()))
                .unwrap_or_default();
            let args = tool.and_then(|t| t.get("args"));
            let mut evs = vec![identity()];
            evs.extend(decode_ag_tool_call(agent_id, name, args, tool_use_id));
            evs
        }
        "PostToolUse" => vec![
            identity(),
            AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id: call_id(),
            },
        ],
        // Turn end, as the execution loop terminates (https://antigravity.google/docs/hooks#stop):
        // the session lives on to the next prompt.
        "Stop" => vec![AgentEvent::turn_end(agent_id)],
        _ => return Ok(None),
    }))
}

/// What the first target key present in an Antigravity call's `args` shows
/// ([`TargetKey::shown`]), quote-stripped.
fn ag_tool_target(args: Option<&Value>) -> Option<&str> {
    let (key, raw) = first_target(args?, TOOLS.targets)?;
    let clean = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(raw);
    Some(key.shown(clean))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::decoder::test_decode;

    #[cfg(feature = "native")]
    #[test]
    fn gemini_dir_sits_under_go_s_home_and_never_reads_the_other_variable() {
        let (own, other) = if cfg!(windows) {
            ("USERPROFILE", "HOME")
        } else {
            ("HOME", "USERPROFILE")
        };
        temp_env::with_vars(
            [(own, Some("/home/u")), (other, Some("/elsewhere"))],
            || {
                assert_eq!(
                    gemini_dir(),
                    Some(std::path::PathBuf::from("/home/u").join(".gemini"))
                );
            },
        );
        temp_env::with_vars([(own, None), (other, Some("/elsewhere"))], || {
            assert_eq!(crate::source::resolved_source_root(SOURCE_NAME), None);
        });
    }

    /// A planner step's events behind the reply it names first.
    fn planned(step: Value) -> Vec<AgentEvent> {
        let index = step["step_index"].to_string();
        let mut events = decode_ag_line("/x/t.jsonl", SOURCE_NAME, step);
        assert!(
            matches!(&events[0], AgentEvent::Reply { reply_id, .. } if *reply_id == index),
            "{events:?}"
        );
        events.split_off(1)
    }

    #[test]
    fn a_planner_step_with_no_call_is_a_reply_too() {
        let step = serde_json::json!({ "type": "PLANNER_RESPONSE", "step_index": 3 });
        assert!(planned(step).is_empty());
    }

    #[test]
    fn negative_step_index_is_skipped_not_minted() {
        let v = serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "step_index": -1,
            "tool_calls": [ { "name": "read_file", "args": {} } ],
        });
        let out = decode_ag_line("/x/t.jsonl", SOURCE_NAME, v);
        assert!(
            out.is_empty(),
            "negative step_index must emit nothing: {out:?}"
        );

        let v = serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "step_index": 0,
            "tool_calls": [ { "name": "read_file", "args": {} } ],
        });
        let out = planned(v);
        assert_eq!(out.len(), 1, "step_index 0 still emits: {out:?}");
    }

    #[test]
    fn only_a_result_step_ends_the_call_it_ran() {
        for (ty, idx) in [
            ("USER_INPUT", 3),
            ("CONVERSATION_HISTORY", 2),
            ("EXECUTION_RESULT", 0),
        ] {
            let v = serde_json::json!({ "type": ty, "step_index": idx });
            let out = decode_ag_line("/x/t.jsonl", SOURCE_NAME, v);
            assert!(
                out.is_empty(),
                "{ty} at step {idx} must not end anything: {out:?}"
            );
        }
        let v = serde_json::json!({ "type": "EXECUTION_RESULT", "step_index": 2 });
        let out = decode_ag_line("/x/t.jsonl", SOURCE_NAME, v);
        assert_eq!(out.len(), 1);
        match &out[0] {
            AgentEvent::ToolUseEnd { tool_use_id, .. } => {
                assert_eq!(tool_use_id.as_deref(), Some("ag-2"));
            }
            other => panic!("expected ToolUseEnd, got {other:?}"),
        }
    }

    #[test]
    fn each_call_of_a_step_is_keyed_on_the_step_it_runs_as() {
        let v = serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "step_index": 1,
            "tool_calls": [
                { "name": "read_file", "args": {} },
                { "name": "read_file", "args": {} },
            ],
        });
        let ids: Vec<_> = planned(v)
            .into_iter()
            .map(|e| match e {
                AgentEvent::ToolUseStart { tool_use_id, .. } => tool_use_id,
                other => panic!("expected ToolUseStart, got {other:?}"),
            })
            .collect();
        assert_eq!(ids, [Some("ag-2".to_string()), Some("ag-3".to_string())]);
    }

    #[test]
    fn calls_past_the_last_step_index_mint_no_wrapped_id() {
        let ids = |step_index: i64| -> Vec<_> {
            let v = serde_json::json!({
                "type": "PLANNER_RESPONSE",
                "step_index": step_index,
                "tool_calls": [{ "name": "read_file" }, { "name": "read_file" }],
            });
            planned(v)
                .into_iter()
                .map(|e| match e {
                    AgentEvent::ToolUseStart { tool_use_id, .. } => tool_use_id,
                    other => panic!("expected ToolUseStart, got {other:?}"),
                })
                .collect()
        };
        assert_eq!(ids(i64::MAX - 1), [Some(step_tool_id(i64::MAX))]);
        assert_eq!(ids(i64::MAX), []);
    }

    #[test]
    fn renamed_planner_step_with_tool_calls_breadcrumbs_and_ends_only() {
        let renamed = serde_json::json!({
            "type": "PLANNER_REPLY",
            "step_index": 2,
            "tool_calls": [ { "name": "read_file", "args": {} } ],
        });
        let logs = crate::test_capture::capture_logs(|| {
            let out = decode_ag_line("/x/t.jsonl", SOURCE_NAME, renamed);
            assert_eq!(out.len(), 1, "renamed step must mint no start: {out:?}");
            match &out[0] {
                AgentEvent::ToolUseEnd { tool_use_id, .. } => {
                    assert_eq!(tool_use_id.as_deref(), Some("ag-2"));
                }
                other => panic!("expected ToolUseEnd only, got {other:?}"),
            }
        });
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::UnknownEvent,
                &[("name", "PLANNER_REPLY")]
            ),
            "a tool-call step under a renamed type must fire the drift breadcrumb, got:\n{logs}"
        );

        let result_step = serde_json::json!({ "type": "TOOL_RESULT", "step_index": 2 });
        let quiet = crate::test_capture::capture_logs(|| {
            decode_ag_line("/x/t.jsonl", SOURCE_NAME, result_step);
        });
        assert!(
            !quiet.contains(crate::source::drift::TARGET),
            "a tool_calls-less result step must NOT breadcrumb, got:\n{quiet}"
        );
    }

    #[test]
    fn tool_call_display_carries_the_quote_stripped_target() {
        let v = serde_json::json!({
            "type": "PLANNER_RESPONSE",
            "step_index": 1,
            "tool_calls": [
                { "name": "run_command", "args": { "CommandLine": "\"git status\"" } },
                { "name": "search_web", "args": { "query": "TODO" } },
                { "name": "read_file", "args": {} },
            ],
        });
        let out = planned(v);
        let displays: Vec<_> = out
            .iter()
            .map(|e| match e {
                AgentEvent::ToolUseStart {
                    detail: Some(d), ..
                } => d.display(),
                other => panic!("expected Generic ToolUseStart, got {other:?}"),
            })
            .collect();
        assert_eq!(
            displays,
            ["run_command: git status", "search_web: TODO", "read_file",]
        );
    }

    #[test]
    fn ag_tool_target_falls_through_a_present_non_string_key() {
        let args = serde_json::json!({ "Path": 42, "CommandLine": "ls" });
        assert_eq!(ag_tool_target(Some(&args)), Some("ls"));
    }

    const LOGS: &str = "/h/.gemini/antigravity-cli/brain/c1/.system_generated/logs";

    fn hook(event: &str, extra: Value) -> Value {
        let mut v = serde_json::json!({
            "hookEventName": event,
            "conversationId": "c1",
            "workspacePaths": ["/repo"],
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        v
    }

    #[test]
    fn a_hook_keys_on_the_conversation_whose_transcript_the_watcher_walks() {
        let out = test_decode(SOURCE_NAME, &hook("SessionStart", serde_json::json!({}))).unwrap();
        let key = ag_id_from_path(&Path::new(LOGS).join(TRANSCRIPT));
        assert_eq!(key, "c1");
        match out.as_slice() {
            [
                AgentEvent::SessionStart {
                    agent_id,
                    session_id,
                    cwd,
                    ..
                },
                AgentEvent::Identity { .. },
            ] => {
                assert_eq!(*agent_id, AgentId::from_parts(SOURCE_NAME, &key));
                assert_eq!(*session_id, key);
                assert_eq!(cwd, Path::new("/repo"));
            }
            other => panic!("expected a SessionStart and its Identity, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_workspace_list_names_no_folder_and_is_no_drift() {
        for (paths, drifts) in [
            (serde_json::json!([]), false),
            (serde_json::json!("/repo"), true),
            (serde_json::json!([42]), true),
        ] {
            let extra = serde_json::json!({ "workspacePaths": paths });
            let mut out = Vec::new();
            let logs = crate::test_capture::capture_logs(|| {
                out = test_decode(SOURCE_NAME, &hook("SessionStart", extra)).unwrap();
            });
            assert!(
                matches!(&out[..], [AgentEvent::SessionStart { cwd, .. }, AgentEvent::Identity { cwd: None, .. }]
                    if cwd.as_os_str().is_empty()),
                "{out:?}"
            );
            assert_eq!(
                logs.contains(crate::source::drift::TARGET),
                drifts,
                "{logs}"
            );
        }
    }

    #[test]
    fn a_hook_tool_call_pairs_on_its_step() {
        let call = serde_json::json!({
            "stepIdx": 2,
            "toolCall": { "name": "read_file", "args": { "Path": "/repo/NOTE.txt" } },
        });
        let start = test_decode(SOURCE_NAME, &hook("PreToolUse", call.clone())).unwrap();
        assert!(
            start.iter().any(|e| matches!(e,
                AgentEvent::ToolUseStart { tool_use_id: Some(t), detail: Some(d), .. }
                    if t == "ag-2" && d.display() == "read_file: NOTE.txt")),
            "{start:?}"
        );
        let end = test_decode(SOURCE_NAME, &hook("PostToolUse", call)).unwrap();
        assert!(
            end.iter().any(|e| matches!(e,
                AgentEvent::ToolUseEnd { tool_use_id: Some(t), .. } if t == "ag-2")),
            "{end:?}"
        );
        let stop = test_decode(SOURCE_NAME, &hook("Stop", serde_json::json!({}))).unwrap();
        assert!(
            matches!(stop.as_slice(), [AgentEvent::TurnEnd { .. }]),
            "{stop:?}"
        );
    }

    #[test]
    fn a_hooked_question_waits_on_the_human() {
        let ask = serde_json::json!({
            "stepIdx": 4,
            "toolCall": { "name": "ask_question", "args": {} },
        });
        let out = test_decode(SOURCE_NAME, &hook("PreToolUse", ask)).unwrap();
        assert!(
            out.iter().any(|e| matches!(e,
                AgentEvent::UserActionRequest { tool_use_id: Some(t), .. } if t == "ag-4")),
            "{out:?}"
        );
    }

    #[test]
    fn only_the_clis_own_hooks_decode() {
        let at = |app: &str| {
            hook(
                "SessionStart",
                serde_json::json!({
                    "transcriptPath":
                        format!("/h/.gemini/{app}/brain/c1/.system_generated/logs/transcript_full.jsonl"),
                }),
            )
        };
        for app in ["antigravity", "antigravity-ide"] {
            let mut unnamed = at(app);
            unnamed
                .as_object_mut()
                .unwrap()
                .remove(ENVELOPE.event_field);
            let logs = crate::test_capture::capture_logs(|| {
                for v in [at(app), unnamed] {
                    assert!(test_decode(SOURCE_NAME, &v).unwrap().is_empty(), "{app}");
                }
            });
            assert!(!logs.contains(crate::source::drift::TARGET), "{logs}");
        }
        assert!(
            !test_decode(SOURCE_NAME, &at(CLI_APP_DATA_DIR))
                .unwrap()
                .is_empty()
        );
        let blanked = hook("SessionStart", serde_json::json!({ "transcriptPath": "" }));
        assert!(
            !test_decode(SOURCE_NAME, &blanked).unwrap().is_empty(),
            "a recording blanks the unread path, and still decodes"
        );
    }

    #[test]
    fn an_unregistered_hook_event_is_a_breadcrumbed_error() {
        let logs = crate::test_capture::capture_logs(|| {
            assert!(
                test_decode(SOURCE_NAME, &hook("PreInvocation", serde_json::json!({}))).is_err()
            );
        });
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::UnknownEvent,
                &[("name", "PreInvocation")]
            ),
            "{logs}"
        );
    }

    #[test]
    fn takes_the_canonical_transcript_alone() {
        let dir = Path::new(LOGS);
        assert_eq!(
            classify_path(&dir.join("transcript.jsonl")),
            PathKind::Session
        );
        for copy in [
            dir.join("transcript_full.jsonl"),
            dir.join("chunks").join("transcript").join("00000000.jsonl"),
        ] {
            assert_eq!(classify_path(&copy), PathKind::Ignored, "{copy:?}");
        }
    }
}
