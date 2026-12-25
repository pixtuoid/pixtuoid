//! OpenClaw — the first DAEMON source (`SourceKind::Daemon`), producing NO agent
//! activity: each observed gateway earns a presence mascot instead, Running
//! through a turn whose agent runtime
//! (<https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/concepts/agent-runtimes.md?plain=1#L31-L40>)
//! emits `before_agent_run`, which not every one does
//! (<https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/plugins/hooks.md?plain=1#L174-L181>).
//! A managed turn on the `claude-cli` backend is a Claude Code session that
//! loads no user or project settings and none of Claude's hooks
//! (<https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/gateway/cli-backends.md?plain=1#L25>,
//! `#L241-L243`, `#L249-L251`), so `cc·` shows it only by its transcript under
//! `~/.claude/projects/` (`#L534`). A turn on another runtime shows only on the
//! mascot, unless it writes where a sibling source reads, as the Codex harness
//! does under `appServer.homeScope: "user"`
//! (<https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/plugins/codex-harness-reference/auth.md?plain=1#L76-L84>).
//! OpenClaw supports several isolated gateways per host
//! (<https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/gateway/multiple-gateways.md?plain=1#L10>),
//! so two live gateways render as two mascots.
//!
//! This module owns ONLY the WIRE decode, including which gateway a payload came
//! from (its resolved `gatewayPort` → `DaemonInstanceId`); the daemon-agnostic
//! presence STATE MACHINE and decay TTLs live in [`crate::source::daemon`], keyed by
//! (source, instance) so N daemons AND N gateways coexist. Its updates ride an
//! INSTANCE-tagged SIBLING channel merged by `daemon::apply_presence` — never
//! `Reducer::apply`, which is `AgentId`-pure (invariant #2).
//!
//! `before_agent_run`/`agent_end` require `allowConversationAccess`
//! (<https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/plugins/hooks.md?plain=1#L125-L130>),
//! and `session_end` fires on a clean stop (`openclaw/fixtures/tool-run-hermetic`)
//! but not on a SIGKILL, which "cannot be caught"
//! (<https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/signal.h.html#tag_14_45_03>).
//! Running is therefore a self-healing decay keyed PER TURN, never a latch —
//! the daemon-wide `last_seen` is refreshed by every proof-of-life update, so keying the decay on it
//! latched Running on a gateway that kept serving other traffic.

use std::num::NonZeroU16;

use crate::source::decoder::{DecodeError, DecodeResult as Result, required_or_err};
use serde_json::Value;

use crate::source::daemon::{DaemonPresenceUpdate, DecodedPresence};
use crate::source::registry::{HookObject, SourceDescriptor, SourceKind};
use crate::state::{DaemonInstanceId, TurnKey};

/// The OpenClaw daemon source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "openclaw";

pub(crate) const DESCRIPTOR: SourceDescriptor = SourceDescriptor {
    name: SOURCE_NAME,
    display_name: "OpenClaw",
    label_prefix: "ok",
    verified_version: "2026.11.3",
    version_probe: Some(&["openclaw", "--version"]),
    home_env: None,
    kind: SourceKind::Daemon {
        presence_decoder: decode_openclaw_hook_payload,
    },
    #[cfg(feature = "native")]
    native: crate::source::registry::Native::NONE,
};

/// The wire field carrying the gateway's RESOLVED listening port — the "which
/// gateway" key: unique among *live* gateways (two can't bind one port) and STABLE
/// across a restart of the same one, so the mascot persists rather than churning.
/// Deliberately NOT the profile name (never reaches the wire, and one profile may
/// restart on a different port), the pid (changes every restart), or the session id
/// (many per gateway).
pub(crate) const GATEWAY_PORT_FIELD: &str = "gatewayPort";

/// What starts the `sessionId` of a run OpenClaw hides from its sessions
/// (<https://github.com/openclaw/openclaw/blob/v2026.12.20/src/config/sessions/internal-session-key.ts#L4-L31>).
/// A detached one sends no `agent_end`
/// (<https://github.com/openclaw/openclaw/blob/v2026.12.20/src/agents/embedded-agent-runner/run/attempt-finalize.ts#L336-L346>),
/// and an idle session's cache prewarms are such runs, one per cache lifetime
/// (<https://github.com/openclaw/openclaw/blob/v2026.12.20/docs/reference/prompt-caching.md#idle-keep-warm>),
/// so counted as turns they would show an idle gateway Running.
const HIDDEN_SESSION_PREFIX: &str = "internal-session-effects-";

fn is_hidden_run(obj: &serde_json::Map<String, Value>) -> bool {
    obj.get("sessionId")
        .and_then(Value::as_str)
        .is_some_and(|id| id.starts_with(HIDDEN_SESSION_PREFIX))
}

/// The turn's pairing key: a non-empty `runId`, else `sessionId`, else `"_"`. The
/// `!is_empty` filter sits AFTER the pick, so a present-but-EMPTY `runId`
/// short-circuits to `"_"` rather than falling through to `sessionId`. Coarse BY
/// DESIGN — [`running_decay_ms`](crate::source::daemon::PresenceTtl::running_decay_ms)
/// is the real backstop, so the key only affects running-bubble intensity, never
/// correctness.
fn turn_key(obj: &serde_json::Map<String, Value>) -> TurnKey {
    TurnKey::Id(
        obj.get("runId")
            .and_then(|s| s.as_str())
            .or_else(|| obj.get("sessionId").and_then(|s| s.as_str()))
            .filter(|s| !s.is_empty())
            .unwrap_or("_")
            .into(),
    )
}

/// Narrow the wire `gatewayPort` to this gateway's stable instance id; a payload
/// without a usable one is REJECTED rather than bucketed with another gateway's.
fn gateway_instance(obj: &serde_json::Map<String, Value>, event: &str) -> Result<DaemonInstanceId> {
    let raw = required_or_err(SOURCE_NAME, Some(event), GATEWAY_PORT_FIELD, |k| obj.get(k))?;
    let port = raw
        .as_u64()
        .and_then(|n| u16::try_from(n).ok())
        .and_then(NonZeroU16::new)
        .ok_or_else(|| {
            DecodeError::invalid(
                SOURCE_NAME,
                GATEWAY_PORT_FIELD,
                format_args!("must be a port in 1..=65535, got {raw}"),
            )
        })?;
    Ok(DaemonInstanceId::from_port(port))
}

/// Decode one OpenClaw plugin payload into the sending gateway's identity plus its
/// presence deltas. Reads ONLY allowlisted scalar fields — never
/// `messages`/`prompt`/`sessionFile`, even if the plugin regressed and forwarded them
/// (defense in depth for the privacy invariant).
///
/// # Errors
///
/// If the payload lacks `type`, or a `gatewayPort` that is a non-zero `u16`.
#[doc(hidden)]
pub fn decode_openclaw_hook_payload(obj: &HookObject) -> Result<DecodedPresence> {
    let event = required_or_err(SOURCE_NAME, None, "type", |k| obj.get(k)?.as_str())?;
    let instance = gateway_instance(obj, event)?;
    let pid = obj
        .get(crate::source::decoder::PID_STAMP)
        .and_then(|p| p.as_i64())
        .and_then(crate::source::decoder::checked_pid);
    // Presence is ANNOUNCE-only: upstream fires `gateway_start` as a gateway
    // starts
    // (https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/plugins/hooks/lifecycle.md?plain=1#L36-L48),
    // and again only as a reload replaces or recovers this plugin, running just
    // the changed plugins' hooks
    // (https://github.com/openclaw/openclaw/blob/v2026.11.3/src/gateway/server-plugin-reload.ts#L442,
    // https://github.com/openclaw/openclaw/blob/v2026.11.3/src/gateway/server-plugin-reload.ts#L615,
    // https://github.com/openclaw/openclaw/blob/v2026.11.3/src/gateway/server-plugin-reload-cleanup.ts#L214-L219),
    // so a gateway already running when pixtuoid boots stays invisible until its
    // next event.
    // That is upstream's contract, not a hole to "fix" with a poll.
    let updates = match event {
        "gateway_start" => vec![DaemonPresenceUpdate::GatewayUp { pid }],
        "gateway_stop" => vec![DaemonPresenceUpdate::GatewayDown],
        "session_start" => vec![DaemonPresenceUpdate::SessionStarted],
        "session_end" => vec![DaemonPresenceUpdate::SessionEnded],
        // No turn, but as good a sign of a live gateway as any other event.
        "before_agent_run" if is_hidden_run(obj) => pid
            .map(|pid| DaemonPresenceUpdate::PidSeen { pid })
            .into_iter()
            .collect(),
        "before_agent_run" => vec![DaemonPresenceUpdate::TurnStarted {
            turn: turn_key(obj),
        }],
        "agent_end" => {
            // The plugin's `errored` is the turn's verdict. Degraded is sticky (no TTL
            // heals it), so a missing field is no evidence of an error.
            let failed = obj.get("errored").and_then(Value::as_bool) == Some(true);
            let turn = turn_key(obj);
            vec![if failed {
                DaemonPresenceUpdate::TurnFailed { turn }
            } else {
                DaemonPresenceUpdate::TurnEnded { turn }
            }]
        }
        // An unmapped forwarded hook is a benign skip, but it breadcrumbs at `warn`:
        // the consumers (the warn-floor log `pixtuoid doctor` scans, the counting
        // Layer) listen at warn, so a debug-level breadcrumb is invisible to them.
        other => {
            crate::source::drift::unknown_event(SOURCE_NAME, other);
            vec![]
        }
    };
    Ok(DecodedPresence {
        instance,
        updates,
        pid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::decoder::test_obj;
    use serde_json::json;

    const TEST_PORT: u64 = 18789;

    fn decode_full(mut v: Value) -> DecodedPresence {
        if let Some(o) = v.as_object_mut() {
            o.entry(GATEWAY_PORT_FIELD).or_insert(json!(TEST_PORT));
        }
        decode_openclaw_hook_payload(test_obj(&v)).expect("decodes")
    }

    fn decode(v: Value) -> Vec<DaemonPresenceUpdate> {
        decode_full(v).updates
    }

    #[test]
    fn gateway_start_decodes_to_gateway_up_with_pid() {
        assert_eq!(
            decode(json!({"type": "gateway_start", "_pid": 4242})),
            vec![DaemonPresenceUpdate::GatewayUp { pid: Some(4242) }]
        );
    }

    #[test]
    fn gateway_start_without_pid_is_gateway_up_none() {
        assert_eq!(
            decode(json!({"type": "gateway_start"})),
            vec![DaemonPresenceUpdate::GatewayUp { pid: None }]
        );
    }

    #[test]
    fn gateway_start_out_of_range_pid_is_dropped_not_truncated() {
        assert_eq!(
            decode(json!({"type": "gateway_start", "_pid": 4_294_967_297i64})),
            vec![DaemonPresenceUpdate::GatewayUp { pid: None }]
        );
    }

    #[test]
    fn nonpositive_pid_is_dropped_like_every_sibling_pid_ingest() {
        // kill(0)/kill(-n) target process GROUPS, so a bogus pid's ESRCH receipt
        // synthesizes an instant exit that flaps the LIVE gateway Down.
        assert_eq!(
            decode(json!({"type": "gateway_start", "_pid": -1})),
            vec![DaemonPresenceUpdate::GatewayUp { pid: None }]
        );
        assert_eq!(
            decode(json!({"type": "gateway_start", "_pid": 0})),
            vec![DaemonPresenceUpdate::GatewayUp { pid: None }]
        );
        for pid in [-1, 0] {
            let d = decode_full(json!({"type": "session_start", "sessionId": "s1", "_pid": pid}));
            assert_eq!(
                (d.updates, d.pid),
                (vec![DaemonPresenceUpdate::SessionStarted], None),
                "_pid {pid}"
            );
        }
    }

    #[test]
    fn gateway_stop_decodes_to_gateway_down() {
        assert_eq!(
            decode(json!({"type": "gateway_stop", "reason": "shutdown"})),
            vec![DaemonPresenceUpdate::GatewayDown]
        );
    }

    #[test]
    fn session_start_and_end_count_sessions() {
        assert_eq!(
            decode(json!({"type": "session_start", "sessionId": "s1", "sessionKey": "k1"})),
            vec![DaemonPresenceUpdate::SessionStarted]
        );
        assert_eq!(
            decode(
                json!({"type": "session_end", "sessionId": "s1", "reason": "idle", "messageCount": 4})
            ),
            vec![DaemonPresenceUpdate::SessionEnded]
        );
    }

    #[test]
    fn a_hidden_runs_start_shows_its_gateway_but_no_turn() {
        use crate::state::{DaemonState, SceneState};

        let flush = decode_full(json!({
            "type": "before_agent_run",
            "runId": "8f501985-fe21-409c-8f42-2c80a185d6c7",
            "sessionId": "internal-session-effects-8f501985-fe21-409c-8f42-2c80a185d6c7-a7697cb71ac942a4",
            "_pid": 58444,
        }));
        let instance = flush.instance.clone();
        let mut scene = SceneState::default();
        for msg in flush.into_msgs(SOURCE_NAME) {
            crate::source::daemon::apply_presence(
                &mut scene,
                &msg.key,
                msg.delta,
                std::time::SystemTime::UNIX_EPOCH,
            );
        }
        let gateway = scene.daemon(SOURCE_NAME, &instance).expect("a mascot");
        assert_eq!(
            (gateway.display_state(), gateway.current_pid),
            (DaemonState::Idle, Some(58444))
        );
    }

    #[test]
    fn before_agent_run_and_agent_end_pair_on_runid() {
        assert_eq!(
            decode(json!({"type": "before_agent_run", "runId": "run_1", "sessionId": "s1"})),
            vec![DaemonPresenceUpdate::TurnStarted {
                turn: TurnKey::Id("run_1".into())
            }]
        );
        assert_eq!(
            decode(json!({"type": "agent_end", "runId": "run_1", "sessionId": "s1"})),
            vec![DaemonPresenceUpdate::TurnEnded {
                turn: TurnKey::Id("run_1".into())
            }]
        );
    }

    /// `success` says nothing of a provider failure; the plugin's `errored` does.
    #[test]
    fn errored_alone_decides_a_failed_turn() {
        for success in [true, false] {
            assert_eq!(
                decode(json!({"type": "agent_end", "runId": "r", "sessionId": "s",
                              "success": success, "errored": true})),
                vec![DaemonPresenceUpdate::TurnFailed {
                    turn: TurnKey::Id("r".into())
                }],
                "success: {success}"
            );
        }
    }

    #[test]
    fn a_cancelled_turn_ends_without_degrading_the_gateway() {
        for v in [
            json!({"type": "agent_end", "runId": "run_1", "sessionId": "s1",
                      "success": false, "errored": false}),
            json!({"type": "agent_end", "runId": "run_1", "sessionId": "s1", "success": false}),
        ] {
            assert_eq!(
                decode(v.clone()),
                vec![DaemonPresenceUpdate::TurnEnded {
                    turn: TurnKey::Id("run_1".into())
                }],
                "an abort is an ordinary end, not a degradation: {v}"
            );
        }
    }

    #[test]
    fn agent_end_success_true_or_absent_decodes_to_turn_ended() {
        for v in [
            json!({"type": "agent_end", "runId": "r", "sessionId": "s", "success": true}),
            json!({"type": "agent_end", "runId": "r", "sessionId": "s"}),
        ] {
            assert_eq!(
                decode(v),
                vec![DaemonPresenceUpdate::TurnEnded {
                    turn: TurnKey::Id("r".into())
                }],
                "success:true/absent must never false-degrade a healthy gateway"
            );
        }
    }

    #[test]
    fn a_non_gateway_start_event_carries_its_gateway_pid() {
        let d = decode_full(json!({"type": "session_start", "sessionId": "s1", "_pid": 7777}));
        assert_eq!(
            (d.updates, d.pid),
            (vec![DaemonPresenceUpdate::SessionStarted], Some(7777))
        );
        let d = decode_full(json!({"type": "agent_end", "runId": "r", "_pid": 8888,
                                   "success": false, "errored": true}));
        assert_eq!(
            (d.updates, d.pid),
            (
                vec![DaemonPresenceUpdate::TurnFailed {
                    turn: TurnKey::Id("r".into())
                }],
                Some(8888)
            )
        );
    }

    #[test]
    fn unmapped_event_with_pid_emits_nothing_not_a_lone_pid_seen() {
        let d = decode_full(json!({"type": "model_call_started", "_pid": 5}));
        assert!(
            d.into_msgs(SOURCE_NAME).next().is_none(),
            "no lone PidSeen for an unmapped event"
        );
    }

    #[test]
    fn turn_without_runid_falls_back_to_session_key() {
        assert_eq!(
            decode(json!({"type": "before_agent_run", "sessionId": "s9"})),
            vec![DaemonPresenceUpdate::TurnStarted {
                turn: TurnKey::Id("s9".into())
            }]
        );
    }

    #[test]
    fn message_content_and_session_file_never_reach_the_updates() {
        let updates = decode(json!({
            "type": "agent_end",
            "runId": "run_1",
            "sessionId": "s1",
            "messages": [{"role": "assistant", "content": "SECRET_TEXT"}],
            "sessionFile": "/Users/x/.openclaw/agents/main/sessions/SECRET_PATH.jsonl",
            "prompt": "SECRET_PROMPT"
        }));
        let dbg = format!("{updates:?}");
        assert!(
            !dbg.contains("SECRET"),
            "no message/path content may leak: {dbg}"
        );
        assert_eq!(
            updates,
            vec![DaemonPresenceUpdate::TurnEnded {
                turn: TurnKey::Id("run_1".into())
            }]
        );
    }

    #[test]
    fn unmapped_event_types_are_skipped_not_errored() {
        for ty in [
            "heartbeat_prompt_contribution",
            "model_call_started",
            "after_tool_call",
            "before_compaction",
            "message_received",
        ] {
            assert!(
                decode(json!({"type": ty})).is_empty(),
                "{ty} must skip, not error"
            );
        }
    }

    #[test]
    fn malformed_payloads_are_errors_not_panics() {
        assert!(
            decode_openclaw_hook_payload(test_obj(&json!({"_pid": 1}))).is_err(),
            "missing type"
        );
    }

    #[test]
    fn two_gateway_ports_decode_to_two_distinct_instances() {
        let a = decode_full(json!({"type": "gateway_start", "gatewayPort": 18789, "_pid": 11}));
        let b = decode_full(json!({"type": "gateway_start", "gatewayPort": 19789, "_pid": 22}));
        assert_eq!(a.instance.as_str(), "18789");
        assert_eq!(b.instance.as_str(), "19789");
        assert_ne!(a.instance, b.instance);
    }

    #[test]
    fn every_event_type_carries_the_gateway_identity() {
        for ty in [
            "gateway_start",
            "gateway_stop",
            "session_start",
            "session_end",
            "before_agent_run",
            "agent_end",
        ] {
            let d = decode_full(json!({"type": ty, "gatewayPort": 19789, "sessionId": "s1"}));
            assert_eq!(d.instance.as_str(), "19789", "{ty} lost its identity");
        }
    }

    #[test]
    fn an_unusable_gateway_port_rejects_the_whole_payload() {
        for bad in [
            json!(0),
            json!(-1),
            json!(65_536),
            json!(4_294_967_297i64),
            json!("18789"),
            json!(18789.5),
            json!(null),
        ] {
            let v = json!({"type": "gateway_start", "gatewayPort": bad, "_pid": 5});
            assert!(
                decode_openclaw_hook_payload(test_obj(&v)).is_err(),
                "gatewayPort {bad} must be rejected"
            );
        }
    }

    #[test]
    fn a_rejected_gateway_port_is_display_safe_in_the_error() {
        let bad = json!("18\u{202e}78\u{7f}9");
        let v = json!({"type": "gateway_start", "gatewayPort": bad, "_pid": 5});
        let msg = decode_openclaw_hook_payload(test_obj(&v))
            .expect_err("an unusable port is rejected")
            .to_string();
        assert!(
            !msg.contains(['\u{202e}', '\u{7f}']),
            "a hostile gatewayPort reached the terminal sink: {msg:?}"
        );
        assert!(msg.contains("must be a port in 1..=65535"), "got: {msg}");
    }

    #[test]
    fn a_port_less_payload_is_rejected() {
        let err =
            decode_openclaw_hook_payload(test_obj(&json!({"type": "gateway_start", "_pid": 7})))
                .expect_err("no gateway to key it on");
        assert!(
            matches!(err, DecodeError::Missing { field, .. } if field == GATEWAY_PORT_FIELD),
            "got: {err:?}"
        );
    }

    #[test]
    fn a_valid_port_breadcrumbs_nothing() {
        let logs = crate::test_capture::capture_logs(|| {
            decode_openclaw_hook_payload(test_obj(
                &json!({"type": "gateway_start", "gatewayPort": 18789}),
            ))
            .expect("decodes");
        });
        assert!(
            !logs.contains(crate::source::drift::TARGET),
            "a port-bearing payload must be silent, got:\n{logs}"
        );
    }

    #[test]
    fn turn_key_fallbacks_are_coarse_by_design() {
        assert_eq!(
            decode(json!({"type": "before_agent_run"})),
            vec![DaemonPresenceUpdate::TurnStarted {
                turn: TurnKey::Id("_".into())
            }]
        );
        assert_eq!(
            decode(json!({"type": "before_agent_run", "runId": "", "sessionId": "s5"})),
            vec![DaemonPresenceUpdate::TurnStarted {
                turn: TurnKey::Id("_".into())
            }],
            "an empty runId short-circuits to \"_\" (filter is after the or)"
        );
    }
}
