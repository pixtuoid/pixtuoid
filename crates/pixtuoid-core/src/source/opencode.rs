//! opencode source — HOOK-ONLY, via a bundled TS plugin.
//!
//! opencode keeps sessions in SQLite (`packages/cli/src/database-path.ts:4-13`,
//! `packages/core/src/database/database.ts:3-4` at v2.4.1) with no tailable
//! transcript, so its one external seam is the plugin API: the bundled plugin
//! (`install/opencode_plugin.ts`) reads `ctx.event.subscribe()` and pipes an
//! allowlisted copy of each event into the `pixtuoid-hook` shim:
//!
//! ```json
//! {"type":"session.execution.started","data":{"sessionID":"ses_…","location":{"directory":"/repo"},"parentID":"ses_…","model":{"id":"…"}},"_pid":12345}
//! ```
//!
//! The upstream facts the decode rests on, at opencode v2.4.1:
//!
//! - `sessionID` is on every session event and is the session's durable key
//!   (`packages/schema/src/session-event.ts:29-36`), so slots key on it.
//! - A subagent is a child SESSION: the `subagent` tool creates it with
//!   `parentID` (`packages/core/src/tool/plugin/subagent.ts:175-176`), so the
//!   record its first start carries links it.
//! - A session registers at its first turn's start, `session.execution.started`,
//!   which each execution's start publishes (`packages/core/src/session/execution.ts:139-146`,
//!   `run-coordinator.ts:61-62`, `:98`),
//!   so a session the plugin joined late registers on its next turn (#1934).
//! - An event published in a location carries it at its payload's top level, beside
//!   `data` (`packages/schema/src/event.ts:114`, `:138`):
//!   `opencode/fixtures/permission-hermetic`'s tool and permission events do,
//!   its `session.execution.*` events do not.

use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::AgentId;
use crate::source::decoder::{
    DecodeResult as Result, Hook, MAX_DECODED_FIELD_CHARS, Tools, ellipsize, generic_tool_detail,
    required,
};
use crate::source::registry::{
    Brackets, ChildEndInference, Envelope, FocusChannel, HookDecoding, SessionField, SourceCaps,
    SourceDescriptor, SourceKind,
};
use crate::source::{AgentEvent, RequestKeys};
use crate::state::TurnKey;

/// The opencode CLI source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "opencode";

/// <https://github.com/anomalyco/opencode/tree/v2.7.0/packages/core/src/tool/plugin>, and
/// `execute` beside it in `packages/core/src/codemode/tool.ts:1164`.
const TOOLS: Tools = Tools {
    // A question fires `form.created`.
    asking: &[],
    // `packages/core/src/tool/plugin/subagent.ts:17` at v2.0.32.
    dispatch: &["subagent"],
    edit: &["edit", "write", "patch"],
    read: &["read"],
    search: &["glob", "grep"],
    shell: &["execute", "shell"],
    targets: &[],
};

pub(crate) const DESCRIPTOR: SourceDescriptor = SourceDescriptor {
    name: SOURCE_NAME,
    display_name: "opencode",
    label_prefix: "oc",
    verified_version: "2.7.0",
    version_probe: Some(&["opencode", "--version"]),
    home_env: None,
    kind: SourceKind::Agent {
        transcript: None,
        hook: Some(HookDecoding::ClaimsAll {
            envelope: ENVELOPE,
            decode: decode_oc_hook_payload,
            cross_fired: None,
        }),
        caps: SourceCaps {
            // A TUI quit fires nothing (`opencode/fixtures/cancel-hermetic`), and the
            // server it attached to, the one pid the exit watch holds, outlives it.
            exits_can_go_unseen: true,
            // The next prompt's `session.execution.started` decodes to
            // `SessionStart`.
            re_registers_each_turn: true,
            // A `subagent` child is parented by its first start's `parentID`, so
            // its events keep the parent fresh (`scope::refresh_lineage`).
            delegations_are_hook_silent: false,
            // A `subagent` call returns at launch, its child running on
            // (`packages/core/src/tool/plugin/subagent.ts:216-217` at v2.4.1),
            // and a session ends only by `session.deleted`.
            child_end_inference: ChildEndInference::Durable,
            brackets_turns: Some(Brackets::OneStream),
            asking_calls_run_alone: false,
        },
        tools: &TOOLS,
        // The plugin runs in the background server every TUI attaches to
        // (`packages/client/src/service-contender.ts:19-20` at v2.4.1), not in a TUI.
        focus: FocusChannel::ServerStamp,
    },
    #[cfg(feature = "native")]
    native: crate::source::registry::Native::NONE,
};

const SESSION_DELETED: &str = "session.deleted";
const EXECUTION_STARTED: &str = "session.execution.started";
const EXECUTION_SUCCEEDED: &str = "session.execution.succeeded";
const EXECUTION_FAILED: &str = "session.execution.failed";
const EXECUTION_INTERRUPTED: &str = "session.execution.interrupted";
const TOOL_STARTED: &str = "session.tool.input.started";
const TOOL_SUCCESS: &str = "session.tool.success";
const TOOL_FAILED: &str = "session.tool.failed";
const PERMISSION_ASKED: &str = "permission.asked";
const PERMISSION_REPLIED: &str = "permission.replied";
const FORM_CREATED: &str = "form.created";
const FORM_REPLIED: &str = "form.replied";
const FORM_CANCELLED: &str = "form.cancelled";

/// The payload's turn: an execution start's durable `seq`, which the plugin
/// also stamps on that execution's settle; one whose start it never saw names
/// none. Pinned to the plugin's key by its selftest, through
/// `the_plugin_contract_is_the_committed_file`.
#[doc(hidden)]
pub const TURN: &str = "turn";

/// The event types this decoder turns into events. Pinned to the arms below
/// by `every_exported_set_is_exactly_its_dispatch_arms`, and to the plugin's
/// forwarding by its selftest, through `the_plugin_contract_is_the_committed_file`.
#[cfg(any(test, feature = "harness"))]
#[doc(hidden)]
pub const DECODED_EVENTS: &[&str] = &[
    SESSION_DELETED,
    EXECUTION_STARTED,
    EXECUTION_SUCCEEDED,
    EXECUTION_FAILED,
    EXECUTION_INTERRUPTED,
    TOOL_STARTED,
    TOOL_SUCCESS,
    TOOL_FAILED,
    PERMISSION_ASKED,
    PERMISSION_REPLIED,
    FORM_CREATED,
    FORM_REPLIED,
    FORM_CANCELLED,
];

/// Every `data` path the decoder reads, dotted, pinned by
/// `every_decoded_data_field_is_read`. The plugin copies these and nothing
/// more, `metadata` off a created form alone, which its selftest holds it to
/// through `the_plugin_contract_is_the_committed_file`.
#[cfg(any(test, feature = "harness"))]
#[doc(hidden)]
pub const DECODED_DATA_FIELDS: &[&str] = &[
    ENVELOPE.session_field.field,
    "parentID",
    "location.directory",
    "model.id",
    "id",
    "assistantMessageID",
    "name",
    "action",
    "source.id",
    "source.messageID",
    "metadata.kind",
    "requestID",
];

/// Where the plugin's payload names its event and session: an event's `type`, and its `data`,
/// or the form in a created form's, copied field by field.
const ENVELOPE: Envelope = Envelope {
    event_field: "type",
    session_field: SessionField {
        within: Some("data"),
        field: "sessionID",
    },
};

/// Decode one opencode plugin payload (already identified by
/// `_pixtuoid_source == "opencode"`). The plugin forwards only
/// `DECODED_EVENTS`, so an unmapped `type` is drift between the two.
///
/// # Errors
///
/// If a mapped event lacks a non-empty `data.sessionID`.
pub(crate) fn decode_oc_hook_payload(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    let (obj, event) = (hook.obj, hook.event);
    let empty = Map::new();
    let data = obj.get("data").and_then(Value::as_object).unwrap_or(&empty);
    let at = obj
        .get("location")
        .and_then(|l| l.get("directory"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());

    let read_turn = |k: &str| obj.get(k).and_then(Value::as_u64).map(TurnKey::Seq);
    let turn = read_turn(TURN);
    Ok(Some(match event {
        // A new prompt re-emits SessionStart, the event that walks a swept
        // session back in, mid-walkout too. Its own `data` is only `sessionID`
        // (`packages/schema/src/session-event.ts:245` at v2.4.1), so the plugin
        // adds the session's record (`ctx.session.get`).
        EXECUTION_STARTED => {
            let mut out = session_start(hook, data, at)?;
            if let Some(turn) = required(SOURCE_NAME, event, TURN, read_turn) {
                out.push(AgentEvent::TurnStart {
                    agent_id: session(hook)?.0,
                    turn,
                });
            }
            out
        }
        // `data` is only `sessionID` (`packages/schema/src/session-event.ts:182-188`
        // at v2.4.1), so a child's end cannot be told from a root's here.
        SESSION_DELETED => vec![AgentEvent::SessionEnd {
            agent_id: session(hook)?.0,
            as_child: false,
        }],
        EXECUTION_SUCCEEDED | EXECUTION_FAILED | EXECUTION_INTERRUPTED => {
            ended(hook, at, |agent_id| match turn {
                Some(turn) => AgentEvent::keyed_turn_end(agent_id, turn),
                None => AgentEvent::turn_end(agent_id),
            })?
        }
        TOOL_STARTED => tool_started(hook, data, at)?,
        FORM_CREATED | FORM_REPLIED | FORM_CANCELLED if !is_session(hook.session()?) => vec![],
        TOOL_SUCCESS | TOOL_FAILED => {
            let tool_use_id = tool_call(event, data);
            ended(hook, at, |agent_id| AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id,
            })?
        }
        FORM_REPLIED | FORM_CANCELLED | PERMISSION_REPLIED => {
            let key = match event {
                PERMISSION_REPLIED => "requestID",
                _ => "id",
            };
            let tool_use_id =
                required(SOURCE_NAME, event, key, |k| field(data, k)).map(str::to_owned);
            ended(hook, at, |agent_id| AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id,
            })?
        }
        PERMISSION_ASKED => permission_asked(hook, data, at)?,
        FORM_CREATED => form_created(hook, data, at)?,
        _ => return Ok(None),
    }))
}

/// The session an event concerns: its agent id and its `sessionID`.
fn session<'h>(hook: &Hook<'h>) -> Result<(AgentId, &'h str)> {
    let session_id = hook.session()?;
    Ok((AgentId::from_parts(SOURCE_NAME, session_id), session_id))
}

/// The non-empty string at dotted `path` in `data`.
fn field<'d>(data: &'d Map<String, Value>, path: &str) -> Option<&'d str> {
    // The plugin strips every field outside the list, so a read missing from it
    // would see nothing in production while an inline test payload passes.
    #[cfg(test)]
    assert!(
        DECODED_DATA_FIELDS.contains(&path),
        "{path} is not in DECODED_DATA_FIELDS"
    );
    let mut keys = path.split('.');
    let mut at = data.get(keys.next()?)?;
    for key in keys {
        at = at.get(key)?;
    }
    at.as_str().filter(|s| !s.is_empty())
}

fn identity(agent_id: AgentId, session_id: &str, at: Option<&str>) -> AgentEvent {
    AgentEvent::identity(agent_id, SOURCE_NAME, session_id, at.map(PathBuf::from))
}

/// `location.directory` is the cwd, `parentID` the parent session, and
/// `model.id` the raw model slug (`opencode/fixtures/subagent-hermetic`).
fn session_start(
    hook: &Hook<'_>,
    data: &Map<String, Value>,
    at: Option<&str>,
) -> Result<Vec<AgentEvent>> {
    let (agent_id, session_id) = session(hook)?;
    let cwd = field(data, "location.directory").or(at);
    let mut out = Vec::new();
    // A start the plugin could not read a record for has no cwd, and a
    // cwd-less SessionStart registers on the short unknown-cwd window; an
    // Identity marks the slot a live process's instead (`apply_identity`).
    if cwd.is_none() {
        out.push(identity(agent_id, session_id, None));
    }
    out.push(AgentEvent::SessionStart {
        agent_id,
        source: SOURCE_NAME.to_string(),
        session_id: session_id.to_string(),
        cwd: cwd.unwrap_or_default().into(),
        parent_id: field(data, "parentID").map(|p| AgentId::from_parts(SOURCE_NAME, p)),
    });
    out.extend(AgentEvent::model_info(
        agent_id,
        field(data, "model.id"),
        None,
    ));
    Ok(out)
}

/// An end, led by Identity (#221) as a tool start and a permission ask are,
/// so one for a slot the reaper removed registers it again.
fn ended(
    hook: &Hook<'_>,
    at: Option<&str>,
    end: impl FnOnce(AgentId) -> AgentEvent,
) -> Result<Vec<AgentEvent>> {
    let (agent_id, session_id) = session(hook)?;
    Ok(vec![identity(agent_id, session_id, at), end(agent_id)])
}

/// A call's id is unique in its assistant message alone
/// (`packages/core/src/session/runner/publish-stream-event.ts:126` at v2.7.0),
/// and a provider can repeat one in a later message, so the two name the call.
fn call_id(message: Option<&str>, id: Option<&str>) -> Option<String> {
    Some(format!("{}/{}", message?, id?))
}

/// The call a tool's `event` is about.
fn tool_call(event: &str, data: &Map<String, Value>) -> Option<String> {
    let named = |key| required(SOURCE_NAME, event, key, |k| field(data, k));
    call_id(named("assistantMessageID"), named("id"))
}

/// The call its `success`/`failed` pair on is [`tool_call`]'s, and its input
/// rides the later `session.tool.called` (`packages/schema/src/session-event.ts:485-498`,
/// `:523-531` at v2.4.1), so the detail is the tool's name alone, or a Task.
fn tool_started(
    hook: &Hook<'_>,
    data: &Map<String, Value>,
    at: Option<&str>,
) -> Result<Vec<AgentEvent>> {
    let (agent_id, session_id) = session(hook)?;
    let name = required(SOURCE_NAME, TOOL_STARTED, "name", |k| field(data, k)).unwrap_or_default();
    Ok(vec![
        identity(agent_id, session_id, at),
        AgentEvent::ToolUseStart {
            agent_id,
            tool_use_id: tool_call(TOOL_STARTED, data),
            detail: Some(generic_tool_detail(SOURCE_NAME, name, None)),
            copy_id: None,
        },
    ])
}

/// [`AgentEvent::UserActionRequest`], labelled by the request's `action`.
fn permission_asked(
    hook: &Hook<'_>,
    data: &Map<String, Value>,
    at: Option<&str>,
) -> Result<Vec<AgentEvent>> {
    let (agent_id, session_id) = session(hook)?;
    let reason = field(data, "action").map_or_else(
        || "permission".to_owned(),
        |a| ellipsize(a, MAX_DECODED_FIELD_CHARS),
    );
    Ok(vec![
        identity(agent_id, session_id, at),
        AgentEvent::user_action_request(
            agent_id,
            Some(reason),
            RequestKeys {
                // One shell call can ask twice, for a folder outside the project
                // and then for the command
                // (<https://github.com/anomalyco/opencode/blob/v2.6.6/packages/core/src/shell/permissions.ts#L51-L60>),
                // and a reply names the question alone.
                tool_use_id: required(SOURCE_NAME, PERMISSION_ASKED, "id", |k| field(data, k))
                    .map(str::to_owned),
                parent_tool_use_id: call_id(
                    field(data, "source.messageID"),
                    field(data, "source.id"),
                ),
                ..RequestKeys::default()
            },
        ),
    ])
}

fn form_created(
    hook: &Hook<'_>,
    data: &Map<String, Value>,
    at: Option<&str>,
) -> Result<Vec<AgentEvent>> {
    let (agent_id, session_id) = session(hook)?;
    let id = required(SOURCE_NAME, FORM_CREATED, "id", |k| field(data, k));
    let kind = field(data, "metadata.kind").unwrap_or("form");
    Ok(vec![
        identity(agent_id, session_id, at),
        AgentEvent::user_action_request(
            agent_id,
            Some(ellipsize(kind, MAX_DECODED_FIELD_CHARS)),
            // Its answer and its dismissal name this id alone, and either comes
            // before the end of the call that asked
            // (`packages/core/src/form.ts:154-215` at v2.6.6).
            RequestKeys::ended_by(id),
        ),
    ])
}

/// Whether a form's owner is a session, whose every id opens so
/// (`packages/schema/src/session-id.ts:5` at v2.6.6). An MCP server's
/// elicitation belongs to `"global"` (`packages/schema/src/form.ts:127-131`).
fn is_session(owner: &str) -> bool {
    owner.starts_with("ses")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::source::decoder::test_decode;

    fn decode_all(v: Value) -> Vec<AgentEvent> {
        test_decode(SOURCE_NAME, &v).expect("decodes")
    }

    /// The payload's MAIN event: the last decoded, after any Identity.
    fn decode(v: Value) -> AgentEvent {
        decode_all(v).pop().expect("at least one event")
    }

    fn started(data: Value) -> Value {
        json!({"type": EXECUTION_STARTED, "data": data, "_pid": 13358})
    }

    /// [`field`]'s assertion holds every read but the session's to the list;
    /// this holds every listed path to a read, by blanking it.
    #[test]
    fn every_decoded_data_field_is_read() {
        let full = json!({"sessionID": "ses_x", "parentID": "p", "location": {"directory": "/r"},
            "model": {"id": "m"}, "id": "c", "assistantMessageID": "msg_1", "name": "bash",
            "action": "shell", "source": {"id": "c", "messageID": "msg_1"}, "metadata": {"kind": "question"},
            "requestID": "per_1"});
        let decoded = |ev: &str, data: &Value| {
            format!(
                "{:?}",
                test_decode(SOURCE_NAME, &json!({"type": ev, "data": data}))
            )
        };
        for path in DECODED_DATA_FIELDS {
            let mut blanked = full.clone();
            *blanked
                .pointer_mut(&format!("/{}", path.replace('.', "/")))
                .expect("the full payload holds every listed path") = json!("");
            assert!(
                DECODED_EVENTS
                    .iter()
                    .any(|ev| decoded(ev, &full) != decoded(ev, &blanked)),
                "{path} is in DECODED_DATA_FIELDS, but no event reads it"
            );
        }
    }

    /// Every exported type reaches an arm and decodes to an event, and an
    /// unmapped one is refused.
    #[test]
    fn the_decoded_event_set_is_exactly_what_the_arms_match() {
        for ev in DECODED_EVENTS {
            let got = decode_all(json!({"type": ev, "data": {
                "sessionID": "ses_x", "id": "c", "name": "bash",
                "location": {"directory": "/repo"}}}));
            assert!(!got.is_empty(), "{ev} must reach a real arm");
        }
        assert!(
            test_decode(
                SOURCE_NAME,
                &json!({"type": "session.viewed", "data": {"sessionID": "ses_x"}})
            )
            .is_err()
        );
    }

    #[test]
    fn a_subagent_session_links_to_its_parent_and_keeps_its_own_id() {
        let parent = decode(started(
            json!({"sessionID": "ses_p", "location": {"directory": "/r"}}),
        ));
        let child = decode_all(started(json!({
            "sessionID": "ses_c", "location": {"directory": "/r"}, "parentID": "ses_p"})));
        match &child[0] {
            AgentEvent::SessionStart {
                agent_id,
                parent_id,
                ..
            } => {
                assert_eq!(*agent_id, AgentId::from_parts(SOURCE_NAME, "ses_c"));
                assert_eq!(*parent_id, Some(parent.agent_id()));
            }
            other => panic!("expected SessionStart, got {other:?}"),
        }
    }

    #[test]
    fn a_tool_start_is_tool_use_start_keyed_on_its_id() {
        let evs = decode_all(
            json!({"type": TOOL_STARTED, "location": {"directory": "/repo"},
            "data": {"sessionID": "ses_x", "assistantMessageID": "msg_1", "id": "call_abc", "name": "bash"}}),
        );
        assert!(
            matches!(&evs[0], AgentEvent::Identity { session_id, cwd: Some(cwd), .. }
            if session_id == "ses_x" && cwd.as_path() == std::path::Path::new("/repo"))
        );
        match &evs[1] {
            AgentEvent::ToolUseStart {
                agent_id,
                tool_use_id,
                detail,
                ..
            } => {
                assert_eq!(*agent_id, AgentId::from_parts(SOURCE_NAME, "ses_x"));
                assert_eq!(tool_use_id.as_deref(), Some("msg_1/call_abc"));
                assert_eq!(*detail, Some("bash".into()));
            }
            other => panic!("expected ToolUseStart, got {other:?}"),
        }
    }

    /// `session.forked`'s `parentID` is the session it was copied from, beside
    /// a message `boundary` (`packages/schema/src/session-event.ts:192-205` at
    /// v2.4.1), not a parent.
    #[test]
    fn a_fork_is_no_child() {
        assert!(
            test_decode(
                SOURCE_NAME,
                &json!({"type": "session.forked", "data": {
                "sessionID": "ses_f", "parentID": "ses_p", "boundary": {}}})
            )
            .is_err()
        );
    }

    #[test]
    fn a_tool_without_a_name_degrades_to_a_question_mark() {
        let ev = decode(json!({"type": TOOL_STARTED, "data": {"sessionID": "ses_x", "id": "c"}}));
        assert!(
            matches!(ev, AgentEvent::ToolUseStart { detail: Some(d), .. } if d.display() == "?")
        );
    }

    #[test]
    fn a_settled_tool_or_form_ends_under_its_own_id() {
        for (ev, ends) in [
            (TOOL_SUCCESS, "msg_1/call_abc"),
            (TOOL_FAILED, "msg_1/call_abc"),
            (FORM_REPLIED, "call_abc"),
            (FORM_CANCELLED, "call_abc"),
        ] {
            let got = decode_all(json!({"type": ev, "location": {"directory": "/repo"},
                "data": {"sessionID": "ses_x", "assistantMessageID": "msg_1", "id": "call_abc"}}));
            assert!(
                matches!(got.as_slice(), [AgentEvent::Identity { session_id, cwd: Some(_), .. },
                    AgentEvent::ToolUseEnd { tool_use_id: Some(id), .. }]
                if session_id == "ses_x" && id == ends),
                "{ev}: {got:?}"
            );
        }
    }

    #[test]
    fn an_execution_start_is_a_session_start_with_its_record_opening_its_turn() {
        let start = decode_all(
            json!({"type": EXECUTION_STARTED, "turn": 7, "data": {"sessionID": "ses_c",
            "location": {"directory": "/repo"}, "parentID": "ses_p", "model": {"id": "m-1"}}}),
        );
        assert!(
            matches!(start.as_slice(), [
                AgentEvent::SessionStart { session_id, cwd, parent_id: Some(p), .. },
                AgentEvent::ModelInfo { model: Some(m), .. },
                AgentEvent::TurnStart { turn: TurnKey::Seq(7), .. },
            ] if session_id == "ses_c" && cwd.as_path() == std::path::Path::new("/repo")
                && *p == AgentId::from_parts(SOURCE_NAME, "ses_p") && m == "m-1"),
            "{start:?}"
        );
        let bare = decode_all(
            json!({"type": EXECUTION_STARTED, "turn": 7, "data": {"sessionID": "ses_c"}}),
        );
        assert!(
            matches!(
                bare.as_slice(),
                [
                    AgentEvent::Identity { cwd: None, .. },
                    AgentEvent::SessionStart { .. },
                    AgentEvent::TurnStart { .. },
                ]
            ),
            "a start with no record is process-proven: {bare:?}"
        );
    }

    /// The plugin stamps every start with its durable `seq`, so one without it
    /// is drift, and opens no turn.
    #[test]
    fn an_execution_start_naming_no_turn_opens_none_and_breadcrumbs() {
        let logs = crate::test_capture::capture_logs(|| {
            let got = decode_all(json!({"type": EXECUTION_STARTED,
                "data": {"sessionID": "ses_c", "location": {"directory": "/repo"}}}));
            assert!(
                matches!(got.as_slice(), [AgentEvent::SessionStart { .. }]),
                "{got:?}"
            );
        });
        assert!(
            crate::source::drift::breadcrumbed(
                &logs,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &[("field", TURN)]
            ),
            "{logs}"
        );
    }

    /// A settle names its start's turn; one whose start this plugin never saw
    /// names none, which ends whatever is open.
    #[test]
    fn a_settle_ends_the_turn_its_start_opened() {
        for ev in [EXECUTION_SUCCEEDED, EXECUTION_FAILED, EXECUTION_INTERRUPTED] {
            let got = decode_all(json!({"type": ev, "turn": 7, "data": {"sessionID": "ses_x"}}));
            assert!(
                matches!(
                    got.as_slice(),
                    [
                        AgentEvent::Identity { .. },
                        AgentEvent::TurnEnd {
                            turn: Some(TurnKey::Seq(7)),
                            ..
                        }
                    ]
                ),
                "{ev}: {got:?}"
            );
            let logs = crate::test_capture::capture_logs(|| {
                let got = decode_all(json!({"type": ev, "data": {"sessionID": "ses_x"}}));
                assert!(
                    matches!(
                        got.as_slice(),
                        [
                            AgentEvent::Identity { .. },
                            AgentEvent::TurnEnd { turn: None, .. }
                        ]
                    ),
                    "{ev}: {got:?}"
                );
            });
            assert!(!logs.contains(crate::source::drift::TARGET), "{ev}: {logs}");
        }
    }

    #[test]
    fn a_permission_ask_waits_under_its_own_id_until_its_reply() {
        let evs = decode_all(json!({"type": PERMISSION_ASKED, "data": {
            "id": "per_1", "sessionID": "ses_x", "action": "bash", "resources": ["rm -rf /tmp/x"],
            "source": {"type": "tool", "messageID": "msg_1", "id": "call_abc"}}}));
        assert!(
            matches!(&evs[..], [AgentEvent::Identity { .. }, AgentEvent::UserActionRequest {
                reason: Some(reason), tool_use_id: Some(id), parent_tool_use_id: Some(call), .. }]
            if reason == "bash" && id == "per_1" && call == "msg_1/call_abc"),
            "{evs:?}"
        );
        // A reject replies too, and its call ends by its own `failed`
        // (`opencode/fixtures/permission-hermetic`).
        for reply in ["once", "always", "reject"] {
            let evs = decode_all(json!({"type": PERMISSION_REPLIED, "data": {
                "sessionID": "ses_x", "requestID": "per_1", "reply": reply}}));
            assert!(
                matches!(&evs[..], [AgentEvent::Identity { .. },
                    AgentEvent::ToolUseEnd { tool_use_id: Some(id), .. }] if id == "per_1"),
                "{reply}: {evs:?}"
            );
        }
        let bare = decode(json!({"type": PERMISSION_ASKED, "data": {
            "id": "per_1", "sessionID": "ses_x"}}));
        assert!(
            matches!(&bare, AgentEvent::UserActionRequest { reason: Some(reason), parent_tool_use_id: None, .. }
            if reason == "permission"),
            "{bare:?}"
        );
    }

    /// A provider can repeat a call id in a later message, and opencode passes
    /// it through.
    #[test]
    fn a_call_id_repeated_in_a_later_message_is_a_call_of_its_own() {
        use crate::{ActivityState, Reducer, SceneState, Transport};
        let mut reducer = Reducer::new();
        let mut scene = SceneState::uniform(4);
        let mut apply = |event: &str, turn: Option<u64>, data: Value| {
            let payload = json!({"type": event, "turn": turn, "data": data});
            let now = std::time::SystemTime::UNIX_EPOCH;
            for event in decode_all(payload) {
                reducer.apply(&mut scene, event, now, Transport::Hook);
            }
            scene.agents[&AgentId::from_parts(SOURCE_NAME, "ses_x")].clone()
        };
        let call = |message: &str| {
            json!({"sessionID": "ses_x", "assistantMessageID": message, "id": "call_0",
                   "name": "shell"})
        };
        let record = json!({"sessionID": "ses_x", "location": {"directory": "/r"}});
        apply(EXECUTION_STARTED, Some(1), record);
        apply(TOOL_STARTED, None, call("msg_1"));
        apply(TOOL_SUCCESS, None, call("msg_1"));
        let again = apply(TOOL_STARTED, None, call("msg_2"));
        assert!(
            matches!(&again.state, ActivityState::Running { item: Some(_), .. }),
            "{:?}",
            again.state
        );
        let asked = apply(
            PERMISSION_ASKED,
            None,
            json!({"sessionID": "ses_x", "id": "per_1", "action": "shell",
                   "source": {"type": "tool", "messageID": "msg_2", "id": "call_0"}}),
        );
        assert!(
            matches!(asked.state, ActivityState::RequiresAction { .. }),
            "{:?}",
            asked.state
        );
        let failed = apply(TOOL_FAILED, None, call("msg_2"));
        assert!(
            matches!(failed.state, ActivityState::Running { item: None, .. }),
            "{:?}",
            failed.state
        );
    }

    #[test]
    fn a_form_is_a_user_action_request_under_its_own_id() {
        let form = |data: Value| decode_all(json!({"type": FORM_CREATED, "data": data}));
        let question = form(
            json!({"id": "frm_1", "sessionID": "ses_x", "title": "Questions",
            "metadata": {"kind": "question", "tool": {"messageID": "msg_1", "id": "call_abc"}}}),
        );
        assert!(
            matches!(&question[..], [AgentEvent::Identity { .. }, AgentEvent::UserActionRequest {
                reason, tool_use_id: Some(id), parent_tool_use_id: None, .. }]
                if reason.as_deref() == Some("question") && id == "frm_1"),
            "{question:?}"
        );
        let bare = form(json!({"id": "frm_1", "sessionID": "ses_x"}));
        assert!(
            matches!(&bare[..], [_, AgentEvent::UserActionRequest { reason, .. }]
                if reason.as_deref() == Some("form")),
            "{bare:?}"
        );
        for event in [FORM_CREATED, FORM_REPLIED, FORM_CANCELLED] {
            let elicitation =
                json!({"type": event, "data": {"id": "frm_1", "sessionID": "global"}});
            assert_eq!(decode_all(elicitation), [], "{event}: no session owns it");
        }
    }

    #[test]
    fn a_deleted_session_ends() {
        let ev = decode(json!({"type": SESSION_DELETED, "data": {"sessionID": "ses_x"}}));
        assert!(
            matches!(ev, AgentEvent::SessionEnd { agent_id, as_child: false }
            if agent_id == AgentId::from_parts(SOURCE_NAME, "ses_x"))
        );
    }

    #[test]
    fn every_event_of_one_session_shares_its_agent_id() {
        let want = AgentId::from_parts(SOURCE_NAME, "ses_x");
        for ev in DECODED_EVENTS {
            for got in decode_all(json!({"type": ev, "data": {"sessionID": "ses_x", "id": "c"}})) {
                assert_eq!(got.agent_id(), want, "{ev}");
            }
        }
    }

    #[test]
    fn malformed_payloads_are_errors_not_panics() {
        assert!(test_decode(SOURCE_NAME, &json!({"data": {"sessionID": "s"}})).is_err());
        for ev in DECODED_EVENTS {
            assert!(
                test_decode(SOURCE_NAME, &json!({"type": ev, "data": {}})).is_err(),
                "{ev} without a sessionID"
            );
            assert!(
                test_decode(SOURCE_NAME, &json!({"type": ev, "data": {"sessionID": ""}})).is_err(),
                "{ev} with an empty sessionID"
            );
        }
    }

    #[test]
    fn a_long_model_slug_is_truncated_at_the_decode_boundary() {
        let long = "m".repeat(MAX_DECODED_FIELD_CHARS + 10);
        let evs = decode_all(started(
            json!({"sessionID": "s", "location": {"directory": "/r"}, "model": {"id": long}}),
        ));
        assert!(
            matches!(&evs[1], AgentEvent::ModelInfo { model: Some(m), .. }
            if m.chars().count() <= MAX_DECODED_FIELD_CHARS + 1)
        );
    }
}
