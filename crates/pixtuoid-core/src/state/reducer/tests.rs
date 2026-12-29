use super::label_prefix_for;
use crate::source::registry;

#[test]
fn every_registered_source_has_two_char_label_prefix() {
    for src in registry::registered_source_names() {
        let prefix = label_prefix_for(src);
        assert_eq!(
            prefix.chars().count(),
            2,
            "source {src:?} has no 2-char label prefix (got {prefix:?}) — fix its module's `DESCRIPTOR`"
        );
    }
}

/// Only a derivation fallback (ordinal ghost / bare prefix) may be upgraded by
/// a later back-fill; a cwd- or Rename-derived label is real information.
#[test]
fn rename_classification_and_upgradability_cover_each_provenance() {
    use super::classify_rename;
    use crate::state::{LabelProvenance, SlotLabel};
    for (label, source, expect) in [
        ("cx", "codex", LabelProvenance::PrefixFallback),
        ("cc·repo", "claude-code", LabelProvenance::Renamed),
        ("code-explorer", "claude-code", LabelProvenance::Renamed),
        ("cc#3", "claude-code", LabelProvenance::Renamed),
        ("", "claude-code", LabelProvenance::Renamed),
    ] {
        assert_eq!(
            classify_rename(label, source).provenance(),
            expect,
            "{label:?} under source {source:?} must classify as {expect:?}"
        );
    }
    assert!(SlotLabel::ordinal_ghost("cc#3").is_upgradable());
    assert!(SlotLabel::ordinal_ghost("#1").is_upgradable());
    assert!(SlotLabel::prefix_fallback("cx").is_upgradable());
    assert!(!SlotLabel::cwd_derived("cc·repo").is_upgradable());
    assert!(!SlotLabel::renamed("code-explorer").is_upgradable());
}

/// Every timing test derives its offsets FROM these constants, so mutating a
/// window also mutates each test's own expectation — only a direct pin catches
/// a collapsed or typo'd duration. Change it deliberately, never to pass.
#[test]
fn stale_timeout_constants_have_their_intended_durations() {
    use super::{
        PROOF_OF_LIFE_TTL, STALE_BLOCKED_TIMEOUT, STALE_IDLE_TIMEOUT, STALE_SHORT_IDLE_TIMEOUT,
        STALE_TOOL_TIMEOUT, STALE_UNKNOWN_CWD_TIMEOUT,
    };
    use std::time::Duration;
    assert_eq!(STALE_TOOL_TIMEOUT, Duration::from_secs(900));
    assert_eq!(STALE_IDLE_TIMEOUT, Duration::from_secs(1800));
    assert_eq!(STALE_BLOCKED_TIMEOUT, Duration::from_secs(3600));
    assert_eq!(STALE_UNKNOWN_CWD_TIMEOUT, Duration::from_secs(180));
    assert_eq!(STALE_SHORT_IDLE_TIMEOUT, Duration::from_secs(300));
    assert_eq!(PROOF_OF_LIFE_TTL, Duration::from_secs(150));
}

// Synthetic caps on an unregistered source, so the POLICY half stays covered
// for caps combinations the registered rows don't happen to spell.
#[test]
fn delegating_slot_with_hook_silent_caps_gets_the_blocked_window() {
    use super::{STALE_BLOCKED_TIMEOUT, STALE_TOOL_TIMEOUT, stale_threshold_with_caps};
    use crate::source::registry::SourceCaps;
    use crate::source::{AgentEvent, ToolDetail, Transport};
    use crate::{AgentId, Reducer, SceneState};
    use std::time::SystemTime;
    let caps = SourceCaps {
        exits_can_go_unseen: false,
        re_registers_each_turn: true,
        delegations_are_hook_silent: true,
        child_end_inference: crate::source::registry::ChildEndInference::TaskDrain,
        child_hooks_unnamed: false,
        brackets_turns: false,
        asking_calls_run_alone: false,
    };
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("hook-silent-cli", "/p");
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "hook-silent-cli".into(),
            session_id: "/p".into(),
            cwd: "/p".into(),
            parent_id: None,
        },
        SystemTime::UNIX_EPOCH,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::ToolUseStart {
            agent_id: id,
            tool_use_id: None,
            detail: Some(ToolDetail::Task),
            copy_id: None,
        },
        SystemTime::UNIX_EPOCH,
        Transport::Hook,
    );
    let slot = scene.agents.get(&id).unwrap();
    assert_eq!(
        stale_threshold_with_caps(slot, Some(caps)),
        STALE_BLOCKED_TIMEOUT,
        "hook-silent Delegating slot must get the blocked window"
    );
    assert_eq!(
        stale_threshold_with_caps(slot, None),
        STALE_TOOL_TIMEOUT,
        "without the cap, Delegating reaps on the tool timeout"
    );

    r.apply(
        &mut scene,
        AgentEvent::ToolUseStart {
            agent_id: id,
            tool_use_id: None,
            detail: Some(ToolDetail::Generic {
                display: "bash: ls".into(),
            }),
            copy_id: None,
        },
        SystemTime::UNIX_EPOCH,
        Transport::Hook,
    );
    let slot = scene.agents.get(&id).unwrap();
    assert_eq!(
        stale_threshold_with_caps(slot, Some(caps)),
        STALE_TOOL_TIMEOUT,
        "caps-on but non-Task detail must keep the tool timeout"
    );
}

#[test]
fn generic_tool_displaying_delegating_keeps_the_running_window() {
    use super::{STALE_TOOL_TIMEOUT, stale_threshold_with_caps};
    use crate::source::registry::SourceCaps;
    use crate::source::{AgentEvent, ToolDetail, Transport};
    use crate::{AgentId, Reducer, SceneState};
    use std::time::SystemTime;
    let caps = SourceCaps {
        exits_can_go_unseen: false,
        re_registers_each_turn: true,
        delegations_are_hook_silent: true,
        child_end_inference: crate::source::registry::ChildEndInference::TaskDrain,
        child_hooks_unnamed: false,
        brackets_turns: false,
        asking_calls_run_alone: false,
    };
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("hook-silent-cli", "/p");
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "hook-silent-cli".into(),
            session_id: "/p".into(),
            cwd: "/p".into(),
            parent_id: None,
        },
        SystemTime::UNIX_EPOCH,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::ToolUseStart {
            agent_id: id,
            tool_use_id: None,
            detail: Some(ToolDetail::Generic {
                display: "Delegating".into(),
            }),
            copy_id: None,
        },
        SystemTime::UNIX_EPOCH,
        Transport::Hook,
    );
    let slot = scene.agents.get(&id).unwrap();
    assert_eq!(
        stale_threshold_with_caps(slot, Some(caps)),
        STALE_TOOL_TIMEOUT,
        "a Generic tool spelling 'Delegating' must not ride the delegation carve-out"
    );
}

#[test]
fn an_action_request_is_evicted_on_apply_path_sweep() {
    use crate::AgentId;
    use crate::source::{AgentEvent, ToolDetail, Transport};
    use crate::state::SceneState;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    let mut r = super::Reducer::new();
    let mut scene = SceneState::uniform(4);
    let id = AgentId::from_transcript_path("/p/a.jsonl");
    let t0 = SystemTime::now();
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "s".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::ToolUseStart {
            agent_id: id,
            tool_use_id: Some("toolT".into()),
            detail: Some(ToolDetail::from("Bash")),
            copy_id: None,
        },
        t0,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::user_action_request(
            id,
            Some("perm".into()),
            crate::source::RequestKeys::default(),
        ),
        t0,
        Transport::Hook,
    );
    assert!(
        r.corr.action_requests.contains(&id),
        "request recorded while RequiresAction mid-tool"
    );

    // The UNRELATED event below is what runs sweep_exited on the APPLY path.
    r.apply(
        &mut scene,
        AgentEvent::SessionEnd {
            agent_id: id,
            as_child: false,
        },
        t0,
        Transport::Hook,
    );
    let later = t0 + super::EXIT_GRACE_WINDOW + Duration::from_secs(1);
    let other = AgentId::from_transcript_path("/p/other.jsonl");
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: other,
            source: "claude-code".into(),
            session_id: "s2".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        },
        later,
        Transport::Hook,
    );

    assert!(
        !scene.agents.contains_key(&id),
        "exited slot swept on the apply path"
    );
    assert!(
        !r.corr.action_requests.contains(&id),
        "apply-path sweep_exited must evict the action request (not only tick's retain)"
    );
}

/// Every attempt against every end it can meet, on both sides of each window.
#[test]
fn authorizes_decides_each_attempt_by_the_end_it_meets() {
    use super::{Attempt, AttemptKind, EXIT_GRACE_WINDOW, Refusal, Verdict};
    use crate::AgentId;
    use crate::source::{AgentEvent, Transport};
    use crate::state::SceneState;
    use crate::state::correlation::{CHILD_END_GATE_TTL, STRAGGLER_TTL};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    let id = AgentId::from_parts("codex", "s");
    let parent = AgentId::from_parts("codex", "p");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let ms = Duration::from_millis(1);
    let at = |kind, parent| Attempt { kind, parent };
    let (root, child) = (
        at(AttemptKind::Start, None),
        at(AttemptKind::Start, Some(parent)),
    );
    let (identity, child_identity) = (
        at(AttemptKind::Identity, None),
        at(AttemptKind::Identity, Some(parent)),
    );
    let (hook, jsonl) = (Transport::Hook, Transport::Jsonl);
    use Verdict::{Create, Refuse};
    let parent_start = AgentEvent::SessionStart {
        agent_id: parent,
        source: "codex".into(),
        session_id: "p".into(),
        cwd: PathBuf::from("/repo"),
        parent_id: None,
    };
    #[derive(Clone, Copy, Debug)]
    enum Parent {
        Lives,
        WalksOut,
        NoSlot,
    }
    #[derive(Clone, Copy, Debug)]
    enum End {
        Hook { as_child: bool },
        OwnTurn { parent: Parent },
    }

    // No slot: the attempt meets only the recorded end and its parent's slot.
    for (end, rows) in [
        (
            None,
            vec![
                (root, jsonl, t0, Create),
                (child, jsonl, t0, Create),
                (identity, hook, t0, Create),
            ],
        ),
        (
            Some(End::Hook { as_child: false }),
            vec![
                (root, hook, t0 + STRAGGLER_TTL - ms, Create),
                (
                    root,
                    jsonl,
                    t0 + STRAGGLER_TTL - ms,
                    Refuse(Refusal::HookOwnsRevival),
                ),
                (root, jsonl, t0 + STRAGGLER_TTL, Create),
                (
                    child,
                    jsonl,
                    t0 + STRAGGLER_TTL - ms,
                    Refuse(Refusal::Straggler),
                ),
                (
                    identity,
                    hook,
                    t0 + STRAGGLER_TTL - ms,
                    Refuse(Refusal::Straggler),
                ),
                (identity, hook, t0 + STRAGGLER_TTL, Create),
            ],
        ),
        (
            Some(End::Hook { as_child: true }),
            vec![
                (root, jsonl, t0 + STRAGGLER_TTL - ms, Create),
                (
                    child,
                    jsonl,
                    t0 + STRAGGLER_TTL - ms,
                    Refuse(Refusal::Straggler),
                ),
                (
                    identity,
                    hook,
                    t0 + STRAGGLER_TTL - ms,
                    Refuse(Refusal::Straggler),
                ),
                (
                    identity,
                    hook,
                    t0 + STRAGGLER_TTL,
                    Refuse(Refusal::ChildEnded),
                ),
                (identity, hook, t0 + CHILD_END_GATE_TTL, Create),
                (
                    child,
                    jsonl,
                    t0 + STRAGGLER_TTL,
                    Refuse(Refusal::ChildEnded),
                ),
                (
                    identity,
                    hook,
                    t0 + CHILD_END_GATE_TTL - ms,
                    Refuse(Refusal::ChildEnded),
                ),
                (child, jsonl, t0 + CHILD_END_GATE_TTL, Create),
            ],
        ),
        (
            Some(End::OwnTurn {
                parent: Parent::Lives,
            }),
            vec![
                (
                    child,
                    hook,
                    t0 + EXIT_GRACE_WINDOW - ms,
                    Refuse(Refusal::Straggler),
                ),
                (child, hook, t0 + EXIT_GRACE_WINDOW, Create),
                (
                    child,
                    jsonl,
                    t0 + EXIT_GRACE_WINDOW - ms,
                    Refuse(Refusal::Straggler),
                ),
                (child, jsonl, t0 + EXIT_GRACE_WINDOW, Create),
                (
                    child_identity,
                    hook,
                    t0 + STRAGGLER_TTL - ms,
                    Refuse(Refusal::Straggler),
                ),
                (child_identity, hook, t0 + STRAGGLER_TTL, Create),
                (
                    child_identity,
                    jsonl,
                    t0 + STRAGGLER_TTL - ms,
                    Refuse(Refusal::Straggler),
                ),
                (child_identity, jsonl, t0 + STRAGGLER_TTL, Create),
            ],
        ),
        (
            Some(End::OwnTurn {
                parent: Parent::WalksOut,
            }),
            vec![(
                child,
                hook,
                t0 + EXIT_GRACE_WINDOW,
                Refuse(Refusal::ChildEnded),
            )],
        ),
        (
            Some(End::OwnTurn {
                parent: Parent::NoSlot,
            }),
            vec![
                (
                    child,
                    hook,
                    t0 + EXIT_GRACE_WINDOW,
                    Refuse(Refusal::ChildEnded),
                ),
                (
                    child,
                    jsonl,
                    t0 + EXIT_GRACE_WINDOW,
                    Refuse(Refusal::ChildEnded),
                ),
                (
                    child_identity,
                    hook,
                    t0 + STRAGGLER_TTL,
                    Refuse(Refusal::ChildEnded),
                ),
                (
                    child_identity,
                    jsonl,
                    t0 + CHILD_END_GATE_TTL - ms,
                    Refuse(Refusal::ChildEnded),
                ),
                (child_identity, jsonl, t0 + CHILD_END_GATE_TTL, Create),
            ],
        ),
    ] {
        let mut r = super::Reducer::new();
        let mut scene = SceneState::uniform(4);
        match end {
            None => {}
            Some(End::Hook { as_child }) => r.corr.note_end(id, hook, as_child, t0),
            Some(End::OwnTurn { parent: p }) => {
                if !matches!(p, Parent::NoSlot) {
                    r.apply(&mut scene, parent_start.clone(), t0, hook);
                }
                if matches!(p, Parent::WalksOut)
                    && let Some(slot) = scene.agents.get_mut(&parent)
                {
                    slot.exiting_at = Some(t0);
                }
                r.corr.note_own_turn_end(id, t0);
            }
        }
        for (attempt, from, now, want) in rows {
            assert_eq!(
                r.authorizes(&scene, id, attempt, from, now),
                want,
                "end {end:?}, {from:?} at +{:?}",
                now.duration_since(t0)
            );
        }
    }

    // An end pixtuoid only inferred: no straggler window, and only a hook
    // re-admits the child, under its live parent, explicit or remembered.
    let mut r = super::Reducer::new();
    let mut scene = SceneState::uniform(4);
    r.apply(&mut scene, parent_start.clone(), t0, hook);
    r.corr
        .link_applied_parent(id, parent, crate::state::correlation::LinkedLife::Live);
    r.corr.note_removed(id, t0);
    let remembered = |kind| r.attempt(id, kind, None);
    assert!(
        remembered(AttemptKind::Start) == child,
        "a known child's parentless start is judged under its remembered parent"
    );
    for (attempt, from, want) in [
        (child, hook, Create),
        (child, jsonl, Refuse(Refusal::ChildEnded)),
        (remembered(AttemptKind::Identity), hook, Create),
    ] {
        assert_eq!(
            r.authorizes(&scene, id, attempt, from, t0 + ms),
            want,
            "{from:?}"
        );
    }

    // A slot: only a parentless start of an exiting root revives it, and a
    // transcript's only while no hook end owns its revival.
    let start = |parent_id| AgentEvent::SessionStart {
        agent_id: id,
        source: "codex".into(),
        session_id: "s".into(),
        cwd: PathBuf::from("/repo"),
        parent_id,
    };
    let end = AgentEvent::SessionEnd {
        agent_id: id,
        as_child: false,
    };
    let enrich = |revive| Verdict::Enrich { revive };
    for (ended_by, rows) in [
        (
            None,
            vec![(root, hook, enrich(false)), (root, jsonl, enrich(false))],
        ),
        (
            Some(hook),
            vec![
                (root, hook, enrich(true)),
                (root, jsonl, enrich(false)),
                (child, hook, enrich(false)),
            ],
        ),
        (Some(jsonl), vec![(root, jsonl, enrich(true))]),
    ] {
        let mut r = super::Reducer::new();
        let mut scene = SceneState::uniform(4);
        r.apply(&mut scene, start(None), t0, hook);
        if let Some(from) = ended_by {
            r.apply(&mut scene, end.clone(), t0, from);
        }
        for (attempt, from, want) in rows {
            assert_eq!(
                r.authorizes(&scene, id, attempt, from, t0 + ms),
                want,
                "ended by {ended_by:?}, {from:?}"
            );
        }
    }
    let mut r = super::Reducer::new();
    let mut scene = SceneState::uniform(4);
    r.apply(&mut scene, start(None), t0, hook);
    let child_id = AgentId::from_parts("codex", "child");
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: child_id,
            source: "codex".into(),
            session_id: "c".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: Some(id),
        },
        t0,
        hook,
    );
    r.apply(&mut scene, end, t0, hook);
    assert_eq!(
        r.authorizes(
            &scene,
            child_id,
            r.attempt(child_id, AttemptKind::Start, None),
            hook,
            t0 + ms
        ),
        enrich(false),
        "a cascaded subagent never revives in place"
    );

    // A child its own turn's end walked out: its next turn revives it under a
    // parent that lives or has no slot yet, and after no other end.
    let next_turn = at(AttemptKind::NextTurn, Some(parent));
    for (p, own_turn, want) in [
        (Parent::Lives, true, enrich(true)),
        (Parent::NoSlot, true, enrich(true)),
        (Parent::WalksOut, true, enrich(false)),
        (Parent::Lives, false, enrich(false)),
    ] {
        let mut r = super::Reducer::new();
        let mut scene = SceneState::uniform(4);
        if !matches!(p, Parent::NoSlot) {
            r.apply(&mut scene, parent_start.clone(), t0, hook);
        }
        r.apply(&mut scene, start(Some(parent)), t0, hook);
        if own_turn {
            r.corr.note_own_turn_end(id, t0);
        } else {
            r.corr.note_end(id, hook, true, t0);
        }
        for (agent, exiting) in [(id, true), (parent, matches!(p, Parent::WalksOut))] {
            if exiting && let Some(slot) = scene.agents.get_mut(&agent) {
                slot.exiting_at = Some(t0);
            }
        }
        assert_eq!(
            r.authorizes(&scene, id, next_turn, jsonl, t0 + ms),
            want,
            "parent {p:?}, own turn {own_turn}"
        );
    }
}

/// A parentless start that adopts its remembered parent makes the slot a
/// child again, which leaves with its parent's cascade, never in place (#246).
#[test]
fn an_exiting_root_that_adopts_its_remembered_parent_does_not_revive() {
    use crate::AgentId;
    use crate::source::{AgentEvent, Transport};
    use crate::state::SceneState;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    let id = AgentId::from_parts("codex", "orphaned-child");
    let parent = AgentId::from_parts("codex", "parent");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let start = AgentEvent::SessionStart {
        agent_id: id,
        source: "codex".into(),
        session_id: "c".into(),
        cwd: PathBuf::from("/repo"),
        parent_id: None,
    };
    let mut r = super::Reducer::new();
    let mut scene = SceneState::uniform(4);
    r.apply(&mut scene, start.clone(), t0, Transport::Hook);
    r.corr
        .link_applied_parent(id, parent, crate::state::correlation::LinkedLife::Live);
    r.apply(
        &mut scene,
        AgentEvent::SessionEnd {
            agent_id: id,
            as_child: false,
        },
        t0,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        start,
        t0 + Duration::from_millis(1),
        Transport::Hook,
    );
    let slot = &scene.agents[&id];
    assert_eq!(
        slot.parent_id,
        Some(parent),
        "the remembered parent is adopted"
    );
    assert!(
        slot.exiting_at.is_some(),
        "an adopted child does not revive in place"
    );
}

/// #242 on a slot that existed: its hook end refuses the life's stragglers
/// past the sweep, for the window and no longer.
#[test]
fn a_known_slots_hook_end_refuses_its_stragglers_past_the_sweep() {
    use crate::AgentId;
    use crate::source::{AgentEvent, Transport};
    use crate::state::SceneState;
    use crate::state::correlation::STRAGGLER_TTL;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    let id = AgentId::from_parts("claude-code", "known");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let ms = Duration::from_millis(1);
    let straggle = |r: &mut super::Reducer, scene: &mut SceneState, at| {
        r.apply(
            scene,
            AgentEvent::identity(id, "claude-code", "known", Some(PathBuf::from("/repo"))),
            at,
            Transport::Hook,
        );
        r.apply(
            scene,
            AgentEvent::ToolUseStart {
                agent_id: id,
                tool_use_id: Some("t".into()),
                detail: None,
                copy_id: None,
            },
            at,
            Transport::Hook,
        );
    };
    for (at, registers) in [(t0 + STRAGGLER_TTL - ms, false), (t0 + STRAGGLER_TTL, true)] {
        let mut r = super::Reducer::new();
        let mut scene = SceneState::uniform(4);
        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id: id,
                source: "claude-code".into(),
                session_id: "known".into(),
                cwd: PathBuf::from("/repo"),
                parent_id: None,
            },
            t0 - Duration::from_secs(1),
            Transport::Hook,
        );
        r.apply(
            &mut scene,
            AgentEvent::SessionEnd {
                agent_id: id,
                as_child: false,
            },
            t0,
            Transport::Hook,
        );
        r.tick(&mut scene, t0 + super::EXIT_GRACE_WINDOW + ms);
        assert!(!scene.agents.contains_key(&id), "fixture: swept");
        straggle(&mut r, &mut scene, at);
        assert_eq!(
            scene.agents.contains_key(&id),
            registers,
            "at +{:?}",
            at.duration_since(t0)
        );
    }
}

/// The exit's own authority decides what may undo it: within the straggler
/// window a session a hook ended resurrects only on a hook start, while one
/// its transcript ended may still resume from that transcript.
#[test]
fn a_transcript_first_sight_resurrects_only_what_a_transcript_ended() {
    use crate::AgentId;
    use crate::source::{AgentEvent, Transport};
    use crate::state::SceneState;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    let id = AgentId::from_transcript_path("/p/ended.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let start = AgentEvent::SessionStart {
        agent_id: id,
        source: "codex".into(),
        session_id: "s".into(),
        cwd: PathBuf::from("/repo"),
        parent_id: None,
    };
    let end = AgentEvent::SessionEnd {
        agent_id: id,
        as_child: false,
    };
    let exiting = |scene: &SceneState| scene.agents.get(&id).map(|s| s.exiting_at.is_some());
    // The watcher's first sight lands inside the walkout (codex writes its
    // rollout at exit): its last instant.
    let end_at = t0 + Duration::from_secs(1);
    let sight = end_at + super::EXIT_GRACE_WINDOW - Duration::from_millis(1);

    let mut r = super::Reducer::new();
    let mut scene = SceneState::uniform(4);
    r.apply(&mut scene, start.clone(), t0, Transport::Hook);
    r.apply(
        &mut scene,
        end.clone(),
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    r.apply(&mut scene, start.clone(), sight, Transport::Jsonl);
    assert_eq!(
        exiting(&scene),
        Some(true),
        "a file's first sight proves no life"
    );
    r.apply(&mut scene, start.clone(), sight, Transport::Hook);
    assert_eq!(exiting(&scene), Some(false), "a hook start resurrects");

    let mut r = super::Reducer::new();
    let mut scene = SceneState::uniform(4);
    r.apply(&mut scene, start.clone(), t0, Transport::Jsonl);
    r.apply(
        &mut scene,
        end,
        t0 + Duration::from_secs(1),
        Transport::Jsonl,
    );
    r.apply(&mut scene, start, sight, Transport::Jsonl);
    assert_eq!(
        exiting(&scene),
        Some(false),
        "a transcript-ended session resumes from its transcript"
    );
}

#[test]
fn resurrect_in_place_evicts_correlation_maps_but_keeps_proof_of_life() {
    use crate::AgentId;
    use crate::source::{AgentEvent, ToolDetail, Transport};
    use crate::state::SceneState;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    let mut r = super::Reducer::new();
    let mut scene = SceneState::uniform(4);
    // A source whose Task drain arms b1.
    let id = AgentId::from_parts("copilot", "/p/res-maps.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let session_start = |sid: &str| AgentEvent::SessionStart {
        agent_id: id,
        source: "copilot".into(),
        session_id: sid.into(),
        cwd: PathBuf::from("/repo"),
        parent_id: None,
    };
    r.apply(&mut scene, session_start("s"), t0, Transport::Hook);
    r.apply(
        &mut scene,
        AgentEvent::ToolUseStart {
            agent_id: id,
            tool_use_id: Some("t-gate".into()),
            detail: Some(ToolDetail::from("Bash")),
            copy_id: None,
        },
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::user_action_request(
            id,
            Some("perm".into()),
            crate::source::RequestKeys::default(),
        ),
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    // A dispatch that fully drains arms the b1 cascade.
    r.apply(
        &mut scene,
        AgentEvent::ToolUseStart {
            agent_id: id,
            tool_use_id: Some("task-1".into()),
            detail: Some(ToolDetail::from("Agent")),
            copy_id: None,
        },
        t0 + Duration::from_secs(2),
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::ToolUseEnd {
            agent_id: id,
            tool_use_id: Some("task-1".into()),
        },
        t0 + Duration::from_secs(3),
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::ProofOfLife { agent_id: id },
        t0 + Duration::from_secs(3),
        Transport::Hook,
    );
    assert!(
        r.corr.calls.newest_in_flight(&id).is_some(),
        "a call in flight"
    );
    assert!(r.corr.action_requests.contains(&id), "request populated");
    assert!(r.pending_b1_cascades.contains_key(&id), "cascade armed");
    assert!(
        r.corr.recent_proof_of_life.contains_key(&id),
        "vouch recorded"
    );

    // The resurrect must land inside the walkout window AND before the armed
    // cascade's grace elapses.
    r.apply(
        &mut scene,
        AgentEvent::SessionEnd {
            agent_id: id,
            as_child: false,
        },
        t0 + Duration::from_secs(4),
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        session_start("s2"),
        t0 + Duration::from_millis(4_500),
        Transport::Hook,
    );

    assert!(
        scene
            .agents
            .get(&id)
            .is_some_and(|s| s.exiting_at.is_none()),
        "resurrected"
    );
    assert!(
        r.corr.calls.newest_in_flight(&id).is_none(),
        "resurrect must end the dead life's calls"
    );
    assert!(
        !r.corr.action_requests.contains(&id),
        "resurrect must evict the dead life's action request"
    );
    assert!(
        !r.pending_b1_cascades.contains_key(&id),
        "resurrect must disarm the dead life's pending b1 cascade"
    );
    assert!(
        r.corr.recent_proof_of_life.contains_key(&id),
        "the vouch must SURVIVE resurrection — the process is alive"
    );
}

/// Past the GATE's `CHILD_END_GATE_TTL` the entry is deliberately RETAINED:
/// a parentless revival re-links through its `parent_id` across an unbounded
/// turn gap, so the link rides the longer relink budget. (Pruning at the gate's
/// TTL is what made a multi-turn child idle >90s come back an orphan.)
#[test]
fn child_lifecycle_is_stamped_on_sweep_and_pruned_by_gc() {
    use crate::AgentId;
    use crate::source::{AgentEvent, Transport};
    use crate::state::SceneState;
    use crate::state::correlation::ChildEnd;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    let mut r = super::Reducer::new();
    let mut scene = SceneState::uniform(4);
    let parent = AgentId::from_parts("codex", "lifecycle-parent");
    let child = AgentId::from_parts("codex", "lifecycle-child");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let session_start = |agent_id, sid: &str, parent_id| AgentEvent::SessionStart {
        agent_id,
        source: "codex".into(),
        session_id: sid.into(),
        cwd: PathBuf::from("/repo"),
        parent_id,
    };
    r.apply(
        &mut scene,
        session_start(parent, "lifecycle-parent", None),
        t0,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        session_start(child, "lifecycle-child", Some(parent)),
        t0,
        Transport::Hook,
    );
    assert!(
        !r.corr.lifecycles.contains_key(&parent),
        "a root registration records no lifecycle"
    );
    let entry = r.corr.lifecycles.get(&child).expect("child link recorded");
    assert_eq!(entry.parent_id, Some(parent));
    assert!(entry.child_end.is_none(), "alive — no gc clock yet");

    // Neither end below is `as_child`, so only sweep_exited can stamp the clock.
    r.apply(
        &mut scene,
        AgentEvent::SessionEnd {
            agent_id: parent,
            as_child: false,
        },
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );
    let swept = t0 + Duration::from_secs(1) + super::EXIT_GRACE_WINDOW + Duration::from_secs(1);
    r.tick(&mut scene, swept);
    assert!(!scene.agents.contains_key(&child), "child swept");
    assert!(
        r.corr
            .lifecycles
            .get(&child)
            .is_some_and(|e| matches!(e.child_end, Some(ChildEnd::Inferred(_)))),
        "sweep_exited must stamp an inferred end for a child whose end wasn't as_child"
    );

    r.tick(
        &mut scene,
        swept + super::CHILD_END_GATE_TTL + Duration::from_secs(1),
    );
    assert_eq!(
        r.corr.lifecycles.get(&child).and_then(|e| e.parent_id),
        Some(parent),
        "the parent link must outlive the end GATE it does not share a purpose with"
    );

    r.tick(
        &mut scene,
        swept + super::CHILD_END_RELINK_TTL + Duration::from_secs(1),
    );
    assert!(
        !r.corr.lifecycles.contains_key(&child),
        "gc must prune an ended entry past CHILD_END_RELINK_TTL"
    );
}

/// A late link records the child's lifecycle as a linked start does, so its
/// next life re-joins the parent (#246).
#[test]
fn a_parent_link_records_the_child_lifecycle() {
    use crate::AgentId;
    use crate::source::{AgentEvent, Transport};
    use crate::state::SceneState;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    let mut r = super::Reducer::new();
    let mut scene = SceneState::uniform(4);
    let [parent, child] = ["parent", "child"].map(|s| AgentId::from_parts("antigravity", s));
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for agent_id in [parent, child] {
        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id,
                source: "antigravity".into(),
                session_id: "s".into(),
                cwd: PathBuf::from("/repo"),
                parent_id: None,
            },
            t0,
            Transport::Hook,
        );
    }
    r.apply(
        &mut scene,
        AgentEvent::ParentLink {
            agent_id: child,
            parent_id: parent,
        },
        t0,
        Transport::Hook,
    );
    let entry = r.corr.lifecycles.get(&child).expect("child link recorded");
    assert_eq!(entry.parent_id, Some(parent));
    assert!(entry.child_end.is_none(), "alive — no gc clock yet");
}

/// A synthetic stream of one iteration a second through the REAL reducer: a
/// per-event leak (a missed prune site) grows a map ~linearly and blows the bound.
#[test]
fn correlation_maps_stay_bounded_across_a_long_stream() {
    use super::{CHILD_END_RELINK_TTL, STRAGGLER_TTL};
    use crate::AgentId;
    use crate::source::{AgentEvent, ToolDetail, Transport};
    use crate::state::SceneState;
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    /// The widest steady-state working set at one iteration a second:
    /// `lifecycles` keeps each iteration's child end for `CHILD_END_RELINK_TTL`,
    /// and its unregistered id's and codex session's hook ends for `STRAGGLER_TTL`.
    const STEADY: usize =
        (CHILD_END_RELINK_TTL.as_secs() + 2 * STRAGGLER_TTL.as_secs()) as usize + 1;
    /// Twice the steady state and a third of the stream: a bound that merely
    /// clears the steady state proves nothing about a slow leak.
    const MAX_CORR_ENTRIES: usize = 2 * STEADY;
    const ITERS: u64 = 3 * MAX_CORR_ENTRIES as u64;
    let mut r = super::Reducer::new();
    let mut scene = SceneState::uniform(32);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    let mut peak = r.corr.sizes().map(|(name, _)| (name, 0));

    for i in 0..ITERS {
        let now = t0 + Duration::from_secs(i);
        let a = AgentId::from_parts("claude-code", &format!("s{i}"));

        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id: a,
                source: "claude-code".into(),
                session_id: format!("s{i}"),
                cwd: PathBuf::from("/repo"),
                parent_id: None,
            },
            now,
            Transport::Hook,
        );
        // A background dispatch's child that never registers.
        r.apply(
            &mut scene,
            AgentEvent::ParentLink {
                agent_id: AgentId::from_parts("claude-code", &format!("b{i}")),
                parent_id: a,
            },
            now,
            Transport::Hook,
        );
        // A foreground one whose dispatch never ends.
        r.apply(
            &mut scene,
            AgentEvent::Dispatched {
                agent_id: AgentId::from_parts("claude-code", &format!("f{i}")),
                parent_id: a,
                tool_use_id: "task0".into(),
            },
            now,
            Transport::Jsonl,
        );
        r.apply(
            &mut scene,
            AgentEvent::ToolUseStart {
                agent_id: a,
                tool_use_id: Some("task1".into()),
                detail: Some(ToolDetail::Task),
                copy_id: None,
            },
            now,
            Transport::Hook,
        );
        r.apply(
            &mut scene,
            AgentEvent::ToolUseEnd {
                agent_id: a,
                tool_use_id: Some("task1".into()),
            },
            now,
            Transport::Hook,
        );
        r.apply(
            &mut scene,
            AgentEvent::ToolUseStart {
                agent_id: a,
                tool_use_id: Some("gate1".into()),
                detail: Some(ToolDetail::Generic {
                    display: "Bash".into(),
                }),
                copy_id: None,
            },
            now,
            Transport::Hook,
        );
        r.apply(
            &mut scene,
            AgentEvent::user_action_request(
                a,
                Some("perm".into()),
                crate::source::RequestKeys::default(),
            ),
            now,
            Transport::Hook,
        );
        r.apply(
            &mut scene,
            AgentEvent::ProofOfLife { agent_id: a },
            now,
            Transport::Hook,
        );
        r.apply(
            &mut scene,
            AgentEvent::Usage {
                agent_id: a,
                fresh_tokens: 1,
                reading_id: Some(format!("msg_{i}")),
                copy_id: None,
            },
            now,
            Transport::Jsonl,
        );
        r.apply(
            &mut scene,
            AgentEvent::ModelInfo {
                agent_id: a,
                model: Some("claude-opus-5-5".into()),
                effort: None,
            },
            now,
            Transport::Jsonl,
        );
        r.apply(
            &mut scene,
            AgentEvent::SessionEnd {
                agent_id: a,
                as_child: true,
            },
            now,
            Transport::Hook,
        );
        // A turn-bracketing session whose transcript is live work, so the turn
        // and caught-up maps fill too. Its call and reading carry the one copy
        // every session re-reads, as forks do: an id outlives its last reader
        // by `COPY_RETENTION`, longer than this stream.
        let c = AgentId::from_parts("codex", &format!("c{i}"));
        let copy = || Some(crate::source::CopyId::new("fork-copy"));
        let turn = crate::state::TurnKey::Id(format!("t{i}").into());
        for (event, transport) in [
            (
                AgentEvent::SessionStart {
                    agent_id: c,
                    source: "codex".into(),
                    session_id: format!("c{i}"),
                    cwd: PathBuf::from("/repo"),
                    parent_id: None,
                },
                Transport::Hook,
            ),
            (
                AgentEvent::Backlog {
                    agent_id: c,
                    replaying: false,
                },
                Transport::Jsonl,
            ),
            (
                AgentEvent::TurnStart {
                    agent_id: c,
                    turn: turn.clone(),
                },
                Transport::Jsonl,
            ),
            (
                AgentEvent::ToolUseStart {
                    agent_id: c,
                    tool_use_id: Some("call1".into()),
                    detail: None,
                    copy_id: copy(),
                },
                Transport::Jsonl,
            ),
            (
                AgentEvent::Usage {
                    agent_id: c,
                    fresh_tokens: 1,
                    reading_id: None,
                    copy_id: copy(),
                },
                Transport::Jsonl,
            ),
            (
                AgentEvent::TurnEnd {
                    agent_id: c,
                    turn: Some(turn),
                },
                Transport::Jsonl,
            ),
            (
                AgentEvent::SessionEnd {
                    agent_id: c,
                    as_child: false,
                },
                Transport::Hook,
            ),
        ] {
            r.apply(&mut scene, event, now, transport);
        }
        // An UNREGISTERED id (fresh each iter) stamps a hook end.
        r.apply(
            &mut scene,
            AgentEvent::SessionEnd {
                agent_id: AgentId::from_parts("claude-code", &format!("u{i}")),
                as_child: false,
            },
            now,
            Transport::Hook,
        );
        // An ORPHAN Task (no SessionStart or Identity) registers no slot, so it
        // keeps no record.
        r.apply(
            &mut scene,
            AgentEvent::ToolUseStart {
                agent_id: AgentId::from_parts("claude-code", &format!("o{i}")),
                tool_use_id: Some("orphan".into()),
                detail: Some(ToolDetail::Task),
                copy_id: None,
            },
            now,
            Transport::Hook,
        );

        r.tick(&mut scene, now);

        for ((name, l), (_, p)) in r.corr.sizes().into_iter().zip(peak.iter_mut()) {
            *p = (*p).max(l);
            assert!(
                l <= MAX_CORR_ENTRIES,
                "Correlation map `{name}` grew to {l} at iter {i} (> {MAX_CORR_ENTRIES}) — a prune site is missing"
            );
        }
    }

    for (name, p) in peak {
        assert!(
            p > 0,
            "Correlation map `{name}` was never populated — its bound check was vacuous"
        );
    }
}

/// A transcript tool or backlog line registers no slot: a Task it starts keeps
/// no record, and a backlog marker it carries is kept by id, which the tick
/// reaps while no slot holds it.
#[test]
fn the_tick_reaps_what_an_id_no_slot_holds_left() {
    use crate::AgentId;
    use crate::source::{AgentEvent, ToolDetail, Transport};
    use crate::state::SceneState;
    use std::time::{Duration, SystemTime};

    let mut r = super::Reducer::new();
    let mut scene = SceneState::uniform(4);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let id = AgentId::from_parts("claude-code", "never-registered");
    let task = AgentEvent::ToolUseStart {
        agent_id: id,
        tool_use_id: Some("task1".into()),
        detail: Some(ToolDetail::Task),
        copy_id: None,
    };
    r.apply(&mut scene, task, t0, Transport::Jsonl);
    let backlog = AgentEvent::Backlog {
        agent_id: id,
        replaying: false,
    };
    r.apply(&mut scene, backlog, t0, Transport::Jsonl);
    assert!(!scene.agents.contains_key(&id), "premise: no slot");
    assert!(r.corr.calls.len() == 0, "a Task with no slot keeps nothing");
    assert!(r.corr.caught_up.contains(&id), "premise: a marker kept");

    r.tick(&mut scene, t0);
    assert!(!r.corr.caught_up.contains(&id));
}

/// A label carries its cwd's basename, wire content, so the stale sweep logs it
/// as a `?` field.
#[test]
fn the_stale_sweep_logs_the_wire_label_escaped() {
    use super::STALE_IDLE_TIMEOUT;
    use crate::harness::sweep_through;
    use crate::source::{AgentEvent, Transport};
    use crate::test_capture::capture_logs;
    use crate::{AgentId, Reducer, SceneState};
    use std::time::{Duration, SystemTime};
    let mut scene = SceneState::uniform(1);
    let mut r = Reducer::new();
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: AgentId::from_parts("claude-code", "s"),
            source: "claude-code".into(),
            session_id: "s".into(),
            cwd: "/w/re\u{1b}]0;pwned\u{7}po\u{202e}Z".into(),
            parent_id: None,
        },
        SystemTime::UNIX_EPOCH,
        Transport::Hook,
    );
    let out = capture_logs(|| {
        let boot = SystemTime::UNIX_EPOCH;
        let stale_at = boot + STALE_IDLE_TIMEOUT + Duration::from_secs(1);
        sweep_through(&mut r, &mut scene, boot, stale_at);
    });
    assert!(out.contains("stale agent"), "got {out:?}");
    for raw in ['\u{1b}', '\u{7}', '\u{202e}'] {
        assert!(
            !out.contains(raw),
            "{raw:?} must not reach the log raw: {out:?}"
        );
    }
    assert!(
        out.contains(r"re\u{1b}]0;pwned\u{7}po\u{202e}Z"),
        "escaped, not dropped: {out:?}"
    );
}

/// Each stale slot logs its own line once, a slot its stale parent's cascade
/// takes in the same tick included.
#[test]
fn a_stale_child_under_a_stale_parent_logs_once() {
    use super::STALE_IDLE_TIMEOUT;
    use crate::harness::sweep_through;
    use crate::source::{AgentEvent, Transport};
    use crate::test_capture::capture_logs;
    use crate::{AgentId, Reducer, SceneState};
    use std::time::{Duration, SystemTime};
    let mut scene = SceneState::uniform(2);
    let mut r = Reducer::new();
    // The child sorts after its parent, so the parent's cascade reaches it first.
    let mut ids = ["p", "c"].map(|sid| AgentId::from_parts("claude-code", sid));
    ids.sort();
    let [parent, child] = ids;
    for (agent_id, parent_id) in [(parent, None), (child, Some(parent))] {
        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id,
                source: "claude-code".into(),
                session_id: format!("{agent_id:?}"),
                cwd: "/repo".into(),
                parent_id,
            },
            SystemTime::UNIX_EPOCH,
            Transport::Hook,
        );
    }
    let last_awake = SystemTime::UNIX_EPOCH + STALE_IDLE_TIMEOUT;
    sweep_through(&mut r, &mut scene, SystemTime::UNIX_EPOCH, last_awake);
    let stale_at = last_awake + Duration::from_secs(1);

    let out = capture_logs(|| r.tick(&mut scene, stale_at));
    for id in [parent, child] {
        let field = format!("agent_id={id:?}");
        let lines = out
            .lines()
            .filter(|l| l.contains("stale agent") && l.contains(&field))
            .count();
        assert_eq!(lines, 1, "{id:?}: {out}");
    }
    let out = capture_logs(|| r.tick(&mut scene, stale_at + Duration::from_secs(1)));
    assert!(!out.contains("stale agent"), "{out}");
}

/// A tick's scope passes read every live slot, so a per-slot call of a
/// `ScopeTree` pass, or one cascade per seed, would make its work quadratic.
#[test]
fn a_tick_walks_scope_in_linear_work() {
    use super::STALE_IDLE_TIMEOUT;
    use crate::harness::sweep_through;
    use crate::source::{AgentEvent, Transport};
    use crate::state::scope::VISITS;
    use crate::{AgentId, Reducer, SceneState};
    use std::time::{Duration, SystemTime};

    /// The elements one tick's scope loops read, over `slots` independent roots
    /// or one lineage `slots` deep, each past its window so both the
    /// exemption pass and the cascade walk all of them.
    fn tick_visits(slots: usize, deep: bool) -> usize {
        let mut scene = SceneState::uniform(slots);
        let mut r = Reducer::new();
        let mut parent_id = None;
        for i in 0..slots {
            let agent_id = AgentId::from_parts("claude-code", &format!("s{i}"));
            r.apply(
                &mut scene,
                AgentEvent::SessionStart {
                    agent_id,
                    source: "claude-code".into(),
                    session_id: format!("s{i}"),
                    cwd: "/repo".into(),
                    parent_id,
                },
                SystemTime::UNIX_EPOCH,
                Transport::Hook,
            );
            if deep {
                parent_id = Some(agent_id);
            }
        }
        assert_eq!(scene.agents.len(), slots);
        let last_awake = SystemTime::UNIX_EPOCH + STALE_IDLE_TIMEOUT;
        sweep_through(&mut r, &mut scene, SystemTime::UNIX_EPOCH, last_awake);
        VISITS.with(|v| v.set(0));
        r.tick(&mut scene, last_awake + Duration::from_secs(1));
        assert!(scene.agents.values().all(|s| s.exiting_at.is_some()));
        VISITS.with(std::cell::Cell::get)
    }

    const SLOTS: usize = 128;
    // Between linear's 2x and quadratic's 4x, with room for a linear count's fixed offset.
    const LINEAR_CEILING: usize = 3;
    for deep in [false, true] {
        let (once, twice) = (tick_visits(SLOTS, deep), tick_visits(2 * SLOTS, deep));
        assert!(
            once > 0,
            "the tick must reach the scope loops (deep: {deep})"
        );
        assert!(
            twice < LINEAR_CEILING * once,
            "doubling the slots must keep the tick's work under {LINEAR_CEILING}x \
             (deep: {deep}): {once} visits for {SLOTS} slots, {twice} for {}",
            2 * SLOTS
        );
    }
}

/// Every apply sweeps exited slots, and a seating pass walks the whole scene:
/// an apply that adds, removes or revives no slot runs no seating pass, and the
/// apply a slot leaves on runs one.
#[test]
fn a_sweep_seats_only_when_a_slot_leaves() {
    use super::EXIT_GRACE_WINDOW;
    use crate::source::{AgentEvent, Transport};
    use crate::state::{FloorDesk, MAX_FLOORS, SEATINGS};
    use crate::{AgentId, Reducer, SceneState};
    use std::time::{Duration, SystemTime};

    const APPLIES: usize = 16;
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let mut one_desk = [0; MAX_FLOORS];
    one_desk[0] = 1;
    let mut scene = SceneState::new(one_desk);
    let mut r = Reducer::new();
    let sessions = ["holder", "unseated"];
    let [holder, unseated] = sessions.map(|s| AgentId::from_parts("claude-code", s));
    for (agent_id, session) in [holder, unseated].into_iter().zip(sessions) {
        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id,
                source: "claude-code".into(),
                session_id: session.into(),
                cwd: "/repo".into(),
                parent_id: None,
            },
            t0,
            Transport::Hook,
        );
    }
    let desk = |scene: &SceneState, id| scene.agents[&id].desk;
    assert_eq!(desk(&scene, holder), Some(FloorDesk::new(0, 0)), "premise");
    assert_eq!(desk(&scene, unseated), None, "premise: one desk");
    let seatings = || SEATINGS.with(std::cell::Cell::get);
    SEATINGS.with(|n| n.set(0));

    for _ in 0..APPLIES {
        r.apply(
            &mut scene,
            AgentEvent::ProofOfLife { agent_id: unseated },
            t0,
            Transport::Hook,
        );
    }
    assert_eq!(seatings(), 0, "no slot left, so no desk freed");

    let end = AgentEvent::SessionEnd {
        agent_id: holder,
        as_child: false,
    };
    r.apply(&mut scene, end, t0, Transport::Hook);
    let walked_out = t0 + EXIT_GRACE_WINDOW + Duration::from_secs(1);
    r.apply(
        &mut scene,
        AgentEvent::ProofOfLife { agent_id: unseated },
        walked_out,
        Transport::Hook,
    );
    assert!(!scene.agents.contains_key(&holder), "premise: swept out");
    assert_eq!(seatings(), 1, "the apply its holder left on seats once");
    assert_eq!(desk(&scene, unseated), Some(FloorDesk::new(0, 0)));
}

/// An open turn showing no item is the agent between items, alive by its
/// turn: it is reaped on neither the tool's window alone nor the idle one.
#[test]
fn an_open_turn_showing_no_item_keeps_the_longer_of_the_tool_and_idle_windows() {
    use super::{STALE_IDLE_TIMEOUT, STALE_TOOL_TIMEOUT, stale_threshold_with_caps};
    use crate::source::registry::{ChildEndInference, SourceCaps};
    use crate::source::{AgentEvent, Transport};
    use crate::state::{ActivityState, TurnKey};
    use crate::{AgentId, Reducer, SceneState};
    use std::time::SystemTime;
    let caps = |short_idle: bool| SourceCaps {
        exits_can_go_unseen: short_idle,
        re_registers_each_turn: true,
        delegations_are_hook_silent: false,
        child_end_inference: ChildEndInference::None,
        child_hooks_unnamed: false,
        brackets_turns: true,
        asking_calls_run_alone: false,
    };
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("opencode", "ses_p");
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "opencode".into(),
            session_id: "/p".into(),
            cwd: "/p".into(),
            parent_id: None,
        },
        SystemTime::UNIX_EPOCH,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::TurnStart {
            agent_id: id,
            turn: TurnKey::Seq(1),
        },
        SystemTime::UNIX_EPOCH,
        Transport::Hook,
    );
    let slot = &scene.agents[&id];
    assert_eq!(slot.state, ActivityState::Running { item: None });
    assert_eq!(
        stale_threshold_with_caps(slot, Some(caps(true))),
        STALE_TOOL_TIMEOUT,
        "the short idle window is shorter than a tool's"
    );
    assert_eq!(
        stale_threshold_with_caps(slot, Some(caps(false))),
        STALE_IDLE_TIMEOUT
    );
}

/// The turn axis, and the slot's wait, over one agent's `Seq` stream, as `step`
/// checks them after each event.
mod turn_property {
    use std::time::{Duration, SystemTime};

    use proptest::prelude::*;

    use crate::source::{AgentEvent, RequestKeys, Resolution, ToolDetail, Transport};
    use crate::state::turns::SeqOracle;
    use crate::state::{ActivityState, TurnKey};
    use crate::{AgentId, Reducer, SceneState};

    fn id() -> AgentId {
        AgentId::from_parts("opencode", "ses_p")
    }

    fn t(at: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + at)
    }

    #[derive(Clone, Debug)]
    pub(super) enum Ev {
        Start(u64),
        End(Option<u64>),
        Tool(u8),
        ToolEnd(u8),
        Task(u8),
        Raise { call: Option<u8>, turn: Option<u64> },
        Approve(u8),
    }

    impl Ev {
        fn event(&self) -> AgentEvent {
            let call = |c: &u8| format!("c{c}");
            match self {
                Ev::Start(k) => AgentEvent::TurnStart {
                    agent_id: id(),
                    turn: TurnKey::Seq(*k),
                },
                Ev::End(k) => AgentEvent::TurnEnd {
                    agent_id: id(),
                    turn: k.map(TurnKey::Seq),
                },
                Ev::Tool(c) => AgentEvent::ToolUseStart {
                    agent_id: id(),
                    tool_use_id: Some(call(c)),
                    detail: Some(ToolDetail::from("bash")),
                    copy_id: None,
                },
                Ev::Task(c) => AgentEvent::ToolUseStart {
                    agent_id: id(),
                    tool_use_id: Some(call(c)),
                    detail: Some(ToolDetail::Task),
                    copy_id: None,
                },
                Ev::ToolEnd(c) => AgentEvent::ToolUseEnd {
                    agent_id: id(),
                    tool_use_id: Some(call(c)),
                },
                Ev::Raise { call: c, turn } => AgentEvent::user_action_request(
                    id(),
                    Some(format!("{self:?}")),
                    RequestKeys {
                        tool_use_id: c.as_ref().map(call),
                        turn: turn.map(TurnKey::Seq),
                        ..RequestKeys::default()
                    },
                ),
                Ev::Approve(c) => AgentEvent::UserActionResolved {
                    agent_id: id(),
                    by: Resolution::Approved(call(c)),
                },
            }
        }
    }

    fn see(oracle: &mut SeqOracle, ev: &Ev) {
        match ev {
            Ev::Start(k) => oracle.start(*k),
            Ev::End(k) => oracle.end(*k),
            _ => {}
        }
    }

    pub(super) fn seeded() -> (Reducer, SceneState) {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        r.apply(
            &mut scene,
            AgentEvent::SessionStart {
                agent_id: id(),
                source: "opencode".into(),
                session_id: "ses_p".into(),
                cwd: "/p".into(),
                parent_id: None,
            },
            t(0),
            Transport::Hook,
        );
        (r, scene)
    }

    /// Apply `ev` as the `n`th event, then check the turn axis, and that the slot
    /// waits, and says why, as its requests do.
    pub(super) fn step(
        r: &mut Reducer,
        scene: &mut SceneState,
        oracle: &mut SeqOracle,
        n: u64,
        ev: &Ev,
    ) -> Result<(), String> {
        r.apply(scene, ev.event(), t(n), Transport::Hook);
        see(oracle, ev);
        let state = &scene.agents[&id()].state;
        let open = r.corr.turns.open(&id()).cloned();
        if *state == (ActivityState::Running { item: None }) && open.is_none() {
            return Err(format!(
                "after {ev:?}: Running with no item and no turn open"
            ));
        }
        if open.is_some() && *state == ActivityState::Idle {
            return Err(format!("after {ev:?}: Idle with turn {open:?} open"));
        }
        let requests = &r.corr.action_requests;
        let waits = (requests.contains(&id())).then(|| ActivityState::RequiresAction {
            reason: requests.reason(&id()),
        });
        let shown = matches!(state, ActivityState::RequiresAction { .. }).then(|| state.clone());
        if shown != waits {
            return Err(format!(
                "after {ev:?}: {state:?}, its requests say {waits:?}"
            ));
        }
        if open != oracle.open() {
            return Err(format!(
                "after {ev:?}: turn {open:?} open, the stream's newest unended start is {:?}",
                oracle.open()
            ));
        }
        Ok(())
    }

    fn ev() -> impl Strategy<Value = Ev> {
        let call = 0u8..3;
        prop_oneof![
            (0u64..5).prop_map(Ev::Start),
            proptest::option::of(0u64..5).prop_map(Ev::End),
            call.clone().prop_map(Ev::Tool),
            call.clone().prop_map(Ev::ToolEnd),
            call.clone().prop_map(Ev::Task),
            call.clone().prop_map(Ev::Approve),
            (proptest::option::of(call), proptest::option::of(0u64..5))
                .prop_map(|(call, turn)| Ev::Raise { call, turn }),
        ]
    }

    proptest! {
        #[test]
        fn every_event_keeps_the_turn_axis_property(evs in proptest::collection::vec(ev(), 0..24)) {
            let (mut r, mut scene) = seeded();
            let mut oracle = SeqOracle::default();
            for (n, ev) in (1..).zip(&evs) {
                if let Err(e) = step(&mut r, &mut scene, &mut oracle, n, ev) {
                    return Err(TestCaseError::fail(e));
                }
            }
        }
    }
}

/// Every order of two turns' brackets and a request gated in the first, on a
/// `Seq` stream, keeps the turn-axis property after each event.
#[test]
fn every_order_of_two_turns_and_a_gated_request_keeps_the_property() {
    use crate::state::turns::SeqOracle;
    use turn_property::{Ev, seeded, step};
    let events = [
        Ev::Start(1),
        Ev::End(Some(1)),
        Ev::Start(2),
        Ev::End(Some(2)),
        Ev::Raise {
            call: None,
            turn: Some(1),
        },
    ];
    let mut orders = 0;
    let mut check = |order: &[usize]| {
        let (mut r, mut scene) = seeded();
        let mut oracle = SeqOracle::default();
        for (n, &i) in (1..).zip(order) {
            if let Err(e) = step(&mut r, &mut scene, &mut oracle, n, &events[i]) {
                panic!("order {order:?}: {e}");
            }
        }
        orders += 1;
    };
    // Heap's algorithm: every permutation once.
    let mut order: Vec<usize> = (0..events.len()).collect();
    let mut c = vec![0; order.len()];
    check(&order);
    let mut i = 0;
    while i < order.len() {
        if c[i] < i {
            order.swap(if i % 2 == 0 { 0 } else { c[i] }, i);
            check(&order);
            c[i] += 1;
            i = 0;
        } else {
            c[i] = 0;
            i += 1;
        }
    }
    assert_eq!(orders, 120, "5! orders");
}

/// Every interleaving of one call's hook facts, in any order (per-connection
/// delivery, #242), with its transcript's start and end, in file order, at any
/// lag between arrivals: no step after an end shows the call, and every
/// interleaving ends alike with the call counted once.
#[test]
fn every_interleaving_of_a_calls_two_streams_ends_alike() {
    use crate::source::{AgentEvent, CopyId, ToolDetail, Transport};
    use crate::state::{ActivityState, ToolUse};
    use crate::{AgentId, Reducer, SceneState};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    let id = AgentId::from_parts("claude-code", "two-streams");
    let call = "toolu_c";
    let start =
        || AgentEvent::tool_use_start(id, Some(call.into()), Some(ToolDetail::from("Bash: ls")));
    let end = || AgentEvent::ToolUseEnd {
        agent_id: id,
        tool_use_id: Some(call.into()),
    };
    let hooks = [
        AgentEvent::ToolUsePending {
            agent_id: id,
            tool_use_id: call.into(),
            tool_name: Some("Bash".into()),
            turn: None,
        },
        start(),
        end(),
    ];
    let transcript = [start().with_copy_id(CopyId::new(call)), end()];
    let lags = [
        Duration::ZERO,
        Duration::from_secs(1),
        Duration::from_secs(10 * 60),
    ];
    let perms = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    let slots = hooks.len() + transcript.len();
    let gaps = u32::try_from(slots - 1).expect("a handful of gaps");
    let mut first: Option<ActivityState> = None;
    let mut runs = 0;
    for perm in perms {
        // Which arrivals are the transcript's: its lines stay in file order.
        for mask in (0u32..1 << slots).filter(|m| m.count_ones() == 2) {
            for lag_code in 0..lags.len().pow(gaps) {
                let (mut h, mut t) = (perm.iter(), transcript.iter());
                let order: Vec<(Transport, &AgentEvent)> = (0..slots)
                    .map(|k| match mask & (1 << k) {
                        0 => (Transport::Hook, &hooks[*h.next().expect("three hooks")]),
                        _ => (Transport::Jsonl, t.next().expect("two lines")),
                    })
                    .collect();
                let mut scene = SceneState::uniform(2);
                let mut r = Reducer::new();
                let mut at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
                r.apply(
                    &mut scene,
                    AgentEvent::SessionStart {
                        agent_id: id,
                        source: "claude-code".into(),
                        session_id: "two-streams".into(),
                        cwd: PathBuf::from("/repo"),
                        parent_id: None,
                    },
                    at,
                    Transport::Hook,
                );
                let mut code = lag_code;
                let mut ended = false;
                for (k, (from, event)) in order.iter().enumerate() {
                    if k > 0 {
                        at += lags[code % lags.len()];
                        code /= lags.len();
                    }
                    r.apply(&mut scene, (*event).clone(), at, *from);
                    ended |= matches!(event, AgentEvent::ToolUseEnd { .. });
                    let shows = matches!(
                        &scene.agents[&id].state,
                        ActivityState::Running {
                            item: Some(ToolUse { tool_use_id: Some(shown), .. }),
                        } if &**shown == call
                    );
                    assert!(
                        !(ended && shows),
                        "{order:?} at lags {lag_code}: step {k} shows the ended call"
                    );
                }
                let slot = &scene.agents[&id];
                assert_eq!(slot.tool_call_count, 1, "{order:?} at lags {lag_code}");
                match &first {
                    None => first = Some(slot.state.clone()),
                    Some(state) => assert_eq!(
                        &slot.state, state,
                        "{order:?} at lags {lag_code} ends otherwise"
                    ),
                }
                runs += 1;
            }
        }
    }
    assert_eq!(
        runs,
        6 * 10 * 81,
        "3! hook orders, 5C2 placements, 3^4 lags"
    );
}

/// A turn's end answers a wait that named its call, and a tool end naming no
/// call answers one bound by deduction, which named none: either lifts the
/// wait and closes its request.
#[test]
fn a_turn_end_or_an_unnamed_end_answers_a_wait_and_closes_its_request() {
    use crate::source::{AgentEvent, RequestKeys, ToolDetail, Transport};
    use crate::state::ActivityState;
    use crate::{AgentId, Reducer, SceneState};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime};

    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for turn in [true, false] {
        let (mut r, mut scene) = (Reducer::new(), SceneState::uniform(4));
        let id = AgentId::from_parts("claude-code", "answered");
        let start = AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "answered".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        };
        r.apply(&mut scene, start, t0, Transport::Hook);
        let mut keys = RequestKeys::default();
        if turn {
            keys.tool_use_id = Some("call_1".into());
        } else {
            let call = AgentEvent::tool_use_start(
                id,
                Some("call_1".into()),
                Some(ToolDetail::from("Bash")),
            );
            r.apply(&mut scene, call, t0, Transport::Hook);
        }
        let raise = AgentEvent::user_action_request(id, Some("permission".into()), keys);
        r.apply(&mut scene, raise, t0, Transport::Hook);
        assert!(
            matches!(
                scene.agents[&id].state,
                ActivityState::RequiresAction { .. }
            ) && r.corr.action_requests.contains(&id),
            "turn: {turn}: premise"
        );
        let end = if turn {
            AgentEvent::turn_end(id)
        } else {
            AgentEvent::ToolUseEnd {
                agent_id: id,
                tool_use_id: None,
            }
        };
        r.apply(
            &mut scene,
            end,
            t0 + Duration::from_secs(1),
            Transport::Hook,
        );
        assert!(
            !matches!(
                scene.agents[&id].state,
                ActivityState::RequiresAction { .. }
            ),
            "turn: {turn}: the end left the wait standing"
        );
        assert!(
            !r.corr.action_requests.contains(&id),
            "turn: {turn}: the answered request stayed open"
        );
    }
}

/// A field `folds_alike` passed over would join two orders of the merge check's
/// walk that differ only in it, and the check would lose one of them in silence.
#[cfg(feature = "harness")]
#[test]
fn reducers_that_differ_in_one_field_do_not_fold_alike() {
    use super::Reducer;
    use crate::AgentId;
    use std::time::SystemTime;
    let id = AgentId::from_parts("claude-code", "s");
    let (mut recalls, mut armed, mut numbered) = (Reducer::new(), Reducer::new(), Reducer::new());
    recalls.corr.caught_up.insert(id);
    armed.pending_b1_cascades.insert(id, SystemTime::UNIX_EPOCH);
    numbered.next_label_n += 1;
    assert!(Reducer::new().folds_alike(&Reducer::new()));
    for (field, other) in [
        ("corr", recalls),
        ("pending_b1_cascades", armed),
        ("next_label_n", numbered),
    ] {
        assert!(!Reducer::new().folds_alike(&other), "{field}");
    }
}
