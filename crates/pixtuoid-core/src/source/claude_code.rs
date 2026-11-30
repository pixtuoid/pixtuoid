use std::path::{Path, PathBuf};

use crate::source::decoder::DecodeResult as Result;
use serde_json::Value;

#[cfg(any(feature = "native", test))]
use crate::source::decoder::TailActivity;
use crate::source::decoder::{
    MAX_DECODED_FIELD_CHARS, ellipsize, extract_top_level_cwd, make_tool_detail, non_empty,
    required,
};

use crate::AgentId;
use crate::source::decoder::Hook;
use crate::source::registry::{
    ChildEndInference, FocusChannel, HookDecoding, HookObject, Hyphen, SourceCaps,
    SourceDescriptor, SourceKind, ToolIdKey, Transcript,
};
use crate::source::{AgentEvent, CopyId};

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::{ClaudeCodeSource, live_cc_session_ids, registry_dir};

/// The Claude Code source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "claude-code";

pub(crate) const DESCRIPTOR: SourceDescriptor = SourceDescriptor {
    name: SOURCE_NAME,
    display_name: "Claude Code",
    label_prefix: "cc",
    verified_version: "2.1.332",
    version_probe: Some(&["claude", "--version"]),
    version_hyphen: Hyphen::Prerelease,
    home_env: Some("CLAUDE_CONFIG_DIR"),
    kind: SourceKind::Agent {
        transcript: Some(Transcript {
            line_decoder: decode_cc_line,
            // The filename stem IS the session UUID the hook keys on.
            id_from_path: cc_id_from_path,
            // The workflow orchestrator's foreign-schema `journal.jsonl` lives
            // in the SAME projects tree.
            path_filter: admits_transcript,
            head_filter: None,
            cwd_extractor: extract_top_level_cwd,
            parent_extractor: None,
            #[cfg(feature = "native")]
            native: native::TRANSCRIPT,
        }),
        hook: Some(HookDecoding::Shared {
            tool_id_key: ToolIdKey::ToolUse,
            // They swap the event's SUBJECT (child AgentId ≠ session AgentId), which
            // the shared arms can't express; Stop is a fleet subagent's ONLY end (#241).
            extend: decode_cc_hook_custom,
            fired_elsewhere: Some(fired_elsewhere),
        }),
        caps: SourceCaps {
            // A Windows kill or crash: `cc_probe` reads no registry off unix, and
            // a `TranscriptProbe` source's hook pid is never watched.
            exits_can_go_unseen: true,
            // A prompt fires no hook pixtuoid registers (`install::claude::EVENTS`),
            // and its line, like a text reply's, decodes to no life
            // (`decode_cc_line`): only a tool call's line re-registers a swept slot.
            re_registers_each_turn: false,
            delegations_are_hook_silent: false,
            // A subagent turn fires SubagentStart, and SubagentStop once it has
            // finished responding; an Agent call that backgrounds its subagent
            // returns `async_launched` at launch (hooks.md).
            child_end_inference: ChildEndInference::None,
            child_hooks_unnamed: false,
            brackets_turns: false,
        },
        focus: FocusChannel::TranscriptProbe,
    },
    #[cfg(feature = "native")]
    native: native::NATIVE,
};

/// What another program fires through Claude Code's hooks: grok's payloads
/// ([`crate::source::grok::fired_through_another_config`]), and cursor-agent's,
/// each carrying `cursor_version` (`source/cursor.rs`'s module doc).
fn fired_elsewhere(obj: &HookObject) -> bool {
    crate::source::grok::fired_through_another_config(obj) || obj.contains_key("cursor_version")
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
/// `SubagentStart`/`SubagentStop`, and any other event a subagent fires, which
/// names it in `agent_id` beside the ROOT's `session_id`
/// (<https://code.claude.com/docs/en/hooks>: the `agent_id` and `agent_type`
/// "that identify the subagent"). A main-thread event falls through
/// (`Ok(None)`).
pub(crate) fn decode_cc_hook_custom(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    use crate::source::decoder::{subagent_fired, subagent_id, subagent_start};
    match hook.event {
        "SubagentStart" => subagent_start(hook, subagent_session).map(Some),
        // It fires "when a subagent finishes" (the same page's events table),
        // so a child ends without waiting for the stale sweep. A hook that
        // blocks or returns `additionalContext` "keeps the subagent running"
        // instead (the page's SubagentStop section), so that child walks out
        // until a hook past `STRAGGLER_TTL` brings it back: no record the page
        // documents ends every subagent.
        "SubagentStop" => {
            let prefixed = subagent_session(subagent_id(hook)?);
            // `SubagentStop` also carries `agent_transcript_path`
            // (`claude_code/fixtures/subagent-hermetic`), whose stem is the
            // authoritative key — exact parity with the watcher's own deriver.
            let path_key = non_empty(hook.obj, "agent_transcript_path")
                .map(|p| cc_id_from_path(Path::new(&crate::id::normalize_path_key(p))))
                .filter(|s| !s.is_empty());
            if let Some(ref k) = path_key
                && *k != prefixed
            {
                // Upstream scheme change: hook-FIRST Start registrations go phantom.
                crate::source::drift::shape_drift(
                    SOURCE_NAME,
                    crate::source::drift::ShapeDrift::SubagentStem {
                        stem: k,
                        agent_id: &prefixed,
                    },
                );
            }
            Ok(Some(vec![AgentEvent::SessionEnd {
                agent_id: AgentId::from_parts(SOURCE_NAME, &path_key.unwrap_or(prefixed)),
                as_child: true,
            }]))
        }
        _ => subagent_fired(hook, subagent_session),
    }
}

/// A subagent's session id from the wire's `agent_id`: BARE hex, while the
/// watcher's id space is `agent-<id>`; the CC docs' example shows one already
/// prefixed.
fn subagent_session(wire_agent_id: &str) -> String {
    if wire_agent_id.starts_with("agent-") {
        wire_agent_id.to_string()
    } else {
        format!("agent-{wire_agent_id}")
    }
}

/// Claude Code's config dir. Upstream (read out of the 2.1.226 binary, and the
/// 2.1.322 one's `Be`) is
/// `(env.CLAUDE_CONFIG_DIR ?? join(homedir(), ".claude")).normalize("NFC")` —
/// nothing else layers on, no XDG / `%APPDATA%` / profile / legacy dir — and
/// none with neither, where Bun's `os.homedir()` throws (Bun v1.4.4
/// `src/runtime/node/node_os.rs:637-645`). The two deliberate divergences are
/// `""`/`"  "` treated as unset, and NFC dropped. Internal cross-crate helper,
/// not a stable API.
#[doc(hidden)]
pub fn claude_config_dir() -> Option<PathBuf> {
    resolve_claude_config_dir(
        crate::platform::path_env("CLAUDE_CONFIG_DIR")
            .map(|d| crate::platform::warn_if_relative_override("CLAUDE_CONFIG_DIR", d)),
        crate::platform::user_home_opt(),
    )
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
/// reminder while it is on and a marker on leaving it. Its `ultrathink_effort`
/// reminder says nothing of its own: the raise it asks for is the turn's level
/// (code.claude.com/docs/en/model-config, "Use ultrathink for one-off deep
/// reasoning"), which [`turn_effort`] reads.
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
/// the "sent" effort of `$.model.fork` in the 2.1.330 bundle).
fn turn_effort(obj: &serde_json::Map<String, Value>) -> Option<&str> {
    non_empty(obj, "perTurnEffort").or_else(|| non_empty(obj, "effort"))
}

/// FRESH spend from an assistant line's `usage` — new input + cache WRITES +
/// output. `cache_read_input_tokens` is re-served context, not new spend, and
/// dwarfs the rest. Sidechain lines carry usage too and key to the same session
/// id, so the meter is the SESSION's burn, subagents included.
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
/// There is deliberately NO user-content arm: content is user-controllable and a
/// message QUOTING the slash-command wrapper would false-positive, so lifecycle
/// is the SessionEnd hook + the idle sweep. Nor is there a structural arm: CC
/// writes no `session_start`/`session_end` subtype nor top-level
/// `hook_event_name` to its transcript (none in a census of CC 2.1.295–2.1.318).
pub fn decode_cc_line(transcript_path: &str, source: &str, v: Value) -> Vec<AgentEvent> {
    let agent_id = AgentId::from_parts(source, &cc_id_from_path(Path::new(transcript_path)));
    let Some(obj) = v.as_object() else {
        return vec![];
    };

    let mut out = Vec::new();
    let ty = obj.get("type").and_then(|s| s.as_str()).unwrap_or("");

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

    if ty == ATTACHMENT
        && let Some(on) = attachment_ultracode(obj)
    {
        out.push(AgentEvent::Ultracode { agent_id, on });
    }

    let Some(message) = message else {
        return out;
    };
    if ty == ASSISTANT {
        // `<synthetic>` is CC's marker for tool-generated/error turns, not a model.
        let model = message
            .get("model")
            .and_then(|m| m.as_str())
            .filter(|m| *m != "<synthetic>");
        out.extend(AgentEvent::model_info(agent_id, model, turn_effort(obj)));
        let fresh = fresh_spend(message);
        if fresh > 0 {
            let reading_id = non_empty(message, "id");
            out.push(AgentEvent::Usage {
                agent_id,
                fresh_tokens: fresh,
                // A message writes one line per content block, each with its
                // whole usage since CC 2.1.310.
                reading_id: reading_id.map(str::to_owned),
                copy_id: reading_id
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
                let name =
                    required(SOURCE_NAME, btype, "name", |k| bobj.get(k)?.as_str()).unwrap_or("?");
                out.push(AgentEvent::ToolUseStart {
                    agent_id,
                    copy_id: (id.as_deref())
                        .filter(|id| id.strip_prefix("toolu_").is_some_and(looks_random))
                        .map(CopyId::new),
                    tool_use_id: id,
                    detail: Some(make_tool_detail(SOURCE_NAME, name, bobj.get("input"))),
                });
            }
        }
        (USER, Some(Value::Array(blocks))) => {
            for block in blocks {
                let Some(bobj) = block.as_object() else {
                    continue;
                };
                let btype = bobj.get("type").and_then(|s| s.as_str()).unwrap_or("");
                if btype != "tool_result" {
                    continue;
                }
                let id = bobj
                    .get("tool_use_id")
                    .and_then(|s| s.as_str())
                    .map(String::from);
                out.push(AgentEvent::ToolUseEnd {
                    agent_id,
                    tool_use_id: id,
                });
            }
        }
        _ => {}
    }
    out
}

/// The CC transcript types whose lines are AGENT TURN activity — membership by
/// TURN-AUTHORSHIP, not by whether we decode the type. Anything else is session
/// metadata unless it is a turn record (see `cc_activity_recency`): a
/// STARTING session writes `bridge-session` / `pr-link` runs into an OTHER,
/// long-dead transcript, bumping the mtime first-sight trusted as liveness.
#[cfg(any(feature = "native", test))]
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

/// The workflow/skills orchestrator writes a `journal.jsonl` sidecar under
/// `<uuid>/subagents/workflows/wf_*/` — a FOREIGN schema (top-level
/// `type:"started"`/`"result"`) in the SAME tree the CC watcher walks. A
/// DENYLIST: real subagent transcripts nested under `workflows/wf_*/` stay
/// admitted — misfiltering one costs a sprite, a foreign sidecar breadcrumbs.
pub(crate) fn admits_transcript(path: &Path) -> bool {
    path.file_name().and_then(|s| s.to_str()) != Some("journal.jsonl")
}

/// Whether one tail line is a turn: `None` when it classifies as NOTHING — a
/// non-object, or an object with no `type` — which is not evidence the recent
/// bytes were metadata. An UNNAMED type still counts as a turn when it is a
/// turn record; the day CC renames one, reading it as "not a turn" would
/// gate every live session at once.
#[cfg(any(feature = "native", test))]
fn classifies_as_turn(v: &Value) -> Option<bool> {
    let obj = v.as_object()?;
    let ty = obj.get("type").and_then(|t| t.as_str())?;
    Some(ACTIVITY_TYPES.contains(&ty) || is_turn_record(obj))
}

/// Every line of a tail-scan window that parses as JSON, an unterminated last
/// one included; empty, torn and non-JSON lines are dropped.
#[cfg(any(feature = "native", test))]
fn parsed_tail_lines(tail: &[u8]) -> impl Iterator<Item = Value> + '_ {
    crate::source::admit::lines(tail).filter_map(|line| serde_json::from_str(line.ok()?).ok())
}

/// When this transcript's SESSION last wrote, read from its tail — the honest
/// TIGHTENING of the file's mtime in the first-sight recency gate (`ACTIVITY_TYPES`
/// documents the write that made mtime lie). Widening the tail window is NOT an
/// alternative: these lines carry file contents, so no fixed window bounds them.
/// Accepted residual — an UNVOUCHED session (headless `claude -p`, a non-standard
/// projects root, EVERY CC session on Windows) whose tail is momentarily all
/// sidecar is invisible until its next turn; with hooks it registers regardless.
#[cfg(any(feature = "native", test))]
pub(crate) fn cc_activity_recency(tail: &[u8]) -> TailActivity {
    let mut newest: Option<u64> = None;
    let mut saw_turn = false;
    let mut saw_classified = false;
    let mut saw_unclassifiable = false;
    for v in parsed_tail_lines(tail) {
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

/// CC label: subagent paths → "subagent", else "cc·" + cwd basename. With `cwd`
/// unknown, the bare prefix, which never replaces a label a hook gave: the
/// project dir writes the cwd's '/', '.' and '_' alike as '-' (observed;
/// anthropics/claude-code#19972), so no basename reads back from it.
pub fn cc_derive_label(path: &Path, source: &str, cwd: &Path) -> String {
    // Slash-bounded, and shared with `detect_parent_id`: a loose `"subagents"`
    // substring mislabels a `subagents-paper` repo's parent transcript.
    if crate::source::decoder::is_subagent_path(path) {
        return "subagent".to_string();
    }
    crate::source::decoder::derive_prefixed_label(source, cwd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::decoder::{test_decode, test_hook};
    use serde_json::json;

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

    #[test]
    fn parsed_tail_lines_yields_only_parseable_lines() {
        // Any bytes: a torn leading line, CRLF terminators, and empty or torn
        // segments.
        let tail = b"3,\"torn\":tru\n{\"type\":\"a\"}\n{\"type\":\"b\"}\r\n\n{\"type\":\"c\"}";
        let kinds: Vec<String> = parsed_tail_lines(tail)
            .filter_map(|v| v.get("type").and_then(|t| t.as_str()).map(str::to_owned))
            .collect();
        assert_eq!(
            kinds,
            ["a", "b", "c"],
            "an unterminated last line parses too"
        );
        assert_eq!(
            parsed_tail_lines(b"").count(),
            0,
            "empty tail yields nothing"
        );
        assert_eq!(
            parsed_tail_lines(b"not json at all\n").count(),
            0,
            "non-JSON lines are skipped, never panic",
        );
    }

    /// A subagent's tool hook names it in `agent_id` (hooks.md;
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
            "Notification",
            "PermissionRequest",
        ] {
            let payload = |agent_id: Option<&str>| {
                let mut v = json!({
                    "hook_event_name": event, "session_id": sid, "cwd": "/repo",
                    "transcript_path": format!("/h/.claude/projects/-repo/{sid}.jsonl"),
                    "agent_type": "general-purpose", "tool_name": "Read", "tool_use_id": "toolu_1",
                    "tool_input": {"file_path": "/repo/NOTE.txt"}, "message": "m",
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
        // A child's end keys on the child alone, so only a start reads the root.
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
        for event in ["SubagentStart", "SubagentStop"] {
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
    }

    #[test]
    fn subagent_stop_warns_only_when_stem_and_wire_id_disagree() {
        let capture = |payload: serde_json::Value| {
            crate::test_capture::capture_logs(|| {
                test_decode(SOURCE_NAME, &payload).expect("decodes");
            })
        };
        let matched = capture(json!({
            "hook_event_name": "SubagentStop",
            "session_id": "s",
            "agent_id": "abc123",
            "agent_transcript_path": "/p/parent/subagents/agent-abc123.jsonl"
        }));
        assert!(
            !matched.contains(crate::source::drift::TARGET),
            "an agreeing stem must stay silent, got:\n{matched}"
        );
        let drifted = capture(json!({
            "hook_event_name": "SubagentStop",
            "session_id": "s",
            "agent_id": "abc123",
            "agent_transcript_path": "/p/parent/subagents/agent-zzz999.jsonl"
        }));
        assert!(
            crate::source::drift::breadcrumbed(
                &drifted,
                SOURCE_NAME,
                crate::source::drift::DriftKind::ShapeDrift,
                &[("stem", "\"agent-zzz999\"")]
            ),
            "a disagreeing stem must fire the drift alarm, got:\n{drifted}"
        );
    }

    #[test]
    fn non_subagent_events_fall_through_to_shared_arms() {
        let start = json!({"hook_event_name": "SessionStart", "session_id": "s"});
        assert!(matches!(
            decode_cc_hook_custom(&test_hook(SOURCE_NAME, &start)),
            Ok(None)
        ));
    }

    #[test]
    fn subagent_stop_keys_on_stem_when_it_disagrees_with_prefixed_wire_id() {
        let evs = test_decode(
            SOURCE_NAME,
            &json!({
                "hook_event_name": "SubagentStop",
                "session_id": "s",
                "agent_id": "abc",
                "agent_transcript_path": "/p/q/01-deadbeef/subagents/agent-zzz.jsonl"
            }),
        )
        .unwrap();
        assert_eq!(evs.len(), 1, "SubagentStop emits exactly one event");
        match &evs[0] {
            AgentEvent::SessionEnd { agent_id, as_child } => {
                assert!(*as_child, "a SubagentStop end is stamped as_child");
                assert_eq!(
                    *agent_id,
                    AgentId::from_parts(SOURCE_NAME, "agent-zzz"),
                    "the transcript STEM agent-zzz must win over the prefixed wire id agent-abc"
                );
                assert_ne!(
                    *agent_id,
                    AgentId::from_parts(SOURCE_NAME, "agent-abc"),
                    "the prefixed wire id must NOT be the key when the stem differs"
                );
            }
            other => panic!("expected SessionEnd, got {other:?}"),
        }
    }

    #[test]
    fn subagent_stop_with_stemless_path_falls_back_to_prefixed_id() {
        let evs = test_decode(
            SOURCE_NAME,
            &json!({
                "hook_event_name": "SubagentStop",
                "session_id": "s",
                "agent_id": "abc",
                "agent_transcript_path": "/"
            }),
        )
        .unwrap();
        assert_eq!(
            evs[0].agent_id(),
            crate::AgentId::from_parts(SOURCE_NAME, "agent-abc")
        );
    }

    #[test]
    fn label_prefers_cwd_basename_when_present() {
        let path = Path::new("/x/.claude/projects/-Users-me-repo/abc.jsonl");
        assert_eq!(
            cc_derive_label(path, "claude-code", Path::new("/Users/me/work/myrepo")),
            "cc·myrepo"
        );
    }

    #[test]
    fn label_marks_subagent_paths() {
        let path = Path::new("/x/projects/proj/subagents/agent-1.jsonl");
        assert_eq!(
            cc_derive_label(path, "claude-code", Path::new("/repo")),
            "subagent"
        );
    }

    #[test]
    fn label_does_not_false_positive_on_subagents_in_project_name() {
        let path = Path::new("/Users/me/.claude/projects/-Users-me-subagents-paper/abc.jsonl");
        assert_eq!(
            cc_derive_label(path, "claude-code", Path::new("/Users/me/subagents-paper")),
            "cc·subagents-paper"
        );
    }

    /// A first read that names no cwd keeps the label a hook gave its session.
    #[test]
    fn an_unknown_cwd_never_relabels_a_hook_labelled_session() {
        let path = Path::new("/Users/me/.claude/projects/-x-my-repo/sid.jsonl");
        let agent_id = crate::AgentId::from_parts(SOURCE_NAME, "sid");
        let (mut reducer, mut scene) = (crate::Reducer::new(), crate::SceneState::uniform(1));
        let at = std::time::SystemTime::now();
        let start = AgentEvent::SessionStart {
            agent_id,
            source: SOURCE_NAME.into(),
            session_id: "sid".into(),
            cwd: PathBuf::from("/x/my-repo"),
            parent_id: None,
        };
        reducer.apply(&mut scene, start, at, crate::Transport::Hook);
        let label = cc_derive_label(path, SOURCE_NAME, Path::new(""));
        let rename = AgentEvent::Rename { agent_id, label };
        reducer.apply(&mut scene, rename, at, crate::Transport::Jsonl);
        assert_eq!(&*scene.agents[&agent_id].label, "cc·my-repo");
    }

    #[test]
    fn an_unknown_cwd_labels_the_bare_prefix() {
        let path = Path::new("/Users/me/.claude/projects/-Users-me-dotfiles/abc.jsonl");
        assert_eq!(cc_derive_label(path, "claude-code", Path::new("")), "cc");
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
                    Some(&make_tool_detail(SOURCE_NAME, "?", None)),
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
                    Some(&make_tool_detail(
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
    fn user_content_skips_non_object_and_non_tool_result_blocks() {
        let out = decode_cc_line(
            "/x/.claude/projects/p/s.jsonl",
            "claude-code",
            json!({"type":"user","message":{"content":[
                "str",
                {"type":"text","text":"hi"},
                {"type":"tool_result","tool_use_id":"tu"}
            ]}}),
        );
        assert_eq!(
            out.len(),
            1,
            "only the real tool_result block decodes; the string + text block are skipped: {out:?}"
        );
        match &out[0] {
            AgentEvent::ToolUseEnd { tool_use_id, .. } => {
                assert_eq!(tool_use_id.as_deref(), Some("tu"));
            }
            other => panic!("expected ToolUseEnd, got {other:?}"),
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
    fn cc_id_from_path_is_stable_across_path_separators() {
        // The first-sight deriver gets a raw &Path while the per-line decoder
        // gets the `normalize_path_key`'d string — lowercased on Windows.
        let raw =
            Path::new("/Users/me/.claude/projects/p/01000000-0000-7000-8000-0000000000cc.jsonl");
        let normalized =
            Path::new("/users/me/.claude/projects/p/01000000-0000-7000-8000-0000000000cc.jsonl");
        assert_eq!(cc_id_from_path(raw), cc_id_from_path(normalized));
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

    #[test]
    fn admits_every_transcript_except_the_orchestrator_journal() {
        let wf = Path::new("/h/.claude/projects/proj/uuid/subagents/workflows/wf_abc");
        assert!(!admits_transcript(&wf.join("journal.jsonl")));
        assert!(admits_transcript(&wf.join("agent-xyz.jsonl")));
        assert!(admits_transcript(Path::new(
            "/h/.claude/projects/proj/uuid.jsonl"
        )));
        assert!(admits_transcript(Path::new(
            "/h/.claude/projects/proj/uuid/subagents/agent-xyz.jsonl"
        )));
    }
}
