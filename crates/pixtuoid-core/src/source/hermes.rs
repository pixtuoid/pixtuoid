//! Hermes Agent (Nous Research) source — HOOK-ONLY, via a bundled Python plugin.
//!
//! Hermes runs every local session's turns in one gateway process
//! (`apps/docs/content/en/user-guide/features/plugins.md:1239`, `:1299` at v1.1.2),
//! whose cwd is its own, shared by every session (`:1301`), and a shell hook's
//! payload names that cwd (`agent/shell_hooks/wire.py:27`, `:40`), so no shell hook
//! can name a session's workspace. The bundled plugin (`install/hermes_plugin.py`)
//! runs in that gateway, reads the workspace from `ctx.session_cwd()`
//! (`plugins.md:1301`), and pipes an allowlisted copy of each event's kwargs into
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
use std::path::{Component, Path, PathBuf};

use crate::AgentId;
use crate::platform::python;
use crate::source::decoder::{
    DecodeResult as Result, Hook, MAX_DECODED_FIELD_CHARS, TargetKey, Tools, ellipsize,
    generic_keyed_detail, non_empty, required, required_or_err,
};
use crate::source::registry::{
    ChildEndInference, Envelope, FocusChannel, HookDecoding, HookObject, SessionField, SourceCaps,
    SourceDescriptor, SourceKind,
};
use crate::source::{AgentEvent, RequestKeys, ToolDetail};

/// The Hermes CLI source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "hermes";

/// <https://github.com/NousResearch/hermes-agent/tree/v1.1.2/tools>.
const TOOLS: Tools = Tools {
    // A question fires `on_human_input_request` (`hermes/fixtures/ask-hermetic`).
    asking: &[],
    edit: &["write_file", "patch"],
    read: &["read_file"],
    search: &["search_files"],
    shell: &["execute_code", "terminal"],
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
    display_name: "Hermes Agent",
    label_prefix: "hm",
    verified_version: "1.1.2",
    version_probe: Some(&["hermes", "--version"]),
    home_env: Some(HOME_ENV),
    kind: SourceKind::Agent {
        transcript: None,
        hook: Some(HookDecoding::ClaimsAll {
            envelope: ENVELOPE,
            decode: decode_hermes_hook_payload,
            cross_fired: None,
        }),
        caps: SourceCaps {
            // `on_session_finalize` when the gateway finalizes a session, a killed
            // viewer's once its orphan grace passes (`gateway/session_viewer_close.py:267-271`
            // at v1.1.2), else the gateway's death. NOT `on_session_end`, which
            // despite the name is a TURN boundary
            // (`apps/docs/content/en/user-guide/features/hooks.md:481-482` at v1.1.2).
            exits_can_go_unseen: false,
            // `on_session_end` carries an `Identity` and fires at each turn's
            // finalization (`apps/docs/content/en/user-guide/features/hooks.md:481` at
            // v1.1.2), in the gateway every turn runs in (the module doc).
            re_registers_each_turn: true,
            // A child is parented by its `subagent_start` before it runs, so its
            // own hooks keep the parent fresh (`scope::refresh_lineage`).
            delegations_are_hook_silent: false,
            // An interactive session's top-level delegation can return its handle
            // while its children run on (`run_agent.py:1444-1452` at v1.1.2); a
            // one-shot joins them. Either way a `subagent_stop` ends each child
            // that ran (`agent/subagents/batch.py:275`, same tag). One refused
            // before it runs gets none (`:724-742` there), and idles out unless
            // its parent ends sooner.
            child_end_inference: ChildEndInference::None,
            child_hooks_unnamed: false,
            brackets_turns: false,
            asking_calls_run_alone: false,
        },
        tools: &TOOLS,
        // The plugin stamps the gateway's pid, which every session shares and no
        // window owns (`install/hermes_plugin.py`).
        focus: FocusChannel::ServerStamp,
    },
    #[cfg(feature = "native")]
    native: crate::source::registry::Native {
        root: Some(|| hermes_home().ok()),
        focus_probe: None,
    },
};

/// The Hermes home dir (`config.yaml` lives directly in it), mirroring hermes's
/// own `get_process_hermes_home`
/// (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_constants.py#L299-L308>):
/// `HERMES_HOME` STRIPPED and, when what's left is non-empty, expanded
/// by Python's `expanduser(expandvars(..))` — even for a dir that does not
/// exist, unlike Codex's exists-check — else the PLATFORM-NATIVE default, which is
/// `%LOCALAPPDATA%\hermes` on Windows and only elsewhere `<user_home>/.hermes`,
/// with `HERMES_DATA_DIR_SUFFIX` appended literally
/// (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_constants.py#L74-L82>).
///
/// Then the profile a bare `hermes` command would run in: a connect both writes
/// files here and runs such commands.
///
/// # Errors
///
/// As [`HermesHomeUnresolved`] says.
pub fn hermes_home() -> std::result::Result<PathBuf, HermesHomeUnresolved> {
    let raw = crate::platform::path_env_trimmed(HOME_ENV);
    let from_env = raw.is_some();
    let resolve =
        |home| resolve_hermes_home(home, cfg!(windows), &|name: &str| std::env::var_os(name));
    let root = resolve(raw).ok_or(HermesHomeUnresolved::NoHome)?;
    let names_a_profile = from_env
        && apply_parent_dirs(&root)
            .parent()
            .is_some_and(|p| p.ends_with(PROFILES_DIR));
    let dir = if names_a_profile {
        root
    } else {
        active_profile_home(root, resolve(None))?
    };
    // Only the ENV branch may be blamed on HERMES_HOME. A relative DEFAULT comes
    // from another of `hermes_home_inputs`, and naming an unset var as the cause
    // sends the reader chasing the wrong one (#881 review).
    Ok(if from_env {
        crate::platform::warn_if_relative_override(HOME_ENV, dir)
    } else {
        dir
    })
}

/// Why [`hermes_home`] resolves to no home.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum HermesHomeUnresolved {
    /// None of [`hermes_home_inputs`] is set.
    #[error("{}", crate::platform::NO_HOME)]
    NoHome,
    /// The name `hermes profile use` last chose, which no profile has: `hermes` refuses it
    /// too, but for the few commands that recover from it
    /// (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_cli/main.py#L404-L432>).
    #[error("the chosen profile {0:?} does not exist")]
    NoProfile(String),
}

/// The home a bare `hermes` command started with `root` runs in: that of the
/// profile `hermes profile use` last chose, or `root` with none chosen
/// (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_cli/main.py#L378-L398>,
/// <https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_cli/profiles.py#L388-L393>).
fn active_profile_home(
    root: PathBuf,
    default_home: Option<PathBuf>,
) -> std::result::Result<PathBuf, HermesHomeUnresolved> {
    // A `root` inside the default home follows the choice saved in the default home
    // (https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_constants.py#L135-L143),
    // but the profile of that name is looked for in `root`
    // (https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_cli/profiles.py#L2301-L2325).
    let holds_root = |home: &PathBuf| {
        let real = (root.canonicalize(), home.canonicalize());
        matches!(real, (Ok(root), Ok(home)) if root.starts_with(&home))
    };
    let saved_in = default_home.filter(holds_root);
    let saved_in = saved_in.as_ref().unwrap_or(&root);
    let chosen = std::fs::read_to_string(saved_in.join("active_profile")).unwrap_or_default();
    let name = chosen.strip_prefix('\u{feff}').unwrap_or(&chosen);
    let name = name.trim().to_lowercase();
    if name.is_empty() || name == "default" {
        return Ok(root);
    }
    let home = root.join(PROFILES_DIR).join(&name);
    // Two of the checks upstream refuses a profile by. They keep every write inside a profile
    // that exists
    // (https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_cli/profiles.py#L444-L450,
    // https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_constants.py#L521-L526).
    // The `hermes` command that a connect runs makes upstream's other checks.
    let is_id_char = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
    if name.bytes().all(is_id_char) && home.is_dir() {
        Ok(home)
    } else {
        Err(HermesHomeUnresolved::NoProfile(name))
    }
}

const PROFILES_DIR: &str = "profiles";

/// `path` with each `..` applied as upstream's `_apply_pardir` does
/// (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_constants.py#L116-L132>):
/// by name, except that a `..` right after a symlink climbs from the link's target.
/// Upstream skips this for a path with no `..`
/// (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_constants.py#L159-L163>),
/// so such a path comes back as it is.
fn apply_parent_dirs(path: &Path) -> PathBuf {
    if !path.components().any(|part| part == Component::ParentDir) {
        return path.to_path_buf();
    }
    // On Windows `absolute` applies each `..` itself, by name as upstream does there, unless
    // the path starts with `\\?\`
    // (https://doc.rust-lang.org/1.100.1/std/path/fn.absolute.html).
    let absolute = std::path::absolute(path).unwrap_or_default();
    let mut applied = PathBuf::new();
    for part in absolute.components() {
        if part != Component::ParentDir {
            applied.push(part);
            continue;
        }
        if applied.is_symlink() {
            applied = applied.canonicalize().unwrap_or(applied);
        }
        applied.pop();
    }
    applied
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
            Some(raw) => python::expanduser(&python::expandvars(raw, windows, var), windows, var),
            None => h,
        });
    }
    let (base, mut leaf) = if windows {
        let local = var(LOCAL_APP_DATA).and_then(crate::platform::trimmed_path);
        let base = match local {
            Some(l) => l,
            None => python::home(true, var)?.join("AppData").join("Local"),
        };
        (base, OsString::from("hermes"))
    } else {
        (python::home(false, var)?, OsString::from(".hermes"))
    };
    leaf.push(var("HERMES_DATA_DIR_SUFFIX").unwrap_or_default());
    Some(base.join(leaf))
}

const HOME_ENV: &str = "HERMES_HOME";
const LOCAL_APP_DATA: &str = "LOCALAPPDATA";

/// The variables [`hermes_home`] resolves from on this platform, any one
/// enough, so the ones an unresolved-home error names.
pub fn hermes_home_inputs() -> Vec<&'static str> {
    resolver_inputs(cfg!(windows))
}

/// [`hermes_home_inputs`] for [`resolve_hermes_home`]'s `windows` flavour.
fn resolver_inputs(windows: bool) -> Vec<&'static str> {
    [HOME_ENV]
        .into_iter()
        .chain(windows.then_some(LOCAL_APP_DATA))
        .chain(python::home_inputs(windows).iter().copied())
        .collect()
}

const ON_SESSION_START: &str = "on_session_start";
const PRE_TOOL_CALL: &str = "pre_tool_call";
const ON_HUMAN_INPUT_REQUEST: &str = "on_human_input_request";
const ON_HUMAN_INPUT_RESOLVED: &str = "on_human_input_resolved";
const POST_TOOL_CALL: &str = "post_tool_call";
const ON_SESSION_END: &str = "on_session_end";
const ON_SESSION_FINALIZE: &str = "on_session_finalize";
const SUBAGENT_START: &str = "subagent_start";
const SUBAGENT_STOP: &str = "subagent_stop";

/// The fields a delegation's hooks name its two sessions in, where no
/// `session_id` rides (`apps/docs/content/en/user-guide/features/hooks.md:490-491` at
/// v1.1.2).
const PARENT_SESSION_ID: &str = "parent_session_id";
const CHILD_SESSION_ID: &str = "child_session_id";

/// The subagent dispatch tool (`tools/delegate_task_tool.py:272` at v1.1.2).
const DISPATCH_TOOL: &str = "delegate_task";

/// The events this decoder turns into events. Pinned to its arms by
/// `every_exported_set_is_exactly_its_dispatch_arms`, and to what the plugin
/// registers by its selftest, through `the_plugin_contract_is_the_committed_file`.
#[cfg(any(test, feature = "harness"))]
#[doc(hidden)]
pub const DECODED_EVENTS: &[&str] = &[
    ON_SESSION_START,
    PRE_TOOL_CALL,
    ON_HUMAN_INPUT_REQUEST,
    ON_HUMAN_INPUT_RESOLVED,
    POST_TOOL_CALL,
    ON_SESSION_END,
    ON_SESSION_FINALIZE,
    SUBAGENT_START,
    SUBAGENT_STOP,
];

/// The events hermes fires once the turn of the session they key on is over,
/// where `ctx.session_cwd()` names no cwd of that session's
/// (`apps/docs/content/en/user-guide/features/plugins.md:1301` at v1.1.2): the gateway
/// finalizes a session at its viewer's close or its own stop, and a child's stop
/// fires once its run returned (`agent/subagents/batch.py:262-275` at
/// v1.1.2). The plugin sends them no cwd, and no arm reads one:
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
    "request_id",
    "kind",
    "model",
    PARENT_SESSION_ID,
    CHILD_SESSION_ID,
];

/// The `args` keys a tool's detail is read from, for the plugin's pin.
#[cfg(any(test, feature = "harness"))]
#[doc(hidden)]
pub const DETAIL_KEYS: [&str; TOOLS.targets.len()] = {
    let mut names = [""; TOOLS.targets.len()];
    let mut i = 0;
    while i < names.len() {
        names[i] = TOOLS.targets[i].name();
        i += 1;
    }
    names
};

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
/// An empty `session_id` on a human-input event decodes to nothing instead.
pub(crate) fn decode_hermes_hook_payload(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    let (obj, event) = (hook.obj, hook.event);
    // "Hermes session id when known, else `""`"
    // (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/apps/docs/content/en/user-guide/features/hooks.md?plain=1#L1683>).
    if matches!(event, ON_HUMAN_INPUT_REQUEST | ON_HUMAN_INPUT_RESOLVED)
        && obj
            .get(ENVELOPE.session_field.field)
            .and_then(serde_json::Value::as_str)
            == Some("")
    {
        return Ok(Some(vec![]));
    }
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
    let tool_use_id = || field(obj, "tool_call_id").map(String::from);
    let request_id = || required(SOURCE_NAME, event, "request_id", |k| field(obj, k));

    let mut evs = match event {
        ON_SESSION_START => vec![start(None)],
        PRE_TOOL_CALL => {
            let tool =
                required(SOURCE_NAME, event, "tool_name", |k| field(obj, k)).unwrap_or_default();
            vec![
                identity(),
                AgentEvent::ToolUseStart {
                    agent_id,
                    tool_use_id: tool_use_id(),
                    detail: Some(if tool == DISPATCH_TOOL {
                        ToolDetail::Task
                    } else {
                        generic_keyed_detail(SOURCE_NAME, tool, obj.get("args"))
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
        // An MCP form's prompt fires it too, and an approval the auxiliary LLM
        // decides doesn't
        // (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/apps/docs/content/en/user-guide/features/hooks.md?plain=1#L1662-L1670>).
        // Nor does a secret's or a password manager's, though a person answers it
        // (`#L1754` there).
        ON_HUMAN_INPUT_REQUEST => {
            let kind = required(SOURCE_NAME, event, "kind", |k| field(obj, k));
            vec![
                identity(),
                AgentEvent::user_action_request(
                    agent_id,
                    kind.map(|k| ellipsize(k, MAX_DECODED_FIELD_CHARS)),
                    RequestKeys::ended_by(request_id()),
                ),
            ]
        }
        ON_HUMAN_INPUT_RESOLVED => vec![
            identity(),
            AgentEvent::ToolUseEnd {
                agent_id,
                tool_use_id: request_id().map(String::from),
            },
        ],
        // THE session end, as `on_session_end` is not: `finalize_session` closes the
        // Relay conversation under the same `session_id` (`hermes_cli/lifecycle.py:99-111`
        // at v1.1.2). The gateway fires it when a session's last viewer closes it
        // (`gateway/session_viewer_close.py:1-7`) or it stops mid-turn
        // (`gateway/run_shutdown.py:1097-1104`, both at v1.1.2); a one-shot
        // session idle at the stop gets none, and ends with the gateway's pid.
        ON_SESSION_FINALIZE => vec![AgentEvent::SessionEnd {
            agent_id,
            as_child: false,
        }],
        // A TURN boundary, not the session's end: it fires "at each turn
        // finalization" (`apps/docs/content/en/user-guide/features/hooks.md:481` at v1.1.2).
        // Mapping it to SessionEnd walked the agent out of the office at every turn.
        //
        // An ACTIVITY arm, so it takes that class's Identity with it: for a
        // tool-less chat turn this is the ONLY event the session emits, and a
        // daemon attaching mid-session would otherwise not see the session
        // until the next tool call.
        ON_SESSION_END => vec![identity(), AgentEvent::turn_end(agent_id)],
        // Fired as the child is built, before it runs, on the thread that
        // dispatched it (`agent/subagents/spawn.py:431-438`, `:583` at v1.1.2), so
        // the cwd is the parent's. A fresh child starts in it
        // (`agent/subagents/child_run.py:1057-1070`); a continued child resumes
        // at its own last cwd (`:1063-1065`) and an isolated one runs in its
        // worktree (`:1076-1080`), yet either keeps the parent's for its life: its
        // own hooks name the session cwd its run's context copies from the
        // parent's turn (`:1194`, `hermes_cli/plugin_session.py:204-211`, all at
        // v1.1.2), and `backfill_cwd` is first-wins. Accepted, as grok's is.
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
    // Only the session events carry it (`apps/docs/content/en/user-guide/features/hooks.md:479`,
    // `:481` at v1.1.2), so an event without one must not clear it.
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
            let absent = json!({"hook_event_name": ev, "cwd": "/Users/dev/proj"});
            assert!(test_decode(SOURCE_NAME, &absent).is_err(), "{absent}");
            let empty = json!({"hook_event_name": ev, "session_id": "", "cwd": "/Users/dev/proj"});
            let got = test_decode(SOURCE_NAME, &empty);
            if [ON_HUMAN_INPUT_REQUEST, ON_HUMAN_INPUT_RESOLVED].contains(ev) {
                assert_eq!(got.expect("a prompt no session asked"), [], "{empty}");
            } else {
                assert!(got.is_err(), "{empty}");
            }
        }
    }

    /// Each kind of prompt waits under the id its end repeats, whatever its
    /// outcome.
    #[test]
    fn a_prompt_waits_under_its_own_id_until_it_is_resolved() {
        for kind in ["approval", "clarify", "elicitation", "sudo"] {
            let prompt = |ev: &str| {
                decode_all(
                    json!({"hook_event_name": ev, "session_id": "s", "cwd": "/repo",
                    "request_id": "r1", "kind": kind}),
                )
            };
            let asked = prompt("on_human_input_request");
            assert!(
                matches!(&asked[..], [AgentEvent::Identity { .. }, AgentEvent::UserActionRequest {
                    tool_use_id: Some(id), reason: Some(why), .. }] if id == "r1" && why == kind),
                "{asked:?}"
            );
            let resolved = prompt("on_human_input_resolved");
            assert!(
                matches!(&resolved[..], [AgentEvent::Identity { .. },
                    AgentEvent::ToolUseEnd { tool_use_id: Some(id), .. }] if id == "r1"),
                "{resolved:?}"
            );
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
    fn a_calls_start_and_end_name_it_and_its_start_names_the_tool() {
        let id = |ev: &str| {
            decode(
                json!({"hook_event_name": ev, "session_id": "s", "cwd": "/repo",
                "tool_name": "read_file", "tool_call_id": "call_1",
                "args": {"path": "NOTE.txt"}}),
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
            "tool_call_id": "c", "request_id": "r", "kind": "sudo", "model": "m",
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
    /// default is derived from another of [`hermes_home_inputs`], so naming the
    /// wrong variable sends the reader chasing a var they never set (#881 review).
    #[test]
    fn an_unset_hermes_home_is_never_named_as_the_cause_of_a_relative_default() {
        // Every home input but HERMES_HOME, relative.
        let relative_home: Vec<_> = hermes_home_inputs()[1..]
            .iter()
            .map(|v| (*v, Some("relative-home")))
            .collect();
        temp_env::with_vars(relative_home, || {
            let (quiet, got) = temp_env::with_var_unset("HERMES_HOME", || {
                let mut got = None;
                let logs = crate::test_capture::capture_logs(|| got = Some(hermes_home()));
                (logs, got)
            });
            assert!(
                matches!(&got, Some(Ok(home)) if home.is_relative()),
                "the fixture must reach a relative derived default, else this proves nothing: {got:?}"
            );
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
    /// `os.environ.get(K, "").strip()`
    /// (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_constants.py#L307>),
    /// so a padded override IS the stripped path. Nothing else pins that binding: swap
    /// `path_env_trimmed` for `path_env` in `hermes_home()` and every other test still passes.
    #[test]
    fn hermes_home_strips_a_padded_env_override_like_upstream() {
        let got = temp_env::with_var("HERMES_HOME", Some("  /custom/hm  "), hermes_home);

        assert_eq!(got, Ok(PathBuf::from("/custom/hm")));
    }

    fn home(raw: Option<&str>, windows: bool, pairs: &[(&str, &str)]) -> Option<PathBuf> {
        resolve_hermes_home(
            raw.map(PathBuf::from),
            windows,
            &crate::platform::python::test_env(pairs),
        )
    }

    #[test]
    fn hermes_home_is_the_active_profiles_as_a_hermes_command_resolves_it() {
        let root = tempfile::tempdir().unwrap();
        let coder = root.path().join("profiles").join("coder");
        std::fs::create_dir_all(&coder).unwrap();
        std::fs::create_dir(root.path().join("other")).unwrap();
        let resolved =
            |home: &std::path::Path| temp_env::with_var("HERMES_HOME", Some(home), hermes_home);
        let at = |home: &std::path::Path| resolved(home).unwrap();
        assert_eq!(at(root.path()), root.path(), "no profile was ever chosen");
        for (active, home) in [
            ("coder\n", coder.as_path()),
            ("\u{feff} Coder ", &coder),
            ("", root.path()),
            ("Default", root.path()),
        ] {
            std::fs::write(root.path().join("active_profile"), active).unwrap();
            assert_eq!(at(root.path()), home, "{active:?}");
        }
        for missing in ["gone", "../other"] {
            std::fs::write(root.path().join("active_profile"), missing).unwrap();
            let refused = Err(HermesHomeUnresolved::NoProfile(missing.to_owned()));
            assert_eq!(resolved(root.path()), refused);
        }
        std::fs::write(root.path().join("active_profile"), "coder").unwrap();
        let work = root.path().join("profiles").join("work");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        // `hermes profile create --clone-all --clone-from default` copies the default's:
        // none of its exclude lists names the file
        // (https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_cli/profiles.py#L56-L103).
        std::fs::write(work.join("active_profile"), "coder").unwrap();
        for home in [work.clone(), coder.join("../work"), work.join("sub/..")] {
            assert_eq!(at(&home), home, "a home that is a profile's stands");
        }
        #[cfg(unix)]
        {
            let other = root.path().join("other");
            std::fs::create_dir_all(other.join("work")).unwrap();
            std::fs::write(other.join("work").join("active_profile"), "gone").unwrap();
            std::fs::create_dir(other.join("deep")).unwrap();
            let link = root.path().join("profiles").join("link");
            std::os::unix::fs::symlink(other.join("deep"), &link).unwrap();
            assert_eq!(
                resolved(&link.join("../work")),
                Err(HermesHomeUnresolved::NoProfile("gone".to_owned())),
                "`..` climbs the link's target, which is no profiles dir"
            );
        }
        let relative = Path::new("work");
        assert_eq!(apply_parent_dirs(relative), relative, "no `..`, no change");
    }

    #[test]
    fn a_home_inside_the_default_one_takes_the_choice_saved_there_and_its_own_profiles() {
        let user = tempfile::tempdir().unwrap();
        let default = user
            .path()
            .join(if cfg!(windows) { "hermes" } else { ".hermes" });
        let inside = default.join("inside");
        let coder = inside.join("profiles").join("coder");
        std::fs::create_dir_all(&coder).unwrap();
        std::fs::write(inside.join("active_profile"), "unread").unwrap();
        let vars = [
            ("HOME", Some(user.path())),
            ("LOCALAPPDATA", Some(user.path())),
            ("HERMES_DATA_DIR_SUFFIX", None),
            ("HERMES_HOME", Some(&inside)),
        ];
        let resolved = || temp_env::with_vars(vars, hermes_home);
        assert_eq!(resolved(), Ok(inside.clone()), "none was chosen");
        std::fs::write(default.join("active_profile"), "coder").unwrap();
        assert_eq!(resolved(), Ok(coder.clone()));
        std::fs::remove_dir(&coder).unwrap();
        std::fs::create_dir_all(default.join("profiles").join("coder")).unwrap();
        let refused = Err(HermesHomeUnresolved::NoProfile("coder".to_owned()));
        assert_eq!(resolved(), refused, "the default home's isn't looked for");
    }

    /// hermes's `expanduser(expandvars(raw))`, in either flavour, so a
    /// variable's leading `~` expands too.
    #[test]
    fn hermes_home_expands_its_variables_then_a_leading_tilde() {
        assert_eq!(
            home(Some("$X/h"), false, &[("HOME", "/home/u"), ("X", "~/a")]),
            Some(PathBuf::from("/home/u/a/h"))
        );
        assert_eq!(
            home(
                Some(r"%X%\h"),
                true,
                &[("USERPROFILE", r"C:\Users\ada"), ("X", "~")]
            ),
            Some(PathBuf::from(r"C:\Users\ada\h"))
        );
    }

    /// An unresolved home's error lists what the resolver read before giving
    /// up, each enough alone; `HERMES_HOME` arrives as its argument.
    #[test]
    fn the_home_inputs_are_what_the_resolver_gives_up_after_each_enough_alone() {
        for windows in [true, false] {
            let read = std::cell::RefCell::new(Vec::new());
            let resolved = resolve_hermes_home(None, windows, &|name: &str| {
                read.borrow_mut().push(name.to_owned());
                None
            });
            assert_eq!(resolved, None);
            let inputs = resolver_inputs(windows);
            assert_eq!(inputs.first(), Some(&HOME_ENV));
            assert_eq!(inputs[1..], read.into_inner(), "windows: {windows}");
            for var in &inputs[1..] {
                assert!(home(None, windows, &[(var, "x")]).is_some(), "{var}");
            }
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
