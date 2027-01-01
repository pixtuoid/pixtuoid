//! A recorded delegation's child, for copilot, omp, dsh and opencode.

use std::path::PathBuf;

use pixtuoid_core::harness::Drive;
use pixtuoid_core::harness::{HOOK_PAYLOADS, WireLine};
use pixtuoid_core::source::AgentEvent;

fn subagent_dir(cli: &str) -> PathBuf {
    super::captures::scenario_dir(cli, "subagent-hermetic")
}

fn lines(cli: &str, name: &str) -> Vec<WireLine> {
    super::captures::fixture_lines(&subagent_dir(cli).join(name))
}

fn copilot_transcript() -> PathBuf {
    const SRC: &str = "copilot";
    pixtuoid_core::harness::transcript_in(SRC, &subagent_dir(SRC))
        .unwrap_or_else(|found| panic!("one {SRC} transcript, found {found:?}"))
}

fn copilot_events() -> Vec<AgentEvent> {
    let transcript = copilot_transcript();
    let d = Drive::transcript_at("copilot", &transcript)
        .expect("copilot has a line decoder")
        .lines(super::captures::fixture_lines(&transcript));
    d.assert_clean("copilot delegation transcript");
    d.events
}

/// The parent's: omp writes each child inside a same-named DIR beside it.
fn omp_transcript() -> PathBuf {
    const SRC: &str = "omp";
    let dir = subagent_dir(SRC);
    let mut parents: Vec<_> = pixtuoid_core::harness::transcripts_in(SRC, &dir)
        .into_iter()
        .filter(|t| t.parent() == Some(dir.as_path()))
        .collect();
    assert_eq!(parents.len(), 1, "one parent transcript");
    parents.remove(0)
}

fn omp_events() -> Vec<AgentEvent> {
    let transcript = omp_transcript();
    let d = Drive::transcript_at("omp", &transcript)
        .expect("omp has a line decoder")
        .lines(super::captures::fixture_lines(&transcript));
    d.assert_clean("omp delegation transcript");
    d.events
}

fn dsh_events() -> Vec<AgentEvent> {
    let d = Drive::hooks().lines(lines("dsh", HOOK_PAYLOADS));
    d.assert_clean("dsh delegation hooks");
    d.events
}

fn opencode_events() -> Vec<AgentEvent> {
    let d = Drive::hooks().lines(lines("opencode", HOOK_PAYLOADS));
    d.assert_clean("opencode delegation hooks");
    d.events
}

#[test]
fn the_child_is_in_band_for_some_of_them_and_a_separate_file_for_others() {
    // Not cosmetic: where the child is ANNOUNCED in the parent's own stream, the
    // capture is two sprites and cannot sit under the conformance one-AgentId
    // rule. omp announces nothing — its child is a sibling transcript the
    // watcher discovers — so its parent capture is a single agent.
    for (cli, evs, in_band) in [
        ("copilot", copilot_events(), true),
        ("omp", omp_events(), false),
        ("dsh", dsh_events(), true),
        ("opencode", opencode_events(), true),
    ] {
        let ids: std::collections::BTreeSet<_> = evs.iter().map(AgentEvent::agent_id).collect();
        assert_eq!(
            ids.len() >= 2,
            in_band,
            "{cli}: in-band child announcement is {in_band}, got {} agent(s)",
            ids.len()
        );
    }
}

/// dsh's dispatch returns the child's id at launch, so its drain says nothing
/// about the child: still standing, and gone only on its own `session_end`.
#[test]
fn dsh_s_dispatch_end_leaves_its_running_child_standing() {
    use std::time::{Duration, SystemTime};

    use pixtuoid_core::harness::Fold;

    let lines = lines("dsh", HOOK_PAYLOADS);
    let raw: Vec<serde_json::Value> = lines
        .iter()
        .map(|l| serde_json::from_str(l.as_str()).expect("valid capture json"))
        .collect();
    // The root's session is the one the capture opens with.
    let ends = raw
        .iter()
        .position(|v| v["type"] == "session_end" && v["sessionId"] != raw[0]["sessionId"])
        .expect("the child's own end");
    let (hooks, mut fold) = (Drive::hooks(), Fold::default());
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    fold.feed(&hooks, &lines[..ends], t0);
    let (child, _) = fold
        .driven()
        .linked_child()
        .expect("the recording's child session");
    assert!(
        fold.driven()
            .scene
            .agents
            .get(&child)
            .is_some_and(|s| s.exiting_at.is_none()),
        "the dispatch's drain walked its running child out"
    );
    // Its own end alone: the root's, later, would cascade it out regardless.
    fold.feed(&hooks, &lines[ends..=ends], t0);
    let d = fold.finish();
    d.assert_clean("dsh delegation hooks");
    assert!(
        d.scene.agents[&child].exiting_at.is_some(),
        "its own session_end ends it"
    );
}
