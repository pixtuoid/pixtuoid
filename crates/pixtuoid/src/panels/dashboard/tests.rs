use super::*;

use std::path::Path;
use std::time::SystemTime;

use pixtuoid_core::AgentId;
use pixtuoid_core::state::{ActivityState, AgentSlot, FloorDesk, ToolKind, ToolUse};

use crate::panels::ui_state::UiState;

/// Build a slot with the fields the dashboard reads; the rest are inert.
fn mk_slot(
    id: AgentId,
    label: &str,
    desk: usize,
    floor: usize,
    parent_id: Option<AgentId>,
    state: ActivityState,
) -> AgentSlot {
    let now = SystemTime::UNIX_EPOCH;
    AgentSlot {
        agent_id: id,
        source: Arc::from("claude-code"),
        session_id: Arc::from("s"),
        cwd: Arc::from(Path::new("/repo")),
        label: label.into(),
        state,
        state_started_at: now,
        created_at: now,
        arrived_at: Some(now),
        last_event_at: now,
        exiting_at: None,
        desk: Some(FloorDesk::new(floor, desk)),
        tool_call_count: 0,
        running_ms: 0,
        unknown_cwd: false,
        parent_id,
        pid: None,
        model: None,
        effort: None,
        ultracode: false,
        tokens_used: 0,
        last_usage: None,
    }
}

fn id(p: &str) -> AgentId {
    AgentId::from_transcript_path(p)
}

#[test]
fn rows_are_tree_ordered_roots_by_desk_children_following_parent() {
    let a = id("/p/a.jsonl");
    let b = id("/p/b.jsonl");
    let a_sub = id("/p/a/subagents/agent-x.jsonl");

    let mut scene = SceneState::uniform(8);
    // Inserted out of desk order, and the child has a LATER desk than root `b`
    // — so BTreeMap/AgentId order would give a different answer.
    scene
        .agents
        .insert(b, mk_slot(b, "cc·b", 1, 0, None, ActivityState::Idle));
    scene
        .agents
        .insert(a, mk_slot(a, "cc·a", 0, 0, None, ActivityState::Idle));
    scene.agents.insert(
        a_sub,
        mk_slot(a_sub, "explorer", 5, 1, Some(a), ActivityState::Idle),
    );

    let rows = build_dashboard_rows(&scene, &DashboardFolds::default());

    let labels: Vec<String> = rows.iter().map(|r| r.name.to_string()).collect();
    assert_eq!(labels, ["cc·a", "explorer", "cc·b"]);

    let depths: Vec<u8> = rows.iter().map(|r| r.depth).collect();
    assert_eq!(depths, [0, 1, 0]);

    assert_eq!(rows[1].floor, Some(1));
    assert_eq!(rows[0].child_count, 1);
    assert_eq!(rows[2].child_count, 0);
}

/// An unseated agent has no desk to order by, so it lists after its seated
/// siblings, roots and one parent's subagents alike.
#[test]
fn an_unseated_agent_lists_after_its_seated_siblings() {
    let seated = id("/p/seated.jsonl");
    let unseated = id("/p/unseated.jsonl");
    let sub_seated = id("/p/seated/subagents/agent-s.jsonl");
    let sub_unseated = id("/p/seated/subagents/agent-u.jsonl");
    let unseat = |slot: AgentSlot| AgentSlot { desk: None, ..slot };

    let mut scene = SceneState::uniform(8);
    for slot in [
        mk_slot(seated, "cc·seated", 0, 0, None, ActivityState::Idle),
        unseat(mk_slot(
            unseated,
            "cc·unseated",
            0,
            0,
            None,
            ActivityState::Idle,
        )),
        mk_slot(
            sub_seated,
            "sub-seated",
            1,
            0,
            Some(seated),
            ActivityState::Idle,
        ),
        unseat(mk_slot(
            sub_unseated,
            "sub-unseated",
            0,
            0,
            Some(seated),
            ActivityState::Idle,
        )),
    ] {
        scene.agents.insert(slot.agent_id, slot);
    }

    let rows = build_dashboard_rows(&scene, &DashboardFolds::default());

    let labels: Vec<String> = rows.iter().map(|r| r.name.to_string()).collect();
    assert_eq!(
        labels,
        ["cc·seated", "sub-seated", "sub-unseated", "cc·unseated"]
    );
}

/// Two unseated namesakes are told apart as two on one floor are: the unseated
/// are counted as a group of their own.
#[test]
fn unseated_namesakes_each_carry_their_suffix() {
    let mut scene = SceneState::uniform(8);
    for agent in ["/p/a.jsonl", "/p/b.jsonl"].map(id) {
        let slot = mk_slot(agent, "cc·api", 0, 0, None, ActivityState::Idle);
        scene.agents.insert(agent, AgentSlot { desk: None, ..slot });
    }

    let rows = build_dashboard_rows(&scene, &DashboardFolds::default());

    let names: Vec<String> = rows.iter().map(|r| r.name.to_string()).collect();
    assert_ne!(names[0], names[1], "{names:?}");
}

/// A root plus `n` direct subagents (desks 1..=n, floor 1).
fn root_with_children(n: usize) -> (SceneState, AgentId, usize) {
    let root = id("/p/root.jsonl");
    let mut scene = SceneState::uniform(16);
    scene.agents.insert(
        root,
        mk_slot(root, "cc·root", 0, 0, None, ActivityState::Idle),
    );
    for i in 0..n {
        let c = id(&format!("/p/root/subagents/agent-{i}.jsonl"));
        scene.agents.insert(
            c,
            mk_slot(
                c,
                &format!("sub{i}"),
                1 + i,
                1,
                Some(root),
                ActivityState::Idle,
            ),
        );
    }
    (scene, root, n)
}

#[test]
fn orphan_whose_parent_is_absent_is_treated_as_root() {
    let ghost = id("/p/ghost.jsonl"); // never inserted into the scene
    let orphan = id("/p/orphan.jsonl");
    let mut scene = SceneState::uniform(8);
    scene.agents.insert(
        orphan,
        mk_slot(orphan, "cc·orphan", 0, 2, Some(ghost), ActivityState::Idle),
    );

    let rows = build_dashboard_rows(&scene, &DashboardFolds::default());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].depth, 0);
    assert_eq!(rows[0].floor, Some(2));
}

#[test]
fn root_over_threshold_auto_collapses_and_hides_its_subtree() {
    let (scene, _root, n) = root_with_children(AUTO_COLLAPSE_THRESHOLD + 1);
    let rows = build_dashboard_rows(&scene, &DashboardFolds::default());
    assert_eq!(
        rows.len(),
        1,
        "a >threshold root auto-collapses; subtree hidden"
    );
    assert!(rows[0].collapsed);
    assert_eq!(rows[0].child_count, n);
}

#[test]
fn root_at_threshold_stays_expanded() {
    let (scene, _root, n) = root_with_children(AUTO_COLLAPSE_THRESHOLD);
    let rows = build_dashboard_rows(&scene, &DashboardFolds::default());
    assert_eq!(rows.len(), 1 + n, "≤threshold root stays expanded");
    assert!(!rows[0].collapsed);
}

#[test]
fn unfold_all_overrides_auto_collapse_and_sticks() {
    let (scene, root, n) = root_with_children(AUTO_COLLAPSE_THRESHOLD + 1);
    let mut folds = DashboardFolds::default();
    assert!(
        build_dashboard_rows(&scene, &folds)[0].collapsed,
        "auto-collapsed before the override"
    );
    folds.unfold_all([root]);
    let rows = build_dashboard_rows(&scene, &folds);
    assert!(
        !rows[0].collapsed,
        "explicit unfold overrides auto-collapse"
    );
    assert_eq!(rows.len(), 1 + n);
}

#[test]
fn fold_all_then_unfold_all_flip_every_root() {
    let (scene, root, _n) = root_with_children(2);
    let mut folds = DashboardFolds::default();
    folds.fold_all([root]);
    assert!(build_dashboard_rows(&scene, &folds)[0].collapsed);
    folds.unfold_all([root]);
    assert!(!build_dashboard_rows(&scene, &folds)[0].collapsed);
}

/// `agents`, each under the lead it names, at desks in that order.
fn seated(agents: &[(AgentId, Option<AgentId>)]) -> SceneState {
    let mut scene = SceneState::uniform(16);
    for (desk, &(agent, lead)) in agents.iter().enumerate() {
        let slot = mk_slot(agent, "cc\u{b7}x", desk, 0, lead, ActivityState::Idle);
        scene.agents.insert(agent, slot);
    }
    scene
}

/// The dashboard open on `scene`, its last row selected.
fn open_on_the_last_row(scene: &SceneState) -> UiState {
    let mut ui = UiState::new(
        &pixtuoid_scene::theme::NORMAL,
        crate::panels::welcome::WelcomeUi::from_detected(&[]),
        std::path::PathBuf::new(),
        None,
        crate::doctor::DriftSeen::default(),
    );
    ui.toggle_dashboard(scene);
    for _ in 1..scene.agents.len() {
        ui.dashboard_move(scene, 1);
    }
    ui
}

/// What the next frame lists: its rows' agents, and the selected one.
fn listed(ui: &mut UiState, scene: &SceneState) -> (Vec<AgentId>, Option<AgentId>) {
    let list = ui
        .build_frames(SystemTime::UNIX_EPOCH, scene, &[], false)
        .dashboard;
    let agents = list.rows.iter().map(|r| r.agent_id).collect();
    (agents, list.selected)
}

/// An agent with no subagents has nothing to fold, so one that came in since
/// the list was folded leaves the next press to unfold it.
#[test]
fn one_press_unfolds_the_list_after_a_plain_agent_came_in() {
    let (mut scene, root, _n) = root_with_children(2);
    let mut ui = open_on_the_last_row(&scene);
    ui.dashboard_fold_all(&scene);
    let plain = id("/p/plain.jsonl");
    let slot = mk_slot(plain, "cc·plain", 9, 0, None, ActivityState::Idle);
    scene.agents.insert(plain, slot);
    assert_eq!(listed(&mut ui, &scene).0, [root, plain], "premise: folded");

    ui.dashboard_fold_all(&scene);
    assert_eq!(
        listed(&mut ui, &scene).0.len(),
        scene.agents.len(),
        "one press lists every agent"
    );
}

/// Left and Right on an agent with no subagents leave the ones it dispatches
/// later as if neither was pressed: listed, or folded past the threshold.
#[test]
fn a_fold_key_on_a_plain_agent_leaves_its_later_subagents_alone() {
    let root = id("/p/team.jsonl");
    let team = |n: usize| {
        let kids = (0..n).map(|i| {
            (
                id(&format!("/p/team/subagents/agent-{i}.jsonl")),
                Some(root),
            )
        });
        seated(
            &std::iter::once((root, None))
                .chain(kids)
                .collect::<Vec<_>>(),
        )
    };
    type Press = fn(&mut UiState, &SceneState);
    let cases: [(&str, Press, usize, usize); 2] = [
        ("Left", |ui, s| ui.dashboard_fold_left(s), 1, 2),
        (
            "Right",
            |ui, s| ui.dashboard_fold_right(s),
            AUTO_COLLAPSE_THRESHOLD + 1,
            1,
        ),
    ];
    for (key, press, dispatched, rows) in cases {
        let mut ui = open_on_the_last_row(&team(0));
        press(&mut ui, &team(0));
        assert_eq!(listed(&mut ui, &team(dispatched)).0.len(), rows, "{key}");
    }
}

/// A subagent the list folds away hands the selection to its root, not to the
/// first row: under the key that folds every root, under Left on a subagent's
/// own subagent, since only a root folds, and in a family that folds itself.
#[test]
fn a_fold_over_the_selected_subagent_selects_its_root() {
    let (plain, root) = (id("/p/plain.jsonl"), id("/p/team.jsonl"));
    let kid = |i: usize| id(&format!("/p/team/subagents/agent-{i}.jsonl"));
    let team = |n: usize| {
        let kids = (0..n).map(|i| (kid(i), Some(root)));
        seated(
            &[(plain, None), (root, None)]
                .into_iter()
                .chain(kids)
                .collect::<Vec<_>>(),
        )
    };
    let nested = seated(&[
        (plain, None),
        (root, None),
        (kid(0), Some(root)),
        (kid(1), Some(kid(0))),
    ]);
    type Press = fn(&mut UiState, &SceneState);
    let cases: [(&str, SceneState, Press, Option<SceneState>); 3] = [
        (
            "every root",
            team(1),
            |ui, s| ui.dashboard_fold_all(s),
            None,
        ),
        ("Left", nested, |ui, s| ui.dashboard_fold_left(s), None),
        (
            "past the threshold",
            team(AUTO_COLLAPSE_THRESHOLD),
            |_, _| {},
            Some(team(AUTO_COLLAPSE_THRESHOLD + 1)),
        ),
    ];
    for (fold, before, press, grown) in cases {
        let mut ui = open_on_the_last_row(&before);
        let (rows, selected) = listed(&mut ui, &before);
        assert_eq!(rows.len(), before.agents.len(), "{fold}: premise, unfolded");
        assert_eq!(
            selected,
            rows.last().copied(),
            "{fold}: premise, a subagent"
        );

        press(&mut ui, &before);
        let after = grown.as_ref().unwrap_or(&before);
        assert_eq!(
            listed(&mut ui, after),
            (vec![plain, root], Some(root)),
            "{fold}"
        );
    }
}

/// The keys of one frame each act on what the one before left: after a fold
/// took the selected subagent's row, the next is about its root.
#[test]
fn a_key_in_a_folds_own_frame_acts_on_its_root() {
    let [root, below] = ["root", "below"].map(|name| id(&format!("/p/{name}.jsonl")));
    let kid = id("/p/root/subagents/agent-0.jsonl");
    let scene = seated(&[(root, None), (kid, Some(root)), (below, None)]);
    let folded = || {
        let mut ui = open_on_the_last_row(&scene);
        ui.dashboard_move(&scene, -1);
        assert_eq!(ui.dashboard.selected, Some(kid), "premise: the subagent");
        ui.dashboard_fold_left(&scene);
        ui
    };

    let mut ui = folded();
    ui.dashboard_move(&scene, 1);
    assert_eq!(ui.dashboard.selected, Some(below), "Down");
    assert_eq!(folded().dashboard_focus(&scene), Some(root), "focus");
    assert_eq!(folded().dashboard_jump(&scene), Some(0), "Enter");
}

/// `n` flat root agents at desks/floors `0..n` — `floor == desk` here so
/// `resolve_floor` is checkable, and rows come back in desk order (`rows[i] == i`).
fn flat_rows(n: usize) -> Vec<DashboardRow> {
    let mut scene = SceneState::uniform(n.max(1));
    for i in 0..n {
        let a = id(&format!("/p/{i}.jsonl"));
        scene.agents.insert(
            a,
            mk_slot(a, &format!("cc·{i}"), i, i, None, ActivityState::Idle),
        );
    }
    build_dashboard_rows(&scene, &DashboardFolds::default())
}

#[test]
fn move_selection_steps_and_clamps() {
    let rows = flat_rows(3);
    let r = |i: usize| rows[i].agent_id;
    assert_eq!(move_selection(&rows, Some(r(0)), 1), Some(r(1)));
    assert_eq!(
        move_selection(&rows, Some(r(2)), 1),
        Some(r(2)),
        "clamp at bottom"
    );
    assert_eq!(
        move_selection(&rows, Some(r(0)), -1),
        Some(r(0)),
        "clamp at top"
    );
}

#[test]
fn reanchor_keeps_visible_else_first() {
    let (scene, rows) = (SceneState::uniform(1), flat_rows(3));
    let r = |i: usize| rows[i].agent_id;
    assert_eq!(
        reanchor_selection(&scene, &rows, Some(r(1))),
        Some(r(1)),
        "visible kept"
    );
    let gone = id("/p/gone.jsonl");
    assert_eq!(
        reanchor_selection(&scene, &rows, Some(gone)),
        Some(r(0)),
        "vanished -> first"
    );
    assert_eq!(reanchor_selection(&scene, &rows, None), Some(r(0)));
    assert_eq!(reanchor_selection(&scene, &[], Some(r(0))), None);
}

#[test]
fn resolve_floor_finds_selected_agents_floor() {
    let mut rows = flat_rows(4);
    assert_eq!(resolve_floor(&rows, rows[2].agent_id), Some(2));
    assert_eq!(resolve_floor(&rows, id("/p/absent.jsonl")), None);
    rows[3].floor = None;
    assert_eq!(resolve_floor(&rows, rows[3].agent_id), None, "unseated");
}

#[test]
fn clamp_scroll_keeps_selection_in_view() {
    let rows = flat_rows(10);
    let r = |i: usize| rows[i].agent_id;
    assert_eq!(
        clamp_scroll(&rows, Some(r(0)), 0, 4),
        0,
        "top already in view"
    );
    assert_eq!(
        clamp_scroll(&rows, Some(r(5)), 0, 4),
        2,
        "scroll down: 5+1-4"
    );
    assert_eq!(
        clamp_scroll(&rows, Some(r(1)), 5, 4),
        1,
        "scroll up above window"
    );
    assert_eq!(
        clamp_scroll(&rows, Some(r(3)), 2, 4),
        2,
        "already visible -> unchanged"
    );
}

#[test]
fn clamp_scroll_edge_cases() {
    let rows = flat_rows(6);
    let r = |i: usize| rows[i].agent_id;
    assert_eq!(clamp_scroll(&rows, None, 3, 4), 0, "no selection -> 0");
    assert_eq!(
        clamp_scroll(&rows, Some(id("/p/gone.jsonl")), 3, 4),
        3,
        "selection not in rows -> scroll unchanged"
    );
    // A zero-height viewport must not panic (saturating arithmetic).
    let _ = clamp_scroll(&rows, Some(r(5)), 0, 0);
}

#[test]
fn build_rows_carries_requires_action_and_running_state() {
    let w = id("/p/w.jsonl");
    let a = id("/p/a.jsonl");
    let mut scene = SceneState::uniform(8);
    scene.agents.insert(
        w,
        mk_slot(
            w,
            "cc·w",
            0,
            0,
            None,
            ActivityState::RequiresAction {
                reason: Some(Arc::from("permission")),
            },
        ),
    );
    scene.agents.insert(
        a,
        mk_slot(
            a,
            "cc·a",
            1,
            0,
            None,
            ActivityState::Running {
                item: Some(ToolUse {
                    tool_use_id: None,
                    detail: Some("Edit: x".into()),
                    kind: ToolKind::Edit,
                }),
            },
        ),
    );
    let rows = build_dashboard_rows(&scene, &DashboardFolds::default());
    for (row, agent) in rows.iter().zip([w, a]) {
        assert_eq!(row.activity.as_ref(), Some(&scene.agents[&agent].state));
    }
}

/// A row reads its agent's name as that floor's badges do: two namesakes on a
/// floor carry their suffixes, and one upstairs, told apart by its floor,
/// reads bare.
#[test]
fn namesake_rows_read_their_floors_nameplates() {
    let (a, b, up) = (id("/p/a.jsonl"), id("/p/b.jsonl"), id("/p/up.jsonl"));
    let mut scene = SceneState::uniform(2);
    for (agent, desk, floor) in [(a, 0, 0), (b, 1, 0), (up, 0, 1)] {
        let slot = mk_slot(agent, "cc·api", desk, floor, None, ActivityState::Idle);
        scene.agents.insert(agent, slot);
    }
    let rows = build_dashboard_rows(&scene, &DashboardFolds::default());
    let row = |agent| {
        rows.iter()
            .find(|r| r.agent_id == agent)
            .map(|r| r.name.clone())
            .expect("a row per agent")
    };
    for (agent, floor) in [(a, 0), (b, 0), (up, 1)] {
        let on_floor =
            (scene.agents.values()).filter(|a| a.desk.is_some_and(|desk| desk.floor == floor));
        let namesakes = pixtuoid_scene::nameplate::Namesakes::of(on_floor);
        assert_eq!(row(agent), namesakes.nameplate(&scene.agents[&agent]));
    }
    assert_ne!(row(a), row(b));
    assert_eq!(row(up).to_string(), "cc·api");
}

#[test]
fn build_dashboard_rows_empty_scene_is_empty() {
    let scene = SceneState::uniform(8);
    assert!(build_dashboard_rows(&scene, &DashboardFolds::default()).is_empty());
}
