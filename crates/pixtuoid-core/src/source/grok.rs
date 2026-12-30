//! Grok Build source (`grok`, the unified build `x.ai/cli/unified` serves) —
//! TRANSCRIPT-BEARING with a hook install target. `10-hooks.md:N` cites the
//! user guide the 2.0.21 binary unpacks into `$GROK_HOME/docs/user-guide/`;
//! `grok/fixtures/*` are its recordings.
//!
//! - **Hooks**: JSON on stdin with **camelCase field names and snake_case event
//!   values**, Claude Code's snake_case keys copied beside them
//!   (`10-hooks.md:491`, `:779`), hence the claims-all custom decoder below.
//!   They carry every activity the office shows. A gate holds its turn while
//!   it runs (`10-hooks.md:760`), so the shim's `WRITE_TIMEOUT` bound matters
//!   here.
//! - **Transcript**: `{grok_home}/agent-host/projects/<slug>/agent-transcripts/<id>/<id>.jsonl`
//!   holds the conversation, and a line decodes to nothing: every
//!   `grok/fixtures/*` scenario passes on the hooks alone (`just hermetic
//!   grok`). The watcher reads the file for the session it names: a live one
//!   registers at boot, and the liveness probe over `active_sessions.json`
//!   runs beside it.
//! - **Keying**: `sessionId` is the transcript's stem, and a subagent's
//!   `subagentId` is the `sessionId` its own hooks carry
//!   (`grok/fixtures/subagent-hermetic`), so hook and watcher keys coalesce.
//! - **Subagents**: a child fires no `session_start` (`10-hooks.md:98`): its
//!   parent's `subagent_start` registers it, and its own `session_end` ends it
//!   (`:112`).

use crate::source::decoder::DecodeResult as Result;
use serde_json::Value;
use std::path::{Path, PathBuf};

use crate::AgentId;
use crate::source::decoder::{
    Hook, MAX_DECODED_FIELD_CHARS, PathKind, TargetKey, Tools, ellipsize, non_empty, required,
    required_or_err,
};
use crate::source::registry::{
    ChildEndInference, Envelope, FocusChannel, HookDecoding, HookObject, SessionField, SourceCaps,
    SourceDescriptor, SourceKind, Transcript,
};
use crate::source::{AgentEvent, Asker, RequestKeys, Resolution, ToolDetail};
use crate::state::TurnKey;

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::GrokSource;

/// The Grok Build source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "grok";

/// <https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-pager/docs/user-guide/10-hooks.md>.
const TOOLS: Tools = Tools {
    // A question fires `elicitation_dialog`, and a plan's review
    // `permission_prompt`
    // (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-shell/src/session/acp_session_impl/spawn.rs#L2336-L2343>,
    // `tool_calls.rs#L2191` beside it).
    asking: &[],
    // A new file's call is a `write` (`10-hooks.md:376`).
    edit: &["search_replace", "write"],
    read: &["read_file"],
    search: &["grep"],
    shell: &["run_terminal_command", "monitor"],
    targets: &[
        TargetKey::Path("target_file"),
        TargetKey::Text("command"),
        TargetKey::Path("file_path"),
        TargetKey::Text("pattern"),
        TargetKey::Path("path"),
        TargetKey::Text("url"),
        TargetKey::Text("query"),
        TargetKey::Text("description"),
    ],
};

pub(crate) const DESCRIPTOR: SourceDescriptor = SourceDescriptor {
    name: SOURCE_NAME,
    display_name: "Grok Build",
    label_prefix: "gk",
    verified_version: "2.0.25",
    version_probe: Some(&["grok", "--version"]),
    home_env: Some(HOME_ENV),
    kind: SourceKind::Agent {
        transcript: Some(Transcript {
            line_decoder: decode_grok_line,
            id_from_path: grok_id_from_path,
            classifier: classify_path,
            head_filter: None,
            meta_file: None,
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
            // The probe over `active_sessions.json` reads nothing off Unix
            // (`native.rs`'s stub), so there an exit no `session_end` reports
            // goes unseen.
            exits_can_go_unseen: true,
            // Every prompt fires `user_prompt_submit`, which decodes to a
            // SessionStart (`grok/fixtures/two-turn-hermetic`).
            re_registers_each_turn: true,
            // A child's own hooks keep its parent fresh (`scope::refresh_lineage`).
            delegations_are_hook_silent: false,
            // A spawn can return while its child runs, a background one at once
            // (`grok/fixtures/background-subagent-hermetic`), and every child
            // ends on its own `session_end` (`10-hooks.md:112`).
            child_end_inference: ChildEndInference::None,
            child_hooks_unnamed: false,
            // Each hook rides its own connection, served concurrently
            // (`hook/unix.rs`'s accept loop), and a cancelled turn's report can
            // arrive after the next turn's start (`10-hooks.md:684`).
            brackets_turns: false,
            asking_calls_run_alone: false,
        },
        tools: &TOOLS,
        // `active_sessions.json` maps session_id → pid with an `opened_at` recycle
        // guard (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-active-sessions/src/lib.rs#L15-L21>);
        // a shim stamp would shadow it with a walk carrying no guard (#527).
        focus: FocusChannel::TranscriptProbe,
    },
    #[cfg(feature = "native")]
    native: native::NATIVE,
};

const SESSION_END: &str = "session_end";

/// The hook field naming the event, in grok's own camelCase payload.
pub(crate) const HOOK_EVENT_NAME: &str = "hookEventName";

/// Whether grok cross-fired a payload through Claude Code's hooks: it reads
/// `.claude/settings.json` too (`10-hooks.md:69`) and fires the shim installed
/// there with its OWN camelCase payload, so a duplicate arrives tagged
/// `claude-code` beside the grok-tagged one. It tests only for the key, so no
/// row whose own payloads carry `hookEventName` (grok's, antigravity's) may name
/// it.
pub(crate) fn cross_fired_through_another_config(obj: &HookObject) -> bool {
    obj.contains_key(HOOK_EVENT_NAME)
}

/// Where grok's payload names its event and session (`10-hooks.md:491`).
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
            // "load" (`10-hooks.md:268`): the start REASON, exactly CC's
            // overload. Never read it: attribution comes ONLY from
            // `_pixtuoid_source`, else agents split into un-reapable ghosts.
            let (agent_id, key) = session()?;
            vec![start(agent_id, key)]
        }
        "user_prompt_submit" => {
            let (agent_id, key) = session()?;
            let mut evs = vec![start(agent_id, key)];
            // The id every report of the turn's end names (`10-hooks.md:686`).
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
            let tool = required(SOURCE_NAME, event, "toolName", |k| obj.get(k)?.as_str())
                .unwrap_or_default();
            vec![
                identity(agent_id, key),
                // A session asks about a call before it announces the next
                // (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-shell/src/session/acp_session_impl/tool_calls.rs#L504-L547>),
                // and none of its hook events reports an approval (`10-hooks.md:98-112`).
                AgentEvent::UserActionResolved {
                    agent_id,
                    by: Resolution::Answered,
                },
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
        // A turn's end, reported once however it ended: `stop`, `stop_failure`
        // or `stop_cancelled`, and a child's `subagent_stop`
        // (`10-hooks.md:104-109`), each naming its turn's `promptId`. One with
        // none reports on the session rather than a turn, the `stop` that
        // fires at its end, and settles whatever is open (`:744-746`). A
        // blocking stop gate's continuation fires one too (`:692`), so the
        // next call shows its agent working again.
        "stop" | "stop_failure" | "stop_cancelled" | "subagent_stop" => {
            let agent_id = session()?.0;
            vec![match non_empty(obj, "promptId") {
                Some(prompt) => AgentEvent::keyed_turn_end(agent_id, TurnKey::Id(prompt.into())),
                None => AgentEvent::turn_end(agent_id),
            }]
        }
        "notification" => {
            let kind = required(SOURCE_NAME, event, "notificationType", |k| {
                obj.get(k)?.as_str()
            })
            .unwrap_or("?");
            match kind {
                // Raised while a prompt waits on the user (`10-hooks.md:268`),
                // so it precedes the answer (`grok/fixtures/permission-hermetic`).
                "permission_prompt" | "elicitation_dialog" => {
                    let (agent_id, key) = session()?;
                    let msg = non_empty(obj, "message").unwrap_or(kind);
                    // The main session asks for its subagents too
                    // (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-shell/src/session/acp_session_impl/spawn.rs#L2101-L2103>),
                    // naming neither the agent nor its call
                    // (`grok/fixtures/subagent-permission-hermetic`).
                    let elicitation = kind == "elicitation_dialog";
                    let asker = if elicitation {
                        Asker::Named
                    } else {
                        Asker::SoleUnanswered
                    };
                    vec![
                        identity(agent_id, key),
                        AgentEvent::user_action_request(
                            agent_id,
                            Some(ellipsize(msg, MAX_DECODED_FIELD_CHARS)),
                            RequestKeys {
                                asker,
                                elicitation,
                                ..RequestKeys::default()
                            },
                        ),
                    ]
                }
                // The backstop for the turns no report ends (`10-hooks.md:682`,
                // `:694-704`): it names no turn, so it settles the session.
                "idle_prompt" => vec![AgentEvent::turn_end(session()?.0)],
                // `agent_error` accompanies a failed turn's `stop_failure`
                // (`grok/fixtures/model-error-hermetic`). `task_complete` is a
                // `Notification` (`10-hooks.md:107`), whose payload names no
                // call, so nothing to close. Both matched explicitly so
                // neither spams the breadcrumb.
                "agent_error" | "task_complete" => vec![],
                other => {
                    crate::source::drift::unknown_event(SOURCE_NAME, &format!("{event}:{other}"));
                    vec![]
                }
            }
        }
        "subagent_start" => {
            let (agent_id, _) = session()?;
            let child_key = subagent_child_key(obj, event)?;
            let child = AgentId::from_parts(SOURCE_NAME, &child_key);
            let mut evs = vec![
                // Its dispatch, which the payload doesn't name, was allowed. A
                // call announced since may not be yet: a worktree can be made
                // before the subagent starts
                // (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-shell/src/agent/subagent/handle_request.rs#L666-L706>).
                AgentEvent::UserActionResolved {
                    agent_id,
                    by: Resolution::SubagentStarted,
                },
                AgentEvent::SessionStart {
                    agent_id: child,
                    source: SOURCE_NAME.to_string(),
                    session_id: child_key,
                    // The parent's session fires it (`grok/fixtures/subagent-hermetic`),
                    // so its cwd is the PARENT's — correct for the default
                    // shared-workspace child. A worktree-ISOLATED child
                    // (`16-subagents.md:157`) runs elsewhere, leaving only its
                    // outfit-palette cwd key parent-tinted: accepted residual.
                    cwd: cwd.unwrap_or("").into(),
                    parent_id: Some(agent_id),
                },
            ];
            if let Some(label) =
                non_empty(obj, "description").or_else(|| non_empty(obj, "subagentType"))
            {
                evs.push(AgentEvent::Rename {
                    agent_id: child,
                    label: ellipsize(label, MAX_DECODED_FIELD_CHARS),
                });
            }
            evs
        }
        SESSION_END => vec![AgentEvent::SessionEnd {
            agent_id: session()?.0,
            as_child: false,
        }],
        _ => return Ok(None),
    }))
}

/// The child's `subagentId`, the `sessionId` its own hooks carry
/// (`grok/fixtures/subagent-hermetic`), so the keys coalesce.
fn subagent_child_key(obj: &serde_json::Map<String, Value>, event: &str) -> Result<String> {
    required_or_err(SOURCE_NAME, Some(event), "subagentId", |k| {
        non_empty(obj, k)
    })
    .map(String::from)
}

/// Grok tool detail: `"name: target"` over grok's snake_case tool vocabulary,
/// and [`SPAWN_TOOL`] a `Task`.
fn grok_tool_detail(tool: &str, args: Option<&Value>) -> ToolDetail {
    if tool == SPAWN_TOOL {
        return ToolDetail::Task;
    }
    crate::source::decoder::generic_keyed_detail(SOURCE_NAME, tool, args)
}

/// A transcript line decodes to nothing, since the hooks carry every activity
/// (the module doc).
pub(crate) fn decode_grok_line(_path: &str, _source: &str, _v: Value) -> Vec<AgentEvent> {
    Vec::new()
}

/// A line decodes to nothing (the module doc), so [`grok_cwd_from_path`] is
/// the cwd source.
pub(crate) fn extract_grok_cwd(_v: &Value) -> Option<PathBuf> {
    None
}

/// grok's spawn tool, by its hook name (`grok/fixtures/subagent-hermetic`).
const SPAWN_TOOL: &str = "spawn_subagent";

/// grok's dir in its home that holds its agent's state.
#[cfg(feature = "native")]
const AGENT_HOST_DIR: &str = "agent-host";

/// The dir in [`AGENT_HOST_DIR`] holding a dir of transcripts per workspace.
#[cfg(feature = "native")]
const PROJECTS_DIR: &str = "projects";

/// The dir that holds each session's own transcript dir.
const TRANSCRIPTS_DIR: &str = "agent-transcripts";

/// A session's own transcript, `agent-transcripts/<id>/<id>.jsonl`. A child's,
/// under its parent's dir, is not one: the parent's `subagent_start` registers
/// the child under that parent, where a first sight of the file would mint it
/// parentless.
pub(crate) fn classify_path(p: &Path) -> PathKind {
    let dir = p.parent();
    let own = p.extension().is_some_and(|e| e == "jsonl")
        && p.file_stem().is_some()
        && p.file_stem() == dir.and_then(Path::file_name)
        && dir.and_then(Path::parent).and_then(Path::file_name)
            == Some(std::ffi::OsStr::new(TRANSCRIPTS_DIR));
    if own {
        PathKind::Session
    } else {
        PathKind::Ignored
    }
}

/// Session id from a transcript path: its stem, every hook's `sessionId`.
pub(crate) fn grok_id_from_path(path: &Path) -> String {
    path.file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// How far a transcript sits below [`AGENT_HOST_DIR`]:
/// `projects/<slug>/agent-transcripts/<id>/<id>.jsonl`.
#[cfg(feature = "native")]
const AGENT_HOST_DEPTH: usize = 5;

/// The dir in [`AGENT_HOST_DIR`] holding a dir of state per session.
#[cfg(feature = "native")]
const SESSIONS_DIR: &str = "sessions";

/// The record of a session in its [`SESSIONS_DIR`] dir.
#[cfg(feature = "native")]
const SESSION_RECORD: &str = "meta.json";

/// A [`SESSION_RECORD`] holds one session's record, so the cap only guards a planted file.
#[cfg(feature = "native")]
const MAX_META_BYTES: u64 = 64 * 1024;

/// The session's cwd: `workspacePaths[0]` of the [`SESSION_RECORD`] grok keeps under
/// `agent-host/sessions/<id>/`. The slug dir above the transcript turns every
/// `/` into `-`, which no decode can undo.
#[cfg(feature = "native")]
pub(crate) fn grok_cwd_from_path(path: &Path) -> Option<PathBuf> {
    let meta = path
        .ancestors()
        .nth(AGENT_HOST_DEPTH)?
        .join(SESSIONS_DIR)
        .join(grok_id_from_path(path))
        .join(SESSION_RECORD);
    let bytes = crate::source::read_bounded_bytes(&meta, MAX_META_BYTES).ok()?;
    let record: Value = serde_json::from_slice(&bytes).ok()?;
    let cwd = record.get("workspacePaths")?.get(0)?.as_str()?;
    (!cwd.is_empty()).then(|| PathBuf::from(cwd))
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
/// because the exposed surface — the transcripts' WATCH ROOT — is opened, not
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
        crate::platform::path_env(HOME_ENV)
            .map(|v| crate::platform::warn_if_relative_override(HOME_ENV, v)),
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

    #[test]
    fn a_relative_grok_home_is_warned_about() {
        let logs = temp_env::with_var(HOME_ENV, Some("rel/grok"), || {
            crate::test_capture::capture_logs(|| {
                assert_eq!(user_grok_home(), Some(PathBuf::from("rel/grok")));
            })
        });
        assert!(logs.contains(HOME_ENV), "{logs}");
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
            "timestamp": "2026-12-13T12:00:00Z"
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
        for (tool, input, shown) in [
            (
                "read_file",
                json!({"target_file": "src/lib.rs"}),
                "read_file: lib.rs",
            ),
            (
                "web_search",
                json!({"query": "pixel art"}),
                "web_search: pixel art",
            ),
            (
                "grep",
                json!({"pattern": "fn ", "path": "src"}),
                "grep: fn ",
            ),
        ] {
            let mut v = payload("pre_tool_use");
            v["toolName"] = json!(tool);
            v["toolInput"] = input;
            assert!(
                matches!(decode(v), AgentEvent::ToolUseStart { detail: Some(d), .. }
                if d.display() == shown),
                "{shown}"
            );
        }
    }

    #[test]
    fn a_new_file_and_an_edit_are_both_edits() {
        for tool in ["write", "search_replace"] {
            let detail = grok_tool_detail(tool, Some(&json!({"file_path": "src/lib.rs"})));
            assert_eq!(detail.kind(), crate::state::ToolKind::Edit, "{tool}");
        }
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

    /// A knowingly-ignored type and an unrecognized one both decode to zero
    /// events, so this tells them apart on the drift breadcrumb. `task_complete`
    /// is a `Notification` naming no call (`10-hooks.md:107`), and
    /// `drift::unknown_event` is undeduped on the hook plane, so leaving it
    /// unmatched would turn each one into a recurring "the wire changed"
    /// warning that `pixtuoid doctor` surfaces.
    #[test]
    fn known_notification_types_stay_silent_while_a_novel_one_breadcrumbs() {
        for known in ["agent_error", "task_complete"] {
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
    fn subagent_start_registers_the_child_under_the_parent_and_labels_it() {
        let mut v = payload("subagent_start");
        v["subagentId"] = json!("0197fa31-child");
        v["subagentType"] = json!("explore");
        v["description"] = json!("map the build");
        let child = AgentId::from_parts(SOURCE_NAME, "0197fa31-child");
        match &decode_all(v)[..] {
            [
                AgentEvent::UserActionResolved {
                    agent_id: answered,
                    by: Resolution::SubagentStarted,
                },
                AgentEvent::SessionStart {
                    agent_id,
                    session_id,
                    parent_id,
                    ..
                },
                AgentEvent::Rename {
                    agent_id: renamed,
                    label,
                },
            ] => {
                assert_eq!(Some(*answered), *parent_id, "its approval was the parent's");
                assert_eq!(*agent_id, child, "child keys on subagentId");
                assert_eq!(session_id, "0197fa31-child");
                assert_eq!(
                    *parent_id,
                    Some(AgentId::from_parts(SOURCE_NAME, "0197fa30-sess")),
                    "parent link from the payload's (parent) sessionId"
                );
                assert_eq!((*renamed, label.as_str()), (child, "map the build"));
            }
            other => panic!(
                "expected the parent's answer, then the child's SessionStart and Rename, got {other:?}"
            ),
        }
    }

    #[test]
    fn a_childs_label_falls_back_to_its_type() {
        let mut v = payload("subagent_start");
        v["subagentId"] = json!("c");
        v["subagentType"] = json!("explore");
        assert!(matches!(decode(v), AgentEvent::Rename { label, .. } if label == "explore"));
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
    fn each_turn_end_report_ends_the_turn_it_names() {
        for event in ["stop", "stop_failure", "stop_cancelled", "subagent_stop"] {
            let mut v = payload(event);
            v["promptId"] = json!("prompt-1");
            assert!(
                matches!(decode_all(v).as_slice(), [AgentEvent::TurnEnd {
                    agent_id,
                    turn: Some(TurnKey::Id(k)),
                }] if *agent_id == AgentId::from_parts(SOURCE_NAME, "0197fa30-sess") && &**k == "prompt-1"),
                "{event}"
            );
        }
    }

    /// The `stop` that fires as the session ends names no turn.
    #[test]
    fn a_report_naming_no_turn_decodes_quietly_to_a_turnless_end() {
        let mut shutdown = payload("stop");
        shutdown["reason"] = json!("shutdown");
        let mut idle = payload("notification");
        idle["notificationType"] = json!("idle_prompt");
        for v in [shutdown, idle] {
            let logs = crate::test_capture::capture_logs(|| {
                assert!(matches!(
                    decode_all(v).as_slice(),
                    [AgentEvent::TurnEnd { turn: None, .. }]
                ));
            });
            assert!(!logs.contains(crate::source::drift::TARGET), "{logs}");
        }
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
        // pre/post_compact are deliberately unregistered.
        for ev in ["pre_compact", "post_compact", "PreToolUse", "bogus"] {
            assert!(
                matches!(
                    test_decode(SOURCE_NAME, &payload(ev)),
                    Err(DecodeError::Unsupported { event, .. }) if event == ev
                ),
                "{ev} must reach refuse_unknown_event"
            );
        }
    }

    const TRANSCRIPT: &str = "/h/.grok/agent-host/projects/Users-dev-proj/agent-transcripts/0197fa30-sess/0197fa30-sess.jsonl";

    #[test]
    fn no_transcript_line_decodes_or_breadcrumbs() {
        for v in [
            json!({"role": "user", "message": {"content": [{"type": "text", "text": "hi"}]}}),
            json!({"role": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "call_1", "name": "Read", "input": {"path": "NOTE.txt"}}
            ]}}),
            json!({"type": "turn_ended", "status": "success"}),
            json!("just a string"),
        ] {
            let quiet = crate::test_capture::capture_logs(|| {
                assert!(decode_grok_line(TRANSCRIPT, SOURCE_NAME, v).is_empty());
            });
            assert!(!quiet.contains(crate::source::drift::TARGET), "{quiet}");
        }
    }

    #[test]
    fn grok_content_never_supplies_a_cwd_so_the_path_deriver_still_runs() {
        // `walk.rs` combines these as `content.or_else(path_deriver)`, so a
        // `Some(empty)` here would SHORT-CIRCUIT `grok_cwd_from_path` and land
        // the slot on the unknown-cwd short reap.
        assert_eq!(extract_grok_cwd(&json!({"cwd": "/Users/dev/proj"})), None);
    }

    #[test]
    fn id_is_the_stem() {
        assert_eq!(grok_id_from_path(Path::new(TRANSCRIPT)), "0197fa30-sess");
    }

    #[test]
    fn the_classifier_takes_only_a_sessions_own_transcript() {
        let own = Path::new(TRANSCRIPT);
        assert_eq!(classify_path(own), PathKind::Session);
        let dir = own.parent().unwrap();
        for other in [
            dir.join("subagents/0197fa31-child/0197fa31-child.jsonl"),
            dir.join("subagents/0197fa31-child.jsonl"),
            dir.join("notes.jsonl"),
            dir.join("0197fa30-sess.json"),
            PathBuf::from("/h/.grok/sessions/%2Fr/prompt_history.jsonl"),
        ] {
            assert_eq!(classify_path(&other), PathKind::Ignored, "{other:?}");
        }
    }

    #[cfg(feature = "native")]
    #[test]
    fn cwd_is_the_sessions_meta_record_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let host = tmp.path().join(".grok").join("agent-host");
        let transcript = host
            .join("projects/Users-dev-my-proj")
            .join(TRANSCRIPTS_DIR)
            .join("0197fa30-sess/0197fa30-sess.jsonl");
        let meta = host.join("sessions/0197fa30-sess/meta.json");
        assert_eq!(grok_cwd_from_path(&transcript), None, "no record");
        std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
        std::fs::write(
            &meta,
            r#"{"sessionId":"0197fa30-sess","workspacePaths":["/Users/dev/my-proj"]}"#,
        )
        .unwrap();
        assert_eq!(
            grok_cwd_from_path(&transcript),
            Some(PathBuf::from("/Users/dev/my-proj"))
        );
        for record in [
            r#"{"workspacePaths":[]}"#,
            r#"{"workspacePaths":[""]}"#,
            "not json",
        ] {
            std::fs::write(&meta, record).unwrap();
            assert_eq!(grok_cwd_from_path(&transcript), None, "{record}");
        }
    }
}
