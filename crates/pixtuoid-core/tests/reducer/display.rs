use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use pixtuoid_core::AgentId;
use pixtuoid_core::source::{AgentEvent, Transport};
use pixtuoid_core::state::SceneState;
use pixtuoid_core::state::reducer::Reducer;

use crate::{start_at, tool_use_start};

#[test]
fn session_start_with_cwd_derives_label_from_basename() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_transcript_path("/p/a.jsonl");
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "abc".into(),
            cwd: PathBuf::from("/Users/me/Desktop/pixtuoid"),
            parent_id: None,
        },
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
        Transport::Hook,
    );
    assert_eq!(&*scene.agents.get(&id).unwrap().label, "cc·pixtuoid");
}

#[test]
fn session_start_without_cwd_falls_back_to_cc_label() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_transcript_path("/p/a.jsonl");
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "claude-code".into(),
            session_id: "abc".into(),
            cwd: PathBuf::from(""),
            parent_id: None,
        },
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
        Transport::Hook,
    );
    assert_eq!(&*scene.agents.get(&id).unwrap().label, "cc#1");
}

#[test]
fn session_start_label_caps_a_pathologically_long_cwd_basename() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let long_cwd = PathBuf::from(format!("/tmp/{}", "x".repeat(300)));
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);

    let direct = AgentId::from_transcript_path("/p/direct.jsonl");
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: direct,
            source: "claude-code".into(),
            session_id: "d".into(),
            cwd: long_cwd.clone(),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );

    let upgraded = AgentId::from_transcript_path("/p/upgraded.jsonl");
    tool_use_start(
        &mut r,
        &mut scene,
        upgraded,
        Some("t-1"),
        Some("Bash: ls"),
        t0,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: upgraded,
            source: "claude-code".into(),
            session_id: "u".into(),
            cwd: long_cwd,
            parent_id: None,
        },
        t0 + Duration::from_secs(1),
        Transport::Hook,
    );

    let direct_label = scene.agents.get(&direct).unwrap().label.clone();
    let upgraded_label = scene.agents.get(&upgraded).unwrap().label.clone();
    assert!(
        upgraded_label.ends_with('…'),
        "sanity: the 300-char basename is ellipsized on the backfill path, got {upgraded_label:?}"
    );
    assert_eq!(
        &*direct_label, &*upgraded_label,
        "register_slot must mint the same capped label as the backfill upgrade"
    );
}

#[test]
fn ghost_label_counter_is_contiguous_after_named_sessions() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let named = AgentId::from_transcript_path("/p/named.jsonl");
    let ghost = AgentId::from_transcript_path("/p/ghost.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: named,
            source: "claude-code".into(),
            session_id: "named".into(),
            cwd: PathBuf::from("/Users/me/Desktop/pixtuoid"),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: ghost,
            source: "claude-code".into(),
            session_id: "ghost".into(),
            cwd: PathBuf::from(""),
            parent_id: None,
        },
        t0,
        Transport::Hook,
    );
    assert_eq!(&*scene.agents.get(&named).unwrap().label, "cc·pixtuoid");
    assert_eq!(&*scene.agents.get(&ghost).unwrap().label, "cc#1");
}

#[test]
fn session_start_codex_source_gets_cx_label() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_parts("codex", "sess-1");
    r.apply(
        &mut scene,
        AgentEvent::SessionStart {
            agent_id: id,
            source: "codex".into(),
            session_id: "sess-1".into(),
            cwd: PathBuf::from("/Users/me/work/myrepo"),
            parent_id: None,
        },
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
        Transport::Hook,
    );
    assert_eq!(&*scene.agents.get(&id).unwrap().label, "cx·myrepo");
}

#[test]
fn rename_updates_slot_label() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_transcript_path("/p/a.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    start_at(&mut r, &mut scene, id, t0);
    r.apply(
        &mut scene,
        AgentEvent::Rename {
            agent_id: id,
            label: "feature-dev:code-explorer".into(),
        },
        t0,
        Transport::Jsonl,
    );
    assert_eq!(
        &*scene.agents.get(&id).unwrap().label,
        "feature-dev:code-explorer"
    );
}

/// A transcript's label hint names a slot nothing has named, as its first
/// sight's `Rename` did, and nothing else.
#[test]
fn a_label_hint_names_only_a_slot_nothing_has_named() {
    let id = AgentId::from_transcript_path("/p/a.jsonl");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let start = || AgentEvent::SessionStart {
        agent_id: id,
        source: "claude-code".into(),
        session_id: "abc".into(),
        cwd: PathBuf::from("/work/repo"),
        parent_id: None,
    };
    let rename = |label: &str| AgentEvent::Rename {
        agent_id: id,
        label: label.into(),
    };
    let hint = |label: &str| AgentEvent::LabelHint {
        agent_id: id,
        label: label.into(),
    };
    let rows = [
        (
            "a cwd label takes it",
            vec![start(), hint("cc·title")],
            Some("cc·title"),
        ),
        (
            "a rename's name keeps",
            vec![start(), rename("cc·named"), hint("cc·title")],
            Some("cc·named"),
        ),
        (
            "a bare prefix never replaces a cwd label",
            vec![start(), hint("cc")],
            Some("cc·repo"),
        ),
        ("an absent slot stays absent", vec![hint("cc·title")], None),
    ];
    for (row, events, label) in rows {
        let mut scene = SceneState::uniform(4);
        let mut r = Reducer::new();
        for event in events {
            r.apply(&mut scene, event, t0, Transport::Jsonl);
        }
        let got = scene.agents.get(&id).map(|s| s.label.text());
        assert_eq!(got.as_deref(), label, "{row}");
    }
}

#[test]
fn rename_for_unknown_agent_is_noop() {
    let mut scene = SceneState::uniform(4);
    let mut r = Reducer::new();
    let id = AgentId::from_transcript_path("/p/missing.jsonl");
    r.apply(
        &mut scene,
        AgentEvent::Rename {
            agent_id: id,
            label: "x".into(),
        },
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000),
        Transport::Jsonl,
    );
    assert!(!scene.agents.contains_key(&id));
}
