//! Smoke test that `TuiRenderer::render` drives a real half-block frame end to end, not
//! just an in-memory `SceneState` capture.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use pixtuoid::dev::{RenderFrames, TuiRenderer};
use pixtuoid_core::state::{ActivityState, ToolUse};
use pixtuoid_core::{AgentId, AgentSlot, FloorDesk, SceneState};
use pixtuoid_scene::pack::OfficeArt;
use pixtuoid_scene::pack::load_bundled_pack;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

fn pack() -> Arc<OfficeArt> {
    static PACK: OnceLock<Arc<OfficeArt>> = OnceLock::new();
    Arc::clone(PACK.get_or_init(|| Arc::new(load_bundled_pack().expect("pack"))))
}

/// Build an `AgentSlot` for these render tests — fills the boilerplate fields so each
/// call site only varies what it cares about.
fn agent_slot(
    id: AgentId,
    session: &str,
    label: &str,
    desk: FloorDesk,
    state: ActivityState,
    now: SystemTime,
) -> AgentSlot {
    AgentSlot {
        agent_id: id,
        source: std::sync::Arc::from("claude-code"),
        session_id: std::sync::Arc::from(session),
        cwd: std::sync::Arc::from(PathBuf::from("/demo").as_path()),
        label: label.into(),
        state,
        state_started_at: now,
        created_at: now - Duration::from_secs(60),
        arrived_at: Some(now - Duration::from_secs(60)),
        last_event_at: now - Duration::from_secs(60),
        exiting_at: None,
        desk: Some(desk),
        tool_call_count: 0,
        running_ms: 0,
        unknown_cwd: false,
        parent_id: None,
        pid: None,
        model: None,
        effort: None,
        ultracode: false,
        tokens_used: 0,
        last_usage: None,
    }
}

#[test]
fn tui_renderer_render_paints_a_full_frame() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_716_286_800);
    let mut scene = SceneState::uniform(8);
    let id = AgentId::from_transcript_path("/demo/a.jsonl");
    scene.agents.insert(
        id,
        agent_slot(
            id,
            "s-1",
            "demo",
            FloorDesk::new(0, 0),
            ActivityState::Running {
                item: Some(ToolUse {
                    tool_use_id: Some(std::sync::Arc::from("t1")),
                    detail: Some(std::sync::Arc::from("Write")),
                    kind: pixtuoid_core::state::ToolKind::Edit,
                }),
            },
            now,
        ),
    );

    let backend = TestBackend::new(96, 36);
    let terminal = Terminal::new(backend).expect("terminal");
    let mut renderer = TuiRenderer::new(
        terminal,
        &pixtuoid_scene::theme::NORMAL,
        pixtuoid_scene::pet::PetKind::ALL
            .iter()
            .map(|&k| pixtuoid_scene::pet::Pet::defaulted(k))
            .collect(),
        pack(),
    );

    renderer.render(&scene, now).expect("render");

    // The 96×(36-1) scene area (one row reserved for the footer), doubled vertically
    // via half-block ⇒ 96 × 70.
    let buf = renderer.buf().expect("a frame");
    assert_eq!(buf.width(), 96);
    assert_eq!(buf.height(), 70);
}

/// `cancel_transition` must land the user on `to_floor` — leaving it at `from_floor`
/// silently reverts a user-initiated navigation with no UI signal.
#[test]
fn cancel_transition_lands_on_destination_floor() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_716_286_800);

    let mut caps = [0usize; pixtuoid_core::state::MAX_FLOORS];
    caps[0] = 8;
    caps[1] = 8;
    let mut scene = SceneState::new(caps);
    for (i, name) in ["a", "b"].iter().enumerate() {
        let id = AgentId::from_transcript_path(&format!("/demo/{name}.jsonl"));
        scene.agents.insert(
            id,
            agent_slot(
                id,
                &format!("s-{i}"),
                name,
                FloorDesk::new(i, 0),
                ActivityState::Idle,
                now,
            ),
        );
    }

    let backend = TestBackend::new(96, 36);
    let terminal = Terminal::new(backend).expect("terminal");
    let mut renderer = TuiRenderer::new(
        terminal,
        &pixtuoid_scene::theme::NORMAL,
        pixtuoid_scene::pet::PetKind::ALL
            .iter()
            .map(|&k| pixtuoid_scene::pet::Pet::defaulted(k))
            .collect(),
        pack(),
    );

    renderer.render(&scene, now).expect("initial render");
    assert_eq!(renderer.current_floor(), 0);

    renderer.navigate_floor(1, now);
    assert!(renderer.transition().is_some());
    assert_eq!(
        renderer.current_floor(),
        0,
        "current_floor stays at source until transition completes or cancels"
    );

    renderer.cancel_transition();
    assert!(renderer.transition().is_none());
    assert_eq!(
        renderer.current_floor(),
        1,
        "cancel_transition should snap to the destination floor"
    );
}

fn make_renderer() -> TuiRenderer<TestBackend> {
    let backend = TestBackend::new(96, 36);
    let terminal = Terminal::new(backend).expect("terminal");
    TuiRenderer::new(
        terminal,
        &pixtuoid_scene::theme::NORMAL,
        pixtuoid_scene::pet::PetKind::ALL
            .iter()
            .map(|&k| pixtuoid_scene::pet::Pet::defaulted(k))
            .collect(),
        pack(),
    )
}

#[test]
fn the_help_paints_only_while_open() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_716_286_800);
    let scene = SceneState::uniform(8);
    let mut r = make_renderer();
    let help_painted = |r: &TuiRenderer<TestBackend>| {
        let text: String = r
            .terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|c| c.symbol())
            .collect();
        text.contains("Keyboard")
    };
    let help = |open| RenderFrames {
        help_open: open,
        ..Default::default()
    };

    r.render(&scene, now).expect("render");
    assert!(!help_painted(&r));
    r.set_frames(help(true));
    r.render(&scene, now).expect("render");
    assert!(help_painted(&r));
    r.set_frames(help(false));
    r.render(&scene, now).expect("render");
    assert!(!help_painted(&r));
}
