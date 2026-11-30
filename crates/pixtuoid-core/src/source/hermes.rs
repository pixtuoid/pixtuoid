//! Hermes Agent (Nous Research) source — HOOK-ONLY, via a bundled Python plugin.
//!
//! Hermes runs every local session's turns in one gateway process
//! (`website/docs/user-guide/features/plugins.md:1098`, `:1158` at v0.23.3),
//! whose cwd is its own, shared by every session (`:1160`), and a shell hook's
//! payload names that cwd (`agent/shell_hooks.py:90`, `:103`), so no shell hook
//! can name a session's workspace. The bundled plugin (`install/hermes_plugin.py`)
//! runs in that gateway, reads the workspace from `ctx.session_cwd()`
//! (`plugins.md:1160`), and pipes an allowlisted copy of each event's kwargs into
//! the `pixtuoid-hook` shim:
//!
//! ```json
//! {"hook_event_name":"pre_tool_call","cwd":"/repo","_pid":43677,"session_id":"local-…","tool_name":"read_file","tool_call_id":"call_…","args":{"path":"NOTE.txt"}}
//! ```
//!
//! Keyed on `session_id`, not the workspace: cwd-keying would merge two
//! sessions in one project. A delegated child is a session of its own, whose
//! hooks carry its own `session_id`; the parent's `subagent_start` names it as
//! `child_session_id` beside `parent_session_id`
//! (`hermes/fixtures/subagent-hermetic`), so it nests. The payload
//! (`hermes/fixtures/tool-run-hermetic`) reuses CC's `hook_event_name` field
//! NAME with snake_case VALUES
//! alien to the shared CC-shaped arms, so the decoder is
//! `HookDecoding::ClaimsAll`: it claims EVERY event.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::AgentId;
use crate::source::decoder::Hook;
use crate::source::decoder::{
    DecodeResult as Result, MAX_DECODED_FIELD_CHARS, ellipsize, generic_keyed_detail, non_empty,
    required, required_or_err,
};
use crate::source::registry::{
    ChildEndInference, Envelope, FocusChannel, HookDecoding, HookObject, Hyphen, SessionField,
    SourceCaps, SourceDescriptor, SourceKind,
};
use crate::source::{AgentEvent, RequestKeys, ToolDetail};

/// The Hermes CLI source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "hermes";

pub(crate) const DESCRIPTOR: SourceDescriptor = SourceDescriptor {
    name: SOURCE_NAME,
    display_name: "Hermes Agent",
    label_prefix: "hm",
    verified_version: "0.23.5",
    version_probe: Some(&["hermes", "--version"]),
    version_hyphen: Hyphen::Prerelease,
    home_env: Some("HERMES_HOME"),
    kind: SourceKind::Agent {
        transcript: None,
        hook: Some(HookDecoding::ClaimsAll {
            envelope: ENVELOPE,
            decode: decode_hermes_hook_payload,
            fired_elsewhere: None,
        }),
        caps: SourceCaps {
            // `on_session_finalize` when the gateway finalizes a session, a killed
            // viewer's once its orphan grace passes (`gateway/session_viewer_close.py:211-215`
            // at v0.23.3), else the gateway's death. NOT `on_session_end`, which
            // despite the name is a TURN boundary
            // (`website/docs/user-guide/features/hooks.md:476-477` at v0.23.3).
            exits_can_go_unseen: false,
            // `on_session_end` carries an `Identity` and fires at each turn's
            // finalization (`website/docs/user-guide/features/hooks.md:476` at
            // v0.23.3), in the gateway every turn runs in (the module doc).
            re_registers_each_turn: true,
            // A child is parented by its `subagent_start` before it runs, so its
            // own hooks keep the parent fresh (`scope::refresh_lineage`).
            delegations_are_hook_silent: false,
            // An interactive session's top-level delegation can return its handle
            // while its children run on (`run_agent.py:1399-1402` at v0.23.3); a
            // one-shot joins them. Either way each child's
            // `subagent_stop` ends it (`tools/delegate_tool_results.py:361-391`,
            // on the path a joined and a background run share,
            // `tools/delegate_tool_dispatch.py:222-226`, both at v0.23.3).
            child_end_inference: ChildEndInference::None,
            child_hooks_unnamed: false,
            brackets_turns: false,
        },
        // The plugin stamps the gateway's pid, which every session shares and no
        // window owns (`install/hermes_plugin.py`).
        focus: FocusChannel::ServerStamp,
    },
    #[cfg(feature = "native")]
    native: crate::source::registry::Native {
        root: Some(hermes_home),
        focus_probe: None,
    },
};

/// The Hermes home dir (`config.yaml` lives directly in it), mirroring hermes's
/// own `get_process_hermes_home` (`hermes_constants.py:237-246`, `:46-58` at
/// v0.22.5): `HERMES_HOME` STRIPPED and, when what's left is non-empty, expanded
/// as `expand_home` does — even for a dir that does not exist, unlike Codex's
/// exists-check — else the PLATFORM-NATIVE default, which is
/// `%LOCALAPPDATA%\hermes` on Windows and only elsewhere `<user_home>/.hermes`,
/// with `HERMES_DATA_DIR_SUFFIX` appended literally
/// (`website/docs/reference/environment-variables.md:894`).
///
/// Hermes PROFILES are applied out-of-band and are deliberately not mirrored:
/// each CLI's resolver is mirrored on its OWN axes, never a generic union.
pub fn hermes_home() -> Option<PathBuf> {
    let raw = crate::platform::path_env_trimmed("HERMES_HOME");
    let from_env = raw.is_some();
    let dir = resolve_hermes_home(raw, cfg!(windows), &|name: &str| std::env::var_os(name))?;
    // Only the ENV branch may be blamed on HERMES_HOME. A relative DEFAULT comes
    // from HOME/LOCALAPPDATA, and naming an unset var as the cause sends the
    // reader chasing the wrong one (#881 review).
    Some(if from_env {
        crate::platform::warn_if_relative_override("HERMES_HOME", dir)
    } else {
        dir
    })
}

/// Pure precedence core, separated so the Windows arm is unit-testable on any
/// host: `HERMES_HOME` arrives trimmed from the read boundary, and `var` reads
/// every other variable as `std::env::var_os` does.
fn resolve_hermes_home(
    hermes_home_env: Option<PathBuf>,
    windows: bool,
    var: &dyn Fn(&str) -> Option<OsString>,
) -> Option<PathBuf> {
    if let Some(h) = hermes_home_env {
        return Some(match h.to_str() {
            Some(raw) => expand_home(raw, windows, var),
            None => h,
        });
    }
    let (base, mut leaf) = if windows {
        let local = var("LOCALAPPDATA").and_then(crate::platform::trimmed_path);
        let base = match local {
            Some(l) => l,
            None => python_home(true, var)?.join("AppData").join("Local"),
        };
        (base, OsString::from("hermes"))
    } else {
        (python_home(false, var)?, OsString::from(".hermes"))
    };
    leaf.push(var("HERMES_DATA_DIR_SUFFIX").unwrap_or_default());
    Some(base.join(leaf))
}

/// `os.path.expanduser(os.path.expandvars(raw))`, hermes's expansion of
/// `HERMES_HOME` (`hermes_constants.py:46-48` at v0.22.5), in the host's flavour:
/// CPython 3.14.8's `Lib/posixpath.py:229-334` or `Lib/ntpath.py:345-468`. On
/// Unix, where Python asks the passwd database, which this mirror doesn't read,
/// a `~user` and a `~` with no `HOME` stay as written. A variable whose value is
/// not UTF-8 stays as its reference.
fn expand_home(raw: &str, windows: bool, var: &dyn Fn(&str) -> Option<OsString>) -> PathBuf {
    let text = |name: &str| {
        var(name)
            .filter(|_| !name.is_empty())
            .and_then(|v| v.into_string().ok())
    };
    let expanded = expandvars(raw, windows, &text);
    let Some(tail) = expanded.strip_prefix('~') else {
        return expanded.into();
    };
    let (user, rest) = tail.split_at(
        tail.find(|c| c == '/' || (windows && c == '\\'))
            .unwrap_or(tail.len()),
    );
    let Some(home) = python_home(windows, var) else {
        return expanded.into();
    };
    let home = match (user, windows) {
        ("", _) => home.into_os_string(),
        (_, true) => match nt_user_home(home, user, text("USERNAME").as_deref()) {
            Some(home) => home,
            None => return expanded.into(),
        },
        (_, false) => return expanded.into(),
    };
    let mut out = home;
    out.push(rest);
    out.into()
}

/// `ntpath.expanduser`'s guess at `user`'s home (`Lib/ntpath.py:370-384` at
/// v3.14.8): the `current` user's own `home`, else the profile beside it when
/// `home` is named for `current`.
fn nt_user_home(home: PathBuf, user: &str, current: Option<&str>) -> Option<OsString> {
    if current == Some(user) {
        return Some(home.into_os_string());
    }
    let home = home.to_str()?;
    let is_sep = |c: char| c == '\\' || c == '/';
    // The drive and root `dirname` keeps whole. A UNC share stays in `rest`, where
    // the split lands as `ntpath`'s unless `home` is the share itself.
    let root = match home.as_bytes() {
        [_, b':', sep, ..] if is_sep(char::from(*sep)) => 3,
        [_, b':', ..] => 2,
        [sep, ..] if is_sep(char::from(*sep)) => 1,
        _ => 0,
    };
    let (root, rest) = home.split_at(root);
    let (head, name) = rest.split_at(rest.rfind(is_sep).map_or(0, |at| at + 1));
    if Some(name) != current {
        return None;
    }
    let head = head.trim_end_matches(is_sep);
    let sep = if head.is_empty() { "" } else { "\\" };
    Some(format!("{root}{head}{sep}{user}").into())
}

/// The `$NAME` and `${NAME}` references in `path` — and on Windows `%NAME%`,
/// `%%`, `$$` and single-quoted runs — replaced as Python's `expandvars` replaces
/// them: an unknown or unterminated reference stays as written.
fn expandvars(path: &str, windows: bool, text: &dyn Fn(&str) -> Option<String>) -> String {
    let specials: &[char] = if windows { &['$', '%', '\''] } else { &['$'] };
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(at) = rest.find(specials) {
        out.push_str(&rest[..at]);
        let here = &rest[at..];
        let after = &here[1..];
        // The reference's length, and what replaces it.
        let (len, value) = match here.as_bytes()[0] {
            b'\'' => (after.find('\'').map_or(here.len(), |c| c + 2), None),
            b'%' => match after.find('%') {
                Some(0) => (2, Some("%".to_owned())),
                Some(c) => (c + 2, text(&after[..c])),
                None => (here.len(), None),
            },
            _ if windows && after.starts_with('$') => (2, Some("$".to_owned())),
            _ => match after.strip_prefix('{') {
                Some(body) => match body.find('}') {
                    Some(c) => (c + 3, text(&body[..c])),
                    None => (here.len(), None),
                },
                None => {
                    let name = after
                        .bytes()
                        .take_while(|&b| {
                            b.is_ascii_alphanumeric() || b == b'_' || (windows && b == b'-')
                        })
                        .count();
                    (name + 1, (name > 0).then(|| text(&after[..name])).flatten())
                }
            },
        };
        out.push_str(value.as_deref().unwrap_or(&here[..len]));
        rest = &here[len..];
    }
    out.push_str(rest);
    out
}

/// `Path.home()`, Python's `os.path.expanduser("~")`: `USERPROFILE`, else
/// `HOMEDRIVE` + `HOMEPATH`, on Windows; `HOME` elsewhere, `/` when it is empty.
fn python_home(windows: bool, var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if windows {
        if let Some(profile) = var("USERPROFILE") {
            return Some(profile.into());
        }
        let path = var("HOMEPATH")?;
        let mut home = var("HOMEDRIVE").unwrap_or_default();
        home.push(path);
        return Some(home.into());
    }
    let home = var("HOME")?;
    Some(if home.is_empty() {
        "/".into()
    } else {
        home.into()
    })
}

const ON_SESSION_START: &str = "on_session_start";
const PRE_TOOL_CALL: &str = "pre_tool_call";
const PRE_APPROVAL_REQUEST: &str = "pre_approval_request";
const POST_TOOL_CALL: &str = "post_tool_call";
const ON_SESSION_END: &str = "on_session_end";
const ON_SESSION_FINALIZE: &str = "on_session_finalize";
const SUBAGENT_START: &str = "subagent_start";
const SUBAGENT_STOP: &str = "subagent_stop";

/// The fields a delegation's hooks name its two sessions in, where no
/// `session_id` rides (`website/docs/user-guide/features/hooks.md:484-485` at
/// v0.23.3).
const PARENT_SESSION_ID: &str = "parent_session_id";
const CHILD_SESSION_ID: &str = "child_session_id";

/// The subagent dispatch tool (`tools/delegate_tool.py:1000` at v0.23.3).
const DISPATCH_TOOL: &str = "delegate_task";

/// The events this decoder turns into events. Pinned to its arms by
/// `every_exported_set_is_exactly_its_dispatch_arms`, and to what the plugin
/// registers by its selftest, through `the_plugin_contract_is_the_committed_file`.
#[cfg(any(test, feature = "harness"))]
#[doc(hidden)]
pub const DECODED_EVENTS: &[&str] = &[
    ON_SESSION_START,
    PRE_TOOL_CALL,
    PRE_APPROVAL_REQUEST,
    POST_TOOL_CALL,
    ON_SESSION_END,
    ON_SESSION_FINALIZE,
    SUBAGENT_START,
    SUBAGENT_STOP,
];

/// The events hermes fires once the turn of the session they key on is over,
/// where `ctx.session_cwd()` names no cwd of that session's
/// (`website/docs/user-guide/features/plugins.md:1160` at v0.23.3): the gateway
/// finalizes a session at its viewer's close or its own stop, and a child's stop
/// fires once its run returned (`tools/delegate_tool_dispatch.py:222-242` at
/// v0.23.3). The plugin sends them no cwd, and no arm reads one:
/// `only_an_event_inside_a_turn_reads_the_cwd`.
#[cfg(any(test, feature = "harness"))]
#[doc(hidden)]
pub const OUTSIDE_A_TURN: &[&str] = &[ON_SESSION_FINALIZE, SUBAGENT_STOP];

/// Every payload field the decoder reads but the event's name, pinned by
/// `every_decoded_field_is_read`.
/// The plugin sends these and `args` cut to [`DETAIL_KEYS`], nothing more of
/// hermes's kwargs, which its selftest holds it to through
/// `the_plugin_contract_is_the_committed_file`.
#[cfg(any(test, feature = "harness"))]
#[doc(hidden)]
pub const DECODED_FIELDS: &[&str] = &[
    ENVELOPE.session_field.field,
    "cwd",
    "tool_name",
    "tool_call_id",
    "description",
    "model",
    PARENT_SESSION_ID,
    CHILD_SESSION_ID,
];

/// The `args` keys a tool's detail is read from.
const KEYS: &[&str] = &["command", "file_path", "path", "pattern", "url"];

/// [`KEYS`], for the plugin's pin.
#[cfg(any(test, feature = "harness"))]
#[doc(hidden)]
pub const DETAIL_KEYS: &[&str] = KEYS;

/// Where the plugin's payload names its event and session.
const ENVELOPE: Envelope = Envelope {
    event_field: "hook_event_name",
    session_field: SessionField {
        within: None,
        field: "session_id",
    },
};

/// Decode one Hermes plugin payload (already identified by
/// `_pixtuoid_source == "hermes"`); an event outside the plugin's forward set
/// has no arm.
///
/// The activity arms prepend an [`AgentEvent::Identity`] because Hermes is HOOK-ONLY:
/// the identity is the one claim that registers a session first seen mid-turn.
///
/// # Errors
///
/// If the payload lacks the session it keys on, `session_id` or a delegation's
/// [`CHILD_SESSION_ID`], or a delegation's start lacks its [`PARENT_SESSION_ID`].
pub(crate) fn decode_hermes_hook_payload(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    let (obj, event) = (hook.obj, hook.event);
    let named =
        |key: &'static str| required_or_err(SOURCE_NAME, Some(event), key, |k| field(obj, k));
    // A delegation's hooks are its child's.
    let session_id = if matches!(event, SUBAGENT_START | SUBAGENT_STOP) {
        named(CHILD_SESSION_ID)?
    } else {
        hook.session()?
    };
    let agent_id = AgentId::from_parts(SOURCE_NAME, session_id);
    let cwd = field(obj, "cwd");
    let start = |parent_id| AgentEvent::SessionStart {
        agent_id,
        source: SOURCE_NAME.to_string(),
        session_id: session_id.to_string(),
        cwd: cwd.unwrap_or_default().into(),
        parent_id,
    };
    let identity =
        || AgentEvent::identity(agent_id, SOURCE_NAME, session_id, cwd.map(PathBuf::from));
    // A call's start, its approval wait and its end each carry it
    // (`_CallIds` at `model_tools.py:668`, `tools/approval_context.py:67` at v0.23.3),
    // so a wait names the call whose end clears it.
    let tool_use_id = || field(obj, "tool_call_id").map(String::from);

    let mut evs = match event {
        ON_SESSION_START => vec![start(None)],
        PRE_TOOL_CALL => {
            let tool = required(SOURCE_NAME, event, "tool_name", |k| field(obj, k)).unwrap_or("?");
            vec![
                identity(),
                AgentEvent::ToolUseStart {
                    agent_id,
                    tool_use_id: tool_use_id(),
                    detail: Some(if tool == DISPATCH_TOOL {
                        ToolDetail::Task
                    } else {
                        generic_keyed_detail(tool, obj.get("args"), KEYS)
                    }),
                    copy_id: None,
                },
            ]
        }
        POST_TOOL_CALL => vec![
            identity(),
            AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id: tool_use_id(),
            },
        ],
        // The gate's WHY rides `description` (`website/docs/user-guide/features/hooks.md:490`
        // at v0.23.3).
        PRE_APPROVAL_REQUEST => {
            let reason = field(obj, "description")
                .map(|d| ellipsize(d, MAX_DECODED_FIELD_CHARS))
                .unwrap_or_else(|| "permission".to_string());
            vec![
                identity(),
                AgentEvent::user_action_request(
                    agent_id,
                    Some(reason),
                    RequestKeys {
                        tool_use_id: tool_use_id(),
                        ..RequestKeys::default()
                    },
                ),
            ]
        }
        // THE session end, as `on_session_end` is not: `finalize_session` closes the
        // Relay conversation under the same `session_id` (`hermes_cli/lifecycle.py:99-111`
        // at v0.23.3). The gateway fires it when a session's last viewer closes it
        // (`gateway/session_viewer_close.py:1-7`) or it stops mid-turn
        // (`gateway/run_shutdown.py:1166-1173`, both at v0.23.3); a one-shot
        // session idle at the stop gets none, and ends with the gateway's pid.
        ON_SESSION_FINALIZE => vec![AgentEvent::SessionEnd {
            agent_id,
            as_child: false,
        }],
        // A TURN boundary, not the session's end: it fires "at each turn
        // finalization" (`website/docs/user-guide/features/hooks.md:476` at v0.23.3). Mapping it
        // to SessionEnd walked the agent out of the office at every turn.
        //
        // An ACTIVITY arm, so it takes that class's Identity with it: for a
        // tool-less chat turn this is the ONLY event the session emits, and a
        // daemon attaching mid-session would otherwise not see the session
        // until the next tool call.
        ON_SESSION_END => vec![identity(), AgentEvent::turn_end(agent_id)],
        // Fired as the child is built, before it runs, on the thread that
        // dispatched it (`tools/delegate_tool.py:394-402`, `:512` at v0.23.3), so
        // the cwd is the parent's. A fresh child starts in it
        // (`tools/delegate_tool_child_run.py:886-899`); a continued child resumes
        // at its own last cwd (`:892-894`) and an isolated one runs in its
        // worktree (`:461-476`), yet either keeps the parent's for its life: its
        // own hooks name the session cwd its run's context copies from the
        // parent's turn (`:1021`, `hermes_cli/plugin_session.py:44-51`, all at
        // v0.23.3), and `backfill_cwd` is first-wins. Accepted, as grok's is.
        SUBAGENT_START => vec![start(Some(AgentId::from_parts(
            SOURCE_NAME,
            named(PARENT_SESSION_ID)?,
        )))],
        SUBAGENT_STOP => vec![AgentEvent::SessionEnd {
            agent_id,
            as_child: true,
        }],
        _ => return Ok(None),
    };
    // Only the session events carry it (`website/docs/user-guide/features/hooks.md:474`,
    // `:476` at v0.23.3), so an event without one must not clear it.
    evs.extend(AgentEvent::model_info(agent_id, field(obj, "model"), None));
    Ok(Some(evs))
}

/// The non-empty string at top-level `name`.
fn field<'o>(obj: &'o HookObject, name: &'static str) -> Option<&'o str> {
    // The plugin sends only the listed fields, so a read missing from the list
    // would see nothing in production while an inline test payload passes.
    #[cfg(test)]
    assert!(
        DECODED_FIELDS.contains(&name),
        "{name} is not in DECODED_FIELDS"
    );
    non_empty(obj, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::decoder::test_decode;
    use serde_json::{Value, json};

    fn decode_all(v: Value) -> Vec<AgentEvent> {
        test_decode(SOURCE_NAME, &v).expect("decodes")
    }

    fn decode(v: Value) -> AgentEvent {
        decode_all(v).pop().expect("at least one event")
    }

    #[test]
    fn session_id_distinguishes_two_sessions_in_one_workspace() {
        let a = decode(
            json!({"hook_event_name": "on_session_start", "session_id": "A", "cwd": "/repo"}),
        );
        let b = decode(
            json!({"hook_event_name": "on_session_start", "session_id": "B", "cwd": "/repo"}),
        );
        assert_ne!(
            a.agent_id(),
            b.agent_id(),
            "two sessions in one repo must be distinct"
        );
    }

    /// No key is guessed: a workspace-keyed slot would merge two sessions, and
    /// the cwd is not the session's identity.
    #[test]
    fn a_payload_without_a_session_id_is_an_error_never_keyed_on_its_cwd() {
        for ev in DECODED_EVENTS {
            for payload in [
                json!({"hook_event_name": ev, "cwd": "/Users/dev/proj"}),
                json!({"hook_event_name": ev, "session_id": "", "cwd": "/Users/dev/proj"}),
            ] {
                assert!(test_decode(SOURCE_NAME, &payload).is_err(), "{payload}");
            }
        }
    }

    #[test]
    fn the_session_cwd_names_the_workspace_and_an_empty_one_names_none() {
        let start = decode(
            json!({"hook_event_name": "on_session_start", "session_id": "s", "cwd": "/repo"}),
        );
        assert!(
            matches!(&start, AgentEvent::SessionStart { cwd, .. } if cwd == &PathBuf::from("/repo")),
            "{start:?}"
        );
        let with = decode_all(
            json!({"hook_event_name": "post_tool_call", "session_id": "s",
            "cwd": "/repo"}),
        );
        let without = decode_all(
            json!({"hook_event_name": "post_tool_call", "session_id": "s",
            "cwd": ""}),
        );
        assert!(
            matches!(&with[0], AgentEvent::Identity { cwd: Some(c), .. } if c == &PathBuf::from("/repo")),
            "{with:?}"
        );
        assert!(
            matches!(&without[0], AgentEvent::Identity { cwd: None, .. }),
            "{without:?}"
        );
    }

    #[test]
    fn a_calls_start_wait_and_end_name_it_and_its_start_names_the_tool() {
        let id = |ev: &str| {
            decode(
                json!({"hook_event_name": ev, "session_id": "s", "cwd": "/repo",
                "tool_name": "read_file", "tool_call_id": "call_1",
                "args": {"path": "NOTE.txt"}, "description": "recursive delete"}),
            )
        };
        let start = id("pre_tool_call");
        let AgentEvent::ToolUseStart {
            tool_use_id,
            detail: Some(detail),
            ..
        } = &start
        else {
            panic!("{start:?}");
        };
        assert_eq!(tool_use_id.as_deref(), Some("call_1"));
        assert!(detail.display().contains("NOTE.txt"), "{detail:?}");
        assert!(
            matches!(id("pre_approval_request"), AgentEvent::UserActionRequest {
            tool_use_id: Some(t), reason: Some(r), .. } if t == "call_1" && r == "recursive delete")
        );
        assert!(matches!(id("post_tool_call"), AgentEvent::ToolUseEnd {
            tool_use_id: Some(t), .. } if t == "call_1"));
    }

    /// The name says session; upstream's emitter and payload say TURN. Mapping it
    /// to `SessionEnd` swept the slot at every turn boundary — hermes was invisible
    /// while the user read or typed.
    #[test]
    fn on_session_end_is_a_turn_boundary_not_the_sessions_end() {
        let evs = decode_all(
            json!({"hook_event_name": "on_session_end", "session_id": "s",
            "cwd": "/r", "model": "hermetic"}),
        );
        assert!(
            evs.iter().any(|e| matches!(e, AgentEvent::TurnEnd { .. })),
            "{evs:?}"
        );
        assert!(
            evs.iter().any(
                |e| matches!(e, AgentEvent::ModelInfo { model: Some(m), .. } if m == "hermetic")
            ),
            "{evs:?}"
        );
    }

    /// The shape no capture shows: a recorded run ends its only turn and its
    /// session together (`hermes/fixtures/permission-hermetic`).
    #[test]
    fn a_second_turn_in_one_session_does_not_end_the_session() {
        let sid = "sess-multi";
        let mut evs = Vec::new();
        for name in [
            "on_session_start",
            "pre_tool_call",
            "post_tool_call",
            "on_session_end",
            "pre_tool_call",
            "post_tool_call",
            "on_session_end",
        ] {
            evs.extend(
                test_decode(
                    SOURCE_NAME,
                    &json!({"hook_event_name": name, "session_id": sid, "cwd": "/r"}),
                )
                .expect("decodes"),
            );
        }
        let ids: std::collections::BTreeSet<_> = evs.iter().map(AgentEvent::agent_id).collect();
        assert_eq!(ids.len(), 1, "one session must stay one AgentId");
        assert_eq!(
            evs.iter()
                .filter(|e| matches!(e, AgentEvent::SessionEnd { .. }))
                .count(),
            0,
            "a turn boundary must not end the session: {evs:?}"
        );
    }

    /// The child's own hooks key on the session its start names, so they land
    /// on the slot it registers under its parent.
    #[test]
    fn a_subagent_start_registers_the_child_its_own_hooks_key_on_under_its_parent() {
        let start = decode_all(json!({"hook_event_name": "subagent_start",
            "parent_session_id": "p", "child_session_id": "c", "cwd": "/repo"}));
        let child_call = decode(json!({"hook_event_name": "pre_tool_call",
            "session_id": "c", "cwd": "/repo", "tool_name": "read_file"}));
        assert_eq!(
            start,
            [AgentEvent::SessionStart {
                agent_id: child_call.agent_id(),
                source: SOURCE_NAME.into(),
                session_id: "c".into(),
                cwd: "/repo".into(),
                parent_id: Some(AgentId::from_parts(SOURCE_NAME, "p")),
            }]
        );
    }

    /// Degraded to no parent, the child would register as a root.
    #[test]
    fn a_subagent_start_naming_no_parent_is_an_error() {
        for parent in [json!(null), json!("")] {
            let payload = json!({"hook_event_name": "subagent_start",
                "parent_session_id": parent, "child_session_id": "c", "cwd": "/repo"});
            assert!(test_decode(SOURCE_NAME, &payload).is_err(), "{payload}");
        }
    }

    #[test]
    fn a_subagent_stop_ends_the_child_alone() {
        let stop = decode_all(json!({"hook_event_name": "subagent_stop",
            "parent_session_id": "p", "child_session_id": "c"}));
        assert_eq!(
            stop,
            [AgentEvent::SessionEnd {
                agent_id: AgentId::from_parts(SOURCE_NAME, "c"),
                as_child: true,
            }]
        );
    }

    #[test]
    fn an_event_the_plugin_never_forwards_bails() {
        for ev in ["pre_message", "on_session_reset", "Bogus"] {
            assert!(
                test_decode(
                    SOURCE_NAME,
                    &json!({"hook_event_name": ev, "session_id": "s", "cwd": "/r"})
                )
                .is_err(),
                "{ev} must bail (not forwarded, must not decode silently)"
            );
        }
    }

    /// [`field`]'s assertion holds every read but the session's to the list;
    /// this holds every listed field to a read, by blanking it.
    #[test]
    fn every_decoded_field_is_read() {
        let full = json!({"session_id": "s", "cwd": "/r", "tool_name": "terminal",
            "tool_call_id": "c", "description": "why", "model": "m",
            "parent_session_id": "p", "child_session_id": "k"});
        let decoded = |ev: &str, payload: &Value| {
            let mut payload = payload.clone();
            payload["hook_event_name"] = json!(ev);
            format!("{:?}", test_decode(SOURCE_NAME, &payload))
        };
        for name in DECODED_FIELDS {
            let mut blanked = full.clone();
            blanked[*name] = json!("");
            assert!(
                DECODED_EVENTS
                    .iter()
                    .any(|ev| decoded(ev, &full) != decoded(ev, &blanked)),
                "{name} is in DECODED_FIELDS, but no event reads it"
            );
        }
    }

    /// A cwd outside a turn is not the session's, so it registers nothing.
    #[test]
    fn only_an_event_inside_a_turn_reads_the_cwd() {
        for ev in DECODED_EVENTS {
            let decoded = |payload: Value| format!("{:?}", decode_all(payload));
            let with = decoded(
                json!({"hook_event_name": ev, "session_id": "s", "cwd": "/repo",
                "parent_session_id": "p", "child_session_id": "c"}),
            );
            let without = decoded(json!({"hook_event_name": ev, "session_id": "s",
                "parent_session_id": "p", "child_session_id": "c"}));
            assert_eq!(with == without, OUTSIDE_A_TURN.contains(ev), "{ev}");
        }
        let finalize = decode_all(json!({"hook_event_name": "on_session_finalize",
            "session_id": "s", "cwd": "/repo"}));
        assert!(
            matches!(finalize[..], [AgentEvent::SessionEnd { .. }]),
            "{finalize:?}"
        );
    }

    #[test]
    fn malformed_payloads_are_errors() {
        assert!(test_decode(SOURCE_NAME, &json!({"session_id": "s", "cwd": "/r"})).is_err());
    }

    /// An UNSET `HERMES_HOME` must never be blamed for a relative default: the
    /// default is derived from HOME/LOCALAPPDATA, so naming the wrong variable
    /// sends the reader chasing a var they never set (#881 review).
    #[test]
    fn an_unset_hermes_home_is_never_named_as_the_cause_of_a_relative_default() {
        // A relative HOME makes the DERIVED default relative, with no override set.
        let relative_home = [
            ("HOME", Some("relative-home")),
            ("USERPROFILE", Some("relative-home")),
        ];
        temp_env::with_vars(relative_home, || {
            let quiet = temp_env::with_var_unset("HERMES_HOME", || {
                crate::test_capture::capture_logs(|| {
                    let _ = hermes_home();
                })
            });
            assert!(
                !quiet.contains("HERMES_HOME"),
                "an unset HERMES_HOME must not be named as the cause:\n{quiet}"
            );

            // Positive control: the ENV branch still warns, or the gate is inert.
            let loud = temp_env::with_var("HERMES_HOME", Some("rel/hm"), || {
                crate::test_capture::capture_logs(|| {
                    let _ = hermes_home();
                })
            });
            assert!(
                loud.contains("HERMES_HOME"),
                "a RELATIVE HERMES_HOME must still warn:\n{loud}"
            );
        });
    }

    /// `hermes_home` must read through the TRIMMING twin: upstream applies
    /// `os.environ.get(K, "").strip()` (`hermes_constants.py:245` at v0.22.5), so
    /// a padded override IS the stripped path. Nothing else pins that binding — swap `path_env_trimmed` for
    /// `path_env` in `hermes_home()` and every other test still passes.
    #[test]
    fn hermes_home_strips_a_padded_env_override_like_upstream() {
        let got = temp_env::with_var("HERMES_HOME", Some("  /custom/hm  "), hermes_home);

        assert_eq!(got, Some(PathBuf::from("/custom/hm")));
    }

    /// Each variable an env map names, as `std::env::var_os` would hand it over.
    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| OsString::from(v))
        }
    }

    fn home(raw: Option<&str>, windows: bool, pairs: &[(&str, &str)]) -> Option<PathBuf> {
        resolve_hermes_home(raw.map(PathBuf::from), windows, &env(pairs))
    }

    /// Each case's expected value is CPython 3.14.8's `posixpath.expanduser(
    /// posixpath.expandvars(raw))` under the same environment.
    #[test]
    fn hermes_home_expands_its_variables_as_posix_python_does() {
        let vars = [("HOME", "/home/u"), ("A", "/srv/a")];
        for (raw, want) in [
            ("$A/h", "/srv/a/h"),
            ("${A}/h", "/srv/a/h"),
            ("$NOPE/h", "$NOPE/h"),
            ("${A/h", "${A/h"),
            ("${}/h", "${}/h"),
            ("a$/h", "a$/h"),
            ("$A-B/h", "/srv/a-B/h"),
            ("%A%/h", "%A%/h"),
        ] {
            assert_eq!(
                home(Some(raw), false, &vars),
                Some(PathBuf::from(want)),
                "{raw}"
            );
        }
    }

    /// As above, against CPython 3.14.8's `ntpath`, which also reads `%NAME%`,
    /// takes `-` in a `$NAME`, escapes `%%` and `$$`, and expands nothing in quotes.
    #[test]
    fn hermes_home_expands_its_variables_as_windows_python_does() {
        let vars = [
            ("USERPROFILE", r"C:\Users\ada"),
            ("A", r"D:\a"),
            ("A-B", r"D:\ab"),
        ];
        for (raw, want) in [
            (r"%A%\h", r"D:\a\h"),
            (r"$A\h", r"D:\a\h"),
            (r"${A}\h", r"D:\a\h"),
            (r"%NOPE%\h", r"%NOPE%\h"),
            (r"%NOPE\h", r"%NOPE\h"),
            (r"100%%\h", r"100%\h"),
            ("a$$b", "a$b"),
            (r"'$A'\h", r"'$A'\h"),
            (r"$A-B\h", r"D:\ab\h"),
        ] {
            assert_eq!(
                home(Some(raw), true, &vars),
                Some(PathBuf::from(want)),
                "{raw}"
            );
        }
    }

    /// Only a leading `~` alone is the user's home; a `~user`, and a `~` with no
    /// `HOME`, need the passwd database `expand_home` doesn't read, so they stay as written.
    #[test]
    fn hermes_home_expands_a_leading_tilde_as_posix_python_does() {
        let with =
            |home_var: &str, raw: &str| home(Some(raw), false, &[("HOME", home_var), ("X", "~/a")]);
        assert_eq!(with("/home/u", "~/h"), Some(PathBuf::from("/home/u/h")));
        assert_eq!(with("/home/u/", "~"), Some(PathBuf::from("/home/u")));
        assert_eq!(with("", "~"), Some(PathBuf::from("/")));
        assert_eq!(with("", "~/h"), Some(PathBuf::from("/h")));
        assert_eq!(
            with("/home/u", "$X/h"),
            Some(PathBuf::from("/home/u/a/h")),
            "a variable's leading `~` expands too: expandvars runs first"
        );
        assert_eq!(with("/home/u", "/x/~/h"), Some(PathBuf::from("/x/~/h")));
        assert_eq!(with("/home/u", "~ada/h"), Some(PathBuf::from("~ada/h")));
        assert_eq!(home(Some("~/h"), false, &[]), Some(PathBuf::from("~/h")));
    }

    #[test]
    fn hermes_home_expands_a_leading_tilde_as_windows_python_does() {
        let profile = [("USERPROFILE", r"C:\Users\ada"), ("USERNAME", "ada")];
        assert_eq!(
            home(Some(r"~\h"), true, &profile),
            Some(PathBuf::from(r"C:\Users\ada\h"))
        );
        assert_eq!(
            home(Some("~/h"), true, &profile),
            Some(PathBuf::from(r"C:\Users\ada/h"))
        );
        assert_eq!(
            home(
                Some(r"~\h"),
                true,
                &[("HOMEDRIVE", "C:"), ("HOMEPATH", r"\Users\ada")]
            ),
            Some(PathBuf::from(r"C:\Users\ada\h")),
            "with no USERPROFILE, HOMEDRIVE + HOMEPATH"
        );
        assert_eq!(home(Some(r"~\h"), true, &[]), Some(PathBuf::from(r"~\h")));
        for (raw, vars, want) in [
            (r"~bob\h", &profile, r"C:\Users\bob\h"),
            (r"~ada\h", &profile, r"C:\Users\ada\h"),
            (
                r"~bob\h",
                &[("USERPROFILE", r"C:\ada"), ("USERNAME", "ada")],
                r"C:\bob\h",
            ),
            (
                r"~bob\h",
                &[("USERPROFILE", r"\\srv\share\ada"), ("USERNAME", "ada")],
                r"\\srv\share\bob\h",
            ),
            (
                r"~bob\h",
                &[("USERPROFILE", r"C:\Users\ada"), ("USERNAME", "zed")],
                r"~bob\h",
            ),
        ] {
            assert_eq!(
                home(Some(raw), true, vars),
                Some(PathBuf::from(want)),
                "{raw} {vars:?}"
            );
        }
    }

    /// `<home>/.hermes`, suffixed literally by `HERMES_DATA_DIR_SUFFIX`, which an
    /// explicit `HERMES_HOME` never takes.
    #[test]
    fn hermes_home_off_windows_is_dot_hermes_with_its_data_dir_suffix() {
        let vars = [
            ("HOME", "/home/u"),
            ("HERMES_DATA_DIR_SUFFIX", "-channel-build-canary"),
        ];
        assert_eq!(
            home(None, false, &vars),
            Some(PathBuf::from("/home/u").join(".hermes-channel-build-canary"))
        );
        assert_eq!(
            home(None, false, &[("HOME", "/home/u")]),
            Some(PathBuf::from("/home/u").join(".hermes"))
        );
        assert_eq!(
            home(Some("/custom/hm"), false, &vars),
            Some(PathBuf::from("/custom/hm"))
        );
        assert_eq!(home(None, false, &[]), None);
    }

    /// `%LOCALAPPDATA%\hermes`, NOT `<home>/.hermes` — the generic answer wrote
    /// hooks into a config.yaml hermes never reads (#880).
    #[test]
    fn hermes_home_on_windows_is_local_appdata_with_its_data_dir_suffix() {
        let local = [
            ("LOCALAPPDATA", r" C:\Users\ada\AppData\Local "),
            ("USERPROFILE", r"C:\Users\ada"),
        ];
        assert_eq!(
            home(None, true, &local),
            Some(PathBuf::from(r"C:\Users\ada\AppData\Local").join("hermes")),
            "LOCALAPPDATA is stripped, as upstream strips it"
        );
        assert_eq!(
            home(
                None,
                true,
                &[
                    ("USERPROFILE", r"C:\Users\ada"),
                    ("HERMES_DATA_DIR_SUFFIX", "-magic")
                ]
            ),
            Some(
                PathBuf::from(r"C:\Users\ada")
                    .join("AppData")
                    .join("Local")
                    .join("hermes-magic")
            )
        );
        assert_eq!(
            home(Some(r"D:\profiles\work"), true, &local),
            Some(PathBuf::from(r"D:\profiles\work")),
            "HERMES_HOME still outranks the platform default"
        );
        assert_eq!(home(None, true, &[]), None);
    }
}
