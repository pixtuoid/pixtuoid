use super::office::{PAST_THE_TURN, REST_TICK};
use super::*;
use crate::anim::{Motion, frames_in};
use crate::character::test_support::make_slot;
use crate::layout::Viewport;
use pixtuoid_core::id::AgentId;
use pixtuoid_core::state::{ActivityState, FloorDesk, ToolUse};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn frame_layout_memo_matches_fresh_compute_across_hits_resizes_and_none() {
    let mut ctx = FloorCtx::new();
    let fresh =
        crate::layout::SceneLayout::compute(crate::layout::Viewport::full(192, 156), None, 0)
            .unwrap();
    let a = ctx.frame_layout(Viewport::full(192, 156), 0, t0()).unwrap();
    let b = ctx.frame_layout(Viewport::full(192, 156), 0, t0()).unwrap();
    // Pointer identity first: the value-equality below would still pass a reverted
    // `Arc::new((**l).clone())`.
    assert!(
        std::sync::Arc::ptr_eq(&a, &b),
        "a memo hit must share the memoized Arc, not deep-clone it"
    );
    for l in [&a, &b] {
        assert_eq!(l.walkable, fresh.walkable);
        assert_eq!(l.reachable, fresh.reachable);
        assert_eq!(l.home_desks.len(), fresh.home_desks.len());
    }
    let resized = ctx.frame_layout(Viewport::full(120, 100), 0, t0()).unwrap();
    let fresh_resized =
        crate::layout::SceneLayout::compute(crate::layout::Viewport::full(120, 100), None, 0)
            .unwrap();
    assert_eq!(resized.walkable, fresh_resized.walkable);
    // A too-small buffer is None and must not poison the memo.
    assert!(ctx.frame_layout(Viewport::full(3, 3), 0, t0()).is_none());
    assert_eq!(
        ctx.frame_layout(Viewport::full(192, 156), 0, t0())
            .unwrap()
            .walkable,
        fresh.walkable
    );
}

/// A new layout drops the router's cached paths, a height-only resize's and
/// an inset change's that keeps the corridor too: `route` never revalidates a
/// cached path against the mask, so a stale one would walk through the new
/// layout's walls.
#[test]
fn a_new_layout_drops_the_routers_cached_paths() {
    use crate::layout::Insets;
    use crate::pathfind::Router;
    let now = t0();
    let cache_a_route = |ctx: &mut FloorCtx, l: &crate::layout::SceneLayout| {
        let mut walkable = (0..l.buf_h)
            .flat_map(|y| (0..l.buf_w).map(move |x| crate::layout::Point { x, y }))
            .filter(|p| l.is_walkable(p.x, p.y));
        let from = walkable.next().expect("a walkable cell");
        let to = walkable.next_back().expect("another walkable cell");
        ctx.router.route(&l.walkable, from, to, to);
        assert!(!ctx.router.is_empty(), "the route was cached");
    };
    let mut ctx = FloorCtx::new();
    let l = ctx.frame_layout(Viewport::full(192, 156), 0, now).unwrap();
    cache_a_route(&mut ctx, &l);
    ctx.frame_layout(Viewport::full(192, 156), 0, now).unwrap();
    assert!(!ctx.router.is_empty(), "the same layout keeps its paths");
    ctx.frame_layout(Viewport::full(120, 100), 0, now).unwrap();
    assert!(ctx.router.is_empty(), "a new layout drops its paths");
    for h in 40..=240 {
        let Some(l) = ctx.frame_layout(Viewport::full(192, h), 0, now) else {
            continue;
        };
        cache_a_route(&mut ctx, &l);
        if ctx
            .frame_layout(Viewport::full(192, h + 1), 0, now)
            .is_some()
        {
            assert!(
                ctx.router.is_empty(),
                "192x{h} to 192x{} kept its paths",
                h + 1
            );
        }
    }
    let bare = Viewport::full(150, 163);
    let l = ctx.frame_layout(bare, 0, now).expect("lays out");
    cache_a_route(&mut ctx, &l);
    let inset = Viewport {
        insets: Insets {
            top: 1,
            ..Insets::default()
        },
        ..bare
    };
    let moved = ctx.frame_layout(inset, 0, now).expect("lays out");
    assert_eq!(moved.corridor, l.corridor, "setup: the corridor holds");
    assert_ne!(moved.walkable, l.walkable, "setup: the mask moves");
    assert!(ctx.router.is_empty(), "an inset change kept its paths");
}

#[test]
fn daemons_projects_onto_the_ground_floor_only() {
    use pixtuoid_core::state::{DaemonInstanceId, DaemonLiveness, DaemonPresence};
    let mut scene = SceneState::uniform(16);
    // TWO gateways of one source, so the projection is also pinned to carry the
    // WHOLE roster (an `Option`-shaped projection would drop the second lobster).
    for port in ["18789", "19789"] {
        scene.insert_daemon(
            pixtuoid_core::source::openclaw::SOURCE_NAME,
            DaemonInstanceId::new(port).expect("non-empty"),
            DaemonPresence {
                liveness: DaemonLiveness::UP,
                active_sessions: 0,
                last_seen: SystemTime::UNIX_EPOCH,
                entered_at: SystemTime::UNIX_EPOCH,
                in_flight_turns: Default::default(),
                current_pid: Some(1),
            },
        );
    }
    assert_eq!(
        project_floor_scene(&scene, 0).scene().daemons().count(),
        2,
        "floor 0 carries EVERY gateway mascot"
    );
    assert_eq!(
        project_floor_scene(&scene, 1).scene().daemons().count(),
        0,
        "floor 1+ must NOT (render-once invariant)"
    );
}

#[test]
fn every_floor_carries_the_days_count() {
    let mut scene = make_scene(8, 2);
    let day = jiff::civil::date(2027, 1, 15);
    let today = pixtuoid_core::state::Today::new(day, 1_200_000, 38);
    scene.today = Some(today);
    for floor in 0..2 {
        assert_eq!(
            project_floor_scene(&scene, floor).scene().today,
            Some(today),
            "the sign upstairs reads it too, floor {floor}"
        );
    }
}

/// A floor past the building's projects as an empty one, agreeing with
/// `floor_agents`: the last real floor's agents don't leak through.
#[test]
fn a_floor_past_the_building_projects_empty() {
    use pixtuoid_core::state::MAX_FLOORS;
    let scene = make_scene(2 * MAX_FLOORS, 2);
    assert!(
        scene
            .agents
            .values()
            .any(|a| a.desk.is_some_and(|s| s.floor == MAX_FLOORS - 1))
    );
    assert!(floor_agents(&scene, MAX_FLOORS).next().is_none());
    let floor_scene = project_floor_scene(&scene, MAX_FLOORS);
    assert!(floor_scene.scene().agents.is_empty());
}

#[test]
fn door_anim_excludes_arrived_entry_profiles() {
    use crate::walk::WalkState;
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let id = AgentId::from_transcript_path("/p/door.jsonl");
    let mut fctx = FloorCtx::new();
    let mut walk = WalkState::default();
    let profile = WalkProfile {
        duration_ms: 2000,
        pause_ms: 300,
        path_len_octile: 500,
        v_cruise: 0.36,
        accel: 6.5e-4,
    };
    let window = profile.duration_ms + profile.pause_ms;
    walk.entry = Some(crate::walk::WalkLeg {
        started_at: t0,
        profile,
        from: crate::layout::Point { x: 0, y: 0 },
    });
    fctx.walks.insert(id, walk);

    fctx.recompute_door_anim_max_ms(t0 + Duration::from_millis(window - 1));
    assert_eq!(
        fctx.door_anim_max_ms, window,
        "in-flight entry walk should drive the door cosmetic window"
    );

    // Past arrival, even though WalkState.entry is never cleared for this agent.
    fctx.recompute_door_anim_max_ms(t0 + Duration::from_millis(window));
    assert_eq!(
        fctx.door_anim_max_ms, 0,
        "an arrived entry profile must not hold the door open for the agent's lifetime"
    );
}

#[test]
fn floor_ctx_default_equals_new() {
    let d = FloorCtx::default();
    assert_eq!(
        d.door_anim_max_ms, 0,
        "FloorCtx::default() must match new() (door_anim_max_ms == 0)"
    );
    assert!(d.walks.is_empty(), "default FloorCtx has no walks");
}

fn make_scene(n: usize, max_desks: usize) -> SceneState {
    let mut s = SceneState::uniform(max_desks);
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for i in 0..n {
        let id = AgentId::from_transcript_path(&format!("/p/{i}.jsonl"));
        s.agents.insert(
            id,
            AgentSlot {
                source: Arc::from("cc"),
                session_id: Arc::from(format!("s{i}").as_str()),
                cwd: Arc::from(Path::new("/repo")),
                label: format!("a{i}").into(),
                state_started_at: now,
                created_at: now,
                arrived_at: Some(now),
                last_event_at: now,
                desk: Some(FloorDesk::new(i / max_desks, i % max_desks)),
                ..make_slot(id, ActivityState::Idle)
            },
        );
    }
    s
}

#[test]
fn num_floors_with_overflow() {
    let scene = make_scene(20, 16);
    assert_eq!(num_floors(&scene), 2);
}

#[test]
fn num_floors_exact_fit() {
    let scene = make_scene(16, 16);
    assert_eq!(num_floors(&scene), 1);
}

#[test]
fn num_floors_empty() {
    let scene = make_scene(0, 16);
    assert_eq!(num_floors(&scene), 1);
}

/// A desk past the top floor counts the building as tall as it can be,
/// wherever it is counted: the session navigates the floors every
/// projection's `F{floor}/{floors}` names.
#[test]
fn a_desk_past_the_top_floor_counts_one_building() {
    let mut scene = make_scene(1, 1);
    for slot in scene.agents.values_mut() {
        slot.desk = Some(FloorDesk::new(MAX_FLOORS + 1, 0));
    }
    let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
    office.prepare(&scene, SystemTime::UNIX_EPOCH);
    assert_eq!(num_floors(&scene), MAX_FLOORS);
    assert_eq!(
        project_floor_scene(&scene, 0).floor_place().floors(),
        office.n_floors()
    );
}

#[test]
fn a_floors_projection_holds_its_agents_at_their_own_desks() {
    let scene = make_scene(20, 16);
    for (floor, indices) in [(0, 0..16), (1, 0..4)] {
        let floor_scene = project_floor_scene(&scene, floor);
        let mut desks: Vec<_> = floor_scene
            .scene()
            .agents
            .values()
            .map(|a| a.desk)
            .collect();
        desks.sort();
        let want: Vec<_> = indices
            .map(|index| Some(FloorDesk::new(floor, index)))
            .collect();
        assert_eq!(desks, want, "floor {floor}");
    }
}

/// A projection records where its floor stands, the one source a frame reads
/// its floor from: its index among the building's floors, and its layout seed.
#[test]
fn a_projection_records_where_its_floor_stands() {
    let scene = make_scene(20, 16);
    let floor_scene = project_floor_scene(&scene, 1);
    let floor_place = floor_scene.floor_place();
    assert_eq!((floor_place.index(), floor_place.floors()), (1, 2));
    assert!((floor_place.altitude() - 1.0).abs() < f32::EPSILON);
    assert_eq!(floor_scene.floor_seed(), floor_seed(1));
    let past = project_floor_scene(&scene, 3).floor_place();
    assert_eq!(
        (past.index(), past.floors()),
        (3, 4),
        "a floor past the building tops it"
    );
}

/// A stepped frame stands where its projection does, so nothing drawing it can
/// say it is another floor.
#[test]
fn a_stepped_frame_stands_where_its_projection_does() {
    let scene = make_scene(20, 16);
    let floor_scene = project_floor_scene(&scene, 1);
    let mut floor = PerFloor::new(Arc::new(crate::pack::test_office()));
    let mut office = PerOffice::new();
    let stepped = step_floor(
        &mut floor,
        office.stores(),
        FloorInputs {
            scene: &floor_scene,
            now: t0(),
            conditions: Conditions::default(),
            pets: PetInputs::default(),
        },
        Viewport::full(160, 96),
    )
    .expect("lays out");
    assert_eq!(stepped.frame.floor_place, floor_scene.floor_place());
}

/// A one-floor session lays its floor out from its own seed, a hero's variant,
/// in place of the ground floor's.
#[test]
fn a_one_floor_session_lays_out_its_own_seed() {
    let viewport = Viewport::full(160, 96);
    let mut session = FloorSession::new(Arc::new(crate::pack::test_office())).with_floor_seed(3);
    let stepped = session
        .step(
            FloorInputs {
                scene: &SceneState::uniform(16),
                now: t0(),
                conditions: Conditions::default(),
                pets: PetInputs::default(),
            },
            viewport,
        )
        .expect("lays out");
    let laid = |seed| crate::layout::SceneLayout::compute(viewport, None, seed).expect("lays out");
    assert_ne!(
        laid(3).walkable,
        laid(floor_seed(0)).walkable,
        "premise: the seeds lay out apart"
    );
    assert_eq!(stepped.layout.walkable, laid(3).walkable);
}

#[test]
fn num_floors_variable_capacities() {
    // F0: 0..4, F1: 4..12 — 6 agents span 2 floors
    let mut s = SceneState::new([4, 8, 6, 4, 2, 0, 0, 0, 0, 0]);
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    for i in 0..6 {
        let id = AgentId::from_transcript_path(&format!("/p/{i}.jsonl"));
        s.agents.insert(
            id,
            AgentSlot {
                source: Arc::from("cc"),
                session_id: Arc::from(format!("s{i}").as_str()),
                cwd: Arc::from(Path::new("/repo")),
                label: format!("a{i}").into(),
                state_started_at: now,
                created_at: now,
                arrived_at: Some(now),
                last_event_at: now,
                desk: Some(if i < 4 {
                    FloorDesk::new(0, i)
                } else {
                    FloorDesk::new(1, i - 4)
                }),
                ..make_slot(id, ActivityState::Idle)
            },
        );
    }
    assert_eq!(num_floors(&s), 2);
}

#[test]
fn transition_t_progresses() {
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let tr = FloorTransition::new(0, 1, start);

    assert!((tr.t(start) - 0.0).abs() < f32::EPSILON);

    let mid = start + Duration::from_millis(TRANSITION_DURATION_MS / 2);
    let t_mid = tr.t(mid);
    assert!(
        t_mid > 0.0 && t_mid < 1.0,
        "mid should be between 0 and 1, got {t_mid}"
    );

    let end = start + Duration::from_millis(TRANSITION_DURATION_MS);
    assert!((tr.t(end) - 1.0).abs() < f32::EPSILON);
    assert!(!tr.is_done(mid));
    assert!(tr.is_done(end));
}

#[test]
fn transition_t_clamps_past_duration() {
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let tr = FloorTransition::new(0, 1, start);

    let past = start + Duration::from_millis(TRANSITION_DURATION_MS + 1);
    assert!((tr.t(past) - 1.0).abs() < f32::EPSILON);
    assert!(tr.is_done(past));
}

fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000)
}

#[test]
fn light_steady_state_populated() {
    let mut dim = VacancyDim::new();
    let start = t0();
    for ms in (0..2 * VacancyDim::VACANCY_DEBOUNCE_MS).step_by(crate::anim::PAINT_FRAME_MS as usize)
    {
        let level = dim.tick(false, start + Duration::from_millis(ms));
        assert!(
            (level - 1.0).abs() < 1e-6,
            "populated steady state drifted: ms={ms} level={level}"
        );
    }
}

#[test]
fn light_holds_during_debounce_window() {
    let mut dim = VacancyDim::new();
    let start = t0();
    dim.tick(true, start);
    let level = dim.tick(
        true,
        start + Duration::from_millis(VacancyDim::VACANCY_DEBOUNCE_MS - 1),
    );
    assert!(
        (level - 1.0).abs() < 1e-6,
        "level dropped before debounce expired: {level}"
    );
}

#[test]
fn light_eases_toward_min_after_debounce() {
    let mut dim = VacancyDim::new();
    let start = t0();
    dim.tick(true, start);
    // the last full-light tick, so the fade below spans only the probe's own step
    dim.tick(
        true,
        start + Duration::from_millis(VacancyDim::VACANCY_DEBOUNCE_MS - 1),
    );
    // one time constant of fade past the debounce
    let level = dim.tick(
        true,
        start + Duration::from_millis(VacancyDim::VACANCY_DEBOUNCE_MS + VacancyDim::FADE_TAU_MS),
    );
    assert!(level < 0.95, "no fade started after debounce: {level}");
    assert!(level > VacancyDim::MIN_LEVEL, "overshot floor: {level}");
}

#[test]
fn light_converges_to_min_when_empty_long_enough() {
    let mut dim = VacancyDim::new();
    let start = t0();
    // Frames through the debounce and ten time constants, so the ease has landed.
    let landed = VacancyDim::VACANCY_DEBOUNCE_MS + 10 * VacancyDim::FADE_TAU_MS;
    for ms in (0..landed).step_by(crate::anim::PAINT_FRAME_MS as usize) {
        dim.tick(true, start + Duration::from_millis(ms));
    }
    let level = dim.level();
    assert!(
        (level - VacancyDim::MIN_LEVEL).abs() < 1e-3,
        "did not converge to MIN_LEVEL: {level}"
    );
}

#[test]
fn light_rises_back_when_repopulated() {
    let mut dim = VacancyDim::new();
    let start = t0();
    let landed = VacancyDim::VACANCY_DEBOUNCE_MS + 10 * VacancyDim::FADE_TAU_MS;
    for ms in (0..landed).step_by(crate::anim::PAINT_FRAME_MS as usize) {
        dim.tick(true, start + Duration::from_millis(ms));
    }
    assert!(dim.level() < 0.2);
    let later = start + Duration::from_millis(landed);
    for ms in (0..4 * VacancyDim::FADE_TAU_MS).step_by(crate::anim::PAINT_FRAME_MS as usize) {
        dim.tick(false, later + Duration::from_millis(ms));
    }
    let level = dim.level();
    assert!(level > 0.95, "did not rise back when repopulated: {level}");
}

#[test]
fn light_resets_vacant_since_when_repopulated() {
    let mut dim = VacancyDim::new();
    let start = t0();
    let debounce = VacancyDim::VACANCY_DEBOUNCE_MS;
    let at = |ms| start + Duration::from_millis(ms);
    dim.tick(true, start);
    dim.tick(false, at(debounce - 1));
    // Vacant again: the debounce restarts here, so a probe past the first window
    // but inside the new one still holds at 1.0.
    dim.tick(true, at(debounce));
    let level = dim.tick(true, at(2 * debounce - 1));
    assert!(
        (level - 1.0).abs() < 1e-6,
        "vacant_since did not reset on repopulate: {level}"
    );
}

/// A vacant floor's light eases from the debounce's end however long before
/// it the floor was last drawn, so a painter sleeping to that end shows the
/// light a painter drawing every frame does.
#[test]
fn light_eases_from_the_debounces_end_however_long_since_drawn() {
    let fades_at = t0() + Duration::from_millis(VacancyDim::VACANCY_DEBOUNCE_MS);
    let level_drawn_before = |before: Duration| {
        let mut dim = VacancyDim::new();
        dim.tick(true, t0());
        dim.tick(true, fades_at - before);
        dim.tick(true, fades_at + PAST_THE_TURN)
    };
    assert_eq!(
        level_drawn_before(FRAME),
        level_drawn_before(Duration::from_millis(crate::anim::FULL_TICK_MS))
    );
}

/// A floor refilled within its sign's fade of its last draw eases up from the
/// refill; one nobody drew for longer has nothing to ease from and shows lit
/// at once, as its sign does.
#[test]
fn light_eases_on_a_refill_within_the_signs_fade_and_snaps_past_it() {
    let fade = u64::from(NeonState::FADE_MS);
    let refilled_after = |gap: u64| {
        let mut dim = VacancyDim::new();
        dim.tick(true, t0());
        let dimmed = t0()
            + Duration::from_millis(VacancyDim::VACANCY_DEBOUNCE_MS + 6 * VacancyDim::FADE_TAU_MS);
        dim.tick(true, dimmed);
        assert!(dim.dimmed(), "premise: the floor dims");
        dim.tick(false, dimmed + Duration::from_millis(gap))
    };
    assert_eq!(
        refilled_after(fade - 1),
        VacancyDim::MIN_LEVEL,
        "eases from the refill"
    );
    assert_eq!(refilled_after(fade + 1), 1.0, "snaps lit");
}

#[test]
fn light_large_dt_does_not_overshoot_or_nan() {
    let mut dim = VacancyDim::new();
    let start = t0();
    dim.tick(true, start);
    let later =
        start + Duration::from_millis(VacancyDim::VACANCY_DEBOUNCE_MS + VacancyDim::FADE_TAU_MS);
    let level = dim.tick(true, later);
    assert!(level.is_finite(), "level went non-finite: {level}");
    assert!(
        level >= VacancyDim::MIN_LEVEL - 1e-6,
        "level undershot floor: {level}"
    );
}

#[test]
fn light_backward_clock_jump_does_not_move_level() {
    let mut dim = VacancyDim::new();
    let start = t0();
    dim.tick(false, start);
    let before = dim.level();
    // A backward "now" makes duration_since() error; the impl's `.ok()` collapses
    // dt to 0.
    let backward = start - Duration::from_millis(500);
    let level = dim.tick(true, backward);
    assert!(
        (level - before).abs() < 1e-9,
        "backward clock jump moved level: before={before} after={level}"
    );
}

#[test]
fn an_offline_floor_dims_as_an_emptied_one_does() {
    let [offline, emptied] = [
        (
            make_scene(3, 8),
            Conditions {
                offline: true,
                ..Conditions::default()
            },
        ),
        (make_scene(0, 8), Conditions::default()),
    ]
    .map(|(scene, conditions)| {
        step_through_vacancy(&scene, conditions)
            .into_iter()
            .map(|(frame, dimmed)| (frame.indoor_scale, dimmed, frame.neon))
            .collect::<Vec<_>>()
    });
    assert_eq!(offline, emptied);
    assert!(
        offline
            .last()
            .is_some_and(|&(lit, dimmed, _)| lit == VacancyDim::MIN_LEVEL && dimmed),
        "premise: the emptied floor dims"
    );
}

/// Each frame a fresh session steps `scene` under `conditions` through three vacancy
/// debounces, and whether its floor had dimmed by then.
fn step_through_vacancy(
    scene: &SceneState,
    conditions: Conditions,
) -> Vec<(crate::sim::SimFrame, bool)> {
    let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
    (0..frames_in(Duration::from_millis(3 * VacancyDim::VACANCY_DEBOUNCE_MS)))
        .map(|i| {
            let world = FloorInputs {
                scene,
                now: t0() + FRAME * i,
                conditions,
                pets: PetInputs::default(),
            };
            let frame = session
                .step(world, Viewport::full(160, 96))
                .expect("lays out")
                .frame;
            (frame, session.floor().ctx.vacancy_dim.dimmed())
        })
        .collect()
}

/// An offline office's frame dim darkens the host's dim further, neither one
/// standing in for the other.
#[test]
fn an_offline_frame_dim_multiplies_the_hosts() {
    let mut offline_dim = VacancyDim::new();
    offline_dim.snap_to_vacant();
    let host = 0.5;
    assert_eq!(
        frame_dim(crate::look::Dim::from_brightness(host), &offline_dim),
        crate::look::Dim::from_brightness(host * OFFLINE_BRIGHTNESS)
    );
}

/// A floor vacant online has dimmed its room already, so going offline eases
/// its frame from undimmed rather than jumping, on a debounce of its own that
/// wakes Still as the room's does.
#[test]
fn a_vacant_floor_going_offline_eases_its_frame_dim_from_none() {
    let t0 = crate::localclock::at_hour(2);
    let empty = make_scene(0, 8);
    let gone = t0 + vacancy_settled();
    let fades_at = gone + Duration::from_millis(VacancyDim::VACANCY_DEBOUNCE_MS);
    let nows = [
        t0,
        gone,
        fades_at - REST_TICK / 2,
        fades_at + Duration::from_millis(VacancyDim::FADE_TAU_MS),
        gone + vacancy_settled(),
    ];
    for look in every_dim_path() {
        let online = drawn_frames(look, &empty, &nows.map(|now| (now, false)));
        let offline = drawn_frames(look, &empty, &nows.map(|now| (now, now >= gone)));
        assert_drawn(
            &offline[1].0,
            &online[1].0,
            &format!("{look:?} going offline"),
        );
        assert_eq!(
            offline[2].1,
            Some(REST_TICK / 2 + PAST_THE_TURN),
            "{look:?}: Still sleeps past the ease's start"
        );
        assert_easing(&offline[3].0, &online[3].0, &format!("{look:?}"));
        assert_eq!(offline[3].1, None, "{look:?}: Still skips the ease");
        assert_drawn(
            &offline[4].0,
            &offline_dimmed(&online[4].0),
            &format!("{look:?} settled"),
        );
    }
}

/// Back online, an office eases its frame dim away from the tick that sees it
/// online, as its room's lights come back.
#[test]
fn an_office_back_online_eases_its_frame_dim_away() {
    let t0 = crate::localclock::at_hour(2);
    let empty = make_scene(0, 8);
    let settled = t0 + vacancy_settled();
    let back = settled + FRAME;
    let nows = [
        t0,
        settled,
        back,
        back + Duration::from_millis(VacancyDim::FADE_TAU_MS),
        back + vacancy_settled(),
    ];
    for look in every_dim_path() {
        let [online, offline] = [false, true].map(|offline| {
            let frames = nows.map(|now| (now, offline && now <= settled));
            drawn_frames(look, &empty, &frames)
        });
        assert_easing(
            &offline[3].0,
            &online[3].0,
            &format!("{look:?} back online"),
        );
        assert_drawn(&offline[4].0, &online[4].0, &format!("{look:?} eased back"));
    }
}

/// Being offline is the office's, so its frame's dim is: a slide to a floor
/// never drawn offline shows both floors and the gap between them dimmed, and
/// lands dimmed.
#[test]
fn an_offline_office_slides_to_another_floor_dimmed() {
    let t0 = crate::localclock::at_hour(12);
    let scene = make_scene(3, 2);
    let settled = t0 + vacancy_settled();
    let sliding = settled + Duration::from_millis(TRANSITION_DURATION_MS / 2);
    let landed = settled + Duration::from_millis(TRANSITION_DURATION_MS) + FRAME;
    for look in signless_looks() {
        let [online, offline] = [false, true].map(|offline| {
            let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
            let conditions = Conditions {
                offline,
                // Still never slides.
                motion: Motion::Full,
                ..still_clear()
            };
            let draw = |office: &mut OfficeSession, now| {
                render_office_with(office, look, &scene, conditions, now, &[]);
                let picture = office.picture().expect("lays out");
                let slides = matches!(picture, crate::look::Picture::Slide(_));
                assert_eq!(slides, now == sliding, "premise: only {sliding:?} slides");
                picture.pixels().clone()
            };
            draw(&mut office, t0);
            draw(&mut office, settled);
            assert!(office.navigate(1, settled), "a second floor to slide to");
            [sliding, landed].map(|now| draw(&mut office, now))
        });
        assert_drawn(
            &offline[0],
            &offline_dimmed(&online[0]),
            &format!("{look:?} sliding"),
        );
        assert_drawn(
            &offline[1],
            &offline_dimmed(&online[1]),
            &format!("{look:?} landed"),
        );
    }
}

/// How long a [`VacancyDim`] judged vacant takes to land: its debounce, then
/// its ease run to rest.
fn vacancy_settled() -> Duration {
    Duration::from_millis(VacancyDim::VACANCY_DEBOUNCE_MS + 10 * VacancyDim::FADE_TAU_MS)
}

/// Still, so a wait is a fade's and not the beat's; a clear sky, so by day the
/// room's lamps, which offline dims by the sky's darkness, change no pixel.
fn still_clear() -> Conditions {
    Conditions::default()
        .with_weather(crate::sky::WeatherPolicy::Forced(
            crate::sky::Weather::Clear,
        ))
        .with_motion(Motion::Still)
}

/// Each frame a fresh office draws `scene` in `look` at the instants of
/// `frames`, offline where each says, and the wait it names after.
fn drawn_frames(
    look: crate::look::Look,
    scene: &SceneState,
    frames: &[(SystemTime, bool)],
) -> Vec<(crate::sprite::RgbBuffer, Option<Duration>)> {
    let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
    frames
        .iter()
        .map(|&(now, offline)| {
            let conditions = Conditions {
                offline,
                ..still_clear()
            };
            render_office_with(&mut office, look, scene, conditions, now, &[]);
            let pixels = office.picture().expect("lays out").pixels().clone();
            (pixels, office.until_next_paint(now))
        })
        .collect()
}

/// The looks that hang no sign, which an offline office starves with its
/// room's dim rather than its frame's.
fn signless_looks() -> [crate::look::Look; 2] {
    use crate::look::{Look, WorldText};
    let scale = crate::render_scale::RenderScale::new(2).expect("nonzero");
    [
        Look::Classic {
            scale,
            text: WorldText::Hidden,
        },
        Look::Cutaway {
            scale,
            text: WorldText::Hidden,
        },
    ]
}

/// A look down each path a frame is dimmed on: the half-blocks', the scaled
/// classic's and the cutaway's.
fn every_dim_path() -> [crate::look::Look; 3] {
    use crate::look::{Look, WorldText};
    let scale = crate::render_scale::RenderScale::new(2).expect("nonzero");
    [
        Look::HALF_BLOCKS,
        Look::Classic {
            scale,
            text: WorldText::Baked,
        },
        Look::Cutaway {
            scale,
            text: WorldText::Baked,
        },
    ]
}

/// `online` at the brightness an offline office's frame fades to.
fn offline_dimmed(online: &crate::sprite::RgbBuffer) -> crate::sprite::RgbBuffer {
    let mut dimmed = online.clone();
    crate::look::Dim::from_brightness(OFFLINE_BRIGHTNESS).apply(&mut dimmed);
    dimmed
}

/// Asserts `drawn` is `want`, naming how many of its pixels are not.
fn assert_drawn(drawn: &crate::sprite::RgbBuffer, want: &crate::sprite::RgbBuffer, what: &str) {
    let (drawn, want) = (drawn.as_slice(), want.as_slice());
    let differ = drawn.iter().zip(want).filter(|(a, b)| a != b).count();
    assert!(
        drawn.len() == want.len() && differ == 0,
        "{what}: {differ} of {} pixels differ",
        want.len()
    );
}

/// Asserts `drawn` is mid-ease from `online` to its full offline dim: each
/// channel of each pixel between the two, and the frame neither.
fn assert_easing(drawn: &crate::sprite::RgbBuffer, online: &crate::sprite::RgbBuffer, what: &str) {
    let dimmed = offline_dimmed(online);
    let channels = |px: &Rgb| [px.r, px.g, px.b];
    let (drawn, online, dimmed) = (drawn.as_slice(), online.as_slice(), dimmed.as_slice());
    let between = drawn.len() == online.len()
        && drawn.iter().zip(online).zip(dimmed).all(|((d, on), dim)| {
            (channels(d).into_iter().zip(channels(on)).zip(channels(dim)))
                .all(|((d, on), dim)| (dim..=on).contains(&d))
        });
    assert!(between, "{what}: a pixel outside the ease");
    assert!(drawn != online && drawn != dimmed, "{what}: not mid-ease");
}

/// A one-floor session steps only the agents at its desks, as it draws them:
/// one unseated and one seated upstairs neither keep its empty floor lit nor
/// walk on it.
#[test]
fn a_one_floor_session_steps_only_the_agents_at_its_desks() {
    let conditions = Conditions::default();
    let empty = make_scene(0, 8);
    let mut off_its_desks = empty.clone();
    for (path, desk) in [
        ("/p/unseated.jsonl", None),
        ("/p/upstairs.jsonl", Some(FloorDesk::new(1, 0))),
    ] {
        let id = AgentId::from_transcript_path(path);
        off_its_desks.agents.insert(
            id,
            AgentSlot {
                desk,
                ..make_slot(id, ActivityState::Idle)
            },
        );
    }
    let [stepped, unstepped] = [&off_its_desks, &empty].map(|scene| {
        step_through_vacancy(scene, conditions)
            .into_iter()
            .map(|(frame, dimmed)| (frame.indoor_scale, dimmed, frame.neon, frame.agents.len()))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        stepped, unstepped,
        "an agent off its desks stepped on the floor"
    );
    assert!(
        unstepped
            .last()
            .is_some_and(|&(lit, dimmed, _, _)| lit == VacancyDim::MIN_LEVEL && dimmed),
        "premise: the empty floor dims"
    );
}

#[test]
fn light_snap_to_vacant_forces_min_level() {
    let mut dim = VacancyDim::new();
    dim.snap_to_vacant();
    assert!((dim.level() - VacancyDim::MIN_LEVEL).abs() < f32::EPSILON);
}

#[test]
fn coffee_record_stamps_only_new_carriers_and_evict_follows_the_scene() {
    let id = AgentId::from_parts("claude-code", "coffee-test");
    let t0 = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let t1 = t0 + std::time::Duration::from_secs(CoffeeState::STEAM_WINDOW_SECS / 2);
    let mut coffee = CoffeeState::default();
    coffee.record([id], t0);
    assert_eq!(coffee.map().get(&id), Some(&t0), "a new carrier is stamped");
    coffee.record([id], t1);
    assert_eq!(
        coffee.map().get(&id),
        Some(&t0),
        "an already-recorded carrier keeps its original fetch stamp"
    );
    let empty = SceneState::new([8; MAX_FLOORS]);
    coffee.evict_missing(&empty);
    assert!(coffee.map().is_empty());
}

#[test]
fn coffee_second_trip_after_steam_window_restamps() {
    let id = AgentId::from_parts("claude-code", "coffee-refetch");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut coffee = CoffeeState::default();
    coffee.record([id], t0);
    let within = t0 + Duration::from_secs(CoffeeState::STEAM_WINDOW_SECS - 1);
    coffee.record([id], within);
    assert_eq!(
        coffee.map().get(&id),
        Some(&t0),
        "a re-report within the steam window keeps the original stamp"
    );
    let refetch = t0 + Duration::from_secs(CoffeeState::STEAM_WINDOW_SECS);
    coffee.record([id], refetch);
    assert_eq!(
        coffee.map().get(&id),
        Some(&refetch),
        "a fetch after the steam window expired must restamp"
    );
}

#[test]
fn coffee_record_keeps_stamp_on_a_backward_clock_step() {
    // An NTP/suspend step makes `duration_since` err, which must read as
    // not-expired: the two forward tests can't catch a treat-error-as-expired
    // regression because their `duration_since` never errs.
    let id = AgentId::from_parts("claude-code", "coffee-backclock");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut coffee = CoffeeState::default();
    coffee.record([id], t0);
    coffee.record([id], t0 - Duration::from_secs(10));
    assert_eq!(
        coffee.map().get(&id),
        Some(&t0),
        "a backward clock step must keep the original stamp, not rewind it"
    );
}

#[test]
fn floor_capacity_clamps_to_zero_on_a_too_small_buffer() {
    use crate::layout::Viewport;
    assert_eq!(floor_capacity(Viewport::full(3, 3), 0), 0);
    assert!(floor_capacity(Viewport::full(192, 160), 0) > 0);
}

/// Under top and side insets a floor seats what the bare canvas of its width
/// does, a top inset moving only the sky, and an area narrower than the
/// minimum seats no one, though the whole viewport would.
#[test]
fn floor_capacity_under_top_and_side_insets_seats_what_the_bare_canvas_does() {
    use crate::layout::{Insets, Viewport, min_layout_size};
    let insets = Insets {
        top: 9,
        right: 7,
        bottom: 0,
        left: 5,
    };
    let inside = |w, h| crate::layout::inset_viewport(w, h, insets);
    let office = inside(192, 160);
    for seed in (0..4).map(floor_seed) {
        assert_eq!(
            floor_capacity(office, seed),
            floor_capacity(Viewport::full(192, office.size.h), seed)
        );
    }
    let under = inside(min_layout_size().w - 1, min_layout_size().h);
    assert_eq!(floor_capacity(under, 0), 0);
    assert!(floor_capacity(Viewport::from(under.size), 0) > 0);
}

/// Insets alone re-lay the office out: the memo keys on the whole viewport. A
/// top inset moves only the sky, the floor keeping its rows, so the area inside
/// the insets is what tells the two layouts apart.
#[test]
fn a_change_of_insets_alone_re_lays_the_office_out() {
    use crate::layout::{Insets, Viewport};
    let mut ctx = FloorCtx::new();
    let bare = Viewport::full(192, 160);
    let inset = Viewport {
        insets: Insets {
            top: 9,
            ..Insets::default()
        },
        ..bare
    };
    let a = ctx.frame_layout(bare, 0, t0()).expect("lays out");
    let b = ctx.frame_layout(inset, 0, t0()).expect("lays out");
    assert_ne!(a.inner, b.inner, "the memo served the bare layout");
    let fresh = crate::layout::SceneLayout::compute(inset, None, 0).expect("lays out");
    assert_eq!(b.inner, fresh.inner);
    assert_eq!(b.walkable, fresh.walkable);
}

#[test]
fn transition_escapes_a_backward_clock_step() {
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let tr = FloorTransition::new(0, 1, start);
    let wobble = start - Duration::from_millis(tr.duration_ms);
    assert!(
        !tr.is_done(wobble),
        "a small wobble must not abort the slide"
    );
    assert!((tr.t(wobble) - 0.0).abs() < f32::EPSILON);
    // Without the escape the renderer stays wedged in the transition composite —
    // no labels, tooltips or hit-testing — until the clock re-passes started_at.
    let stepped = start - Duration::from_millis(tr.duration_ms + 1);
    assert!(
        tr.is_done(stepped),
        "a large backward clock step must complete the transition"
    );
}

/// One classic frame of `scene` at `now` through `session`'s entry.
fn classic_frame(
    session: &mut FloorSession,
    scene: &SceneState,
    now: SystemTime,
    conditions: Conditions,
    viewport: Viewport,
) -> Option<Arc<crate::layout::SceneLayout>> {
    session.render(
        crate::look::Look::HALF_BLOCKS,
        crate::look::RenderInputs {
            world: FloorInputs {
                scene,
                now,
                conditions,
                pets: PetInputs::default(),
            },
            theme: crate::theme::theme_by_name("normal").expect("normal theme exists"),
            viewport,
            gateway: None,
            debug_walkable: false,
            dim: crate::look::Dim::NONE,
        },
    );
    session.picture().map(|p| Arc::clone(p.hits.layout()))
}

/// The office keeps no tier of model: one at its top effort is drawn, in both
/// looks, as the same agent on any other model, the same effects riding on it.
#[test]
fn a_top_model_at_max_effort_draws_as_any_other_agent() {
    let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let as_model = |model: &str| {
        let mut scene = make_scene(1, 8);
        let slot = scene.agents.values_mut().next().expect("one agent");
        slot.model = Some(model.into());
        slot.effort = Some(pixtuoid_core::state::EffortObservation::new(
            "max".into(),
            now,
        ));
        slot.ultracode = true;
        scene
    };
    let (top, other) = (as_model("claude-fable-5"), as_model("claude-opus-4-8"));
    let conditions = Conditions::default();
    assert!(
        both_painters(&top, conditions, None, now) == both_painters(&other, conditions, None, now),
        "a top model drew apart"
    );
    let effects = |scene: &SceneState| {
        let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
        let world = FloorInputs {
            scene,
            now,
            conditions,
            pets: PetInputs::default(),
        };
        let frame = session.step(world, PAINTED).expect("lays out").frame;
        frame
            .characters
            .iter()
            .flat_map(|c| c.effects.iter().map(|e| e.kind))
            .collect::<Vec<_>>()
    };
    assert_eq!(effects(&top), effects(&other), "something rode a top model");
}

/// A subagent wears a cap, which reaches both painters and leaves the badge
/// where it was; the lead who dispatched them wears none.
#[test]
fn a_subagent_wears_a_cap_and_a_lead_does_not() {
    let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let conditions = Conditions::default();
    let plain = make_scene(2, 8);
    let [lead, child] = [0, 1].map(|i| AgentId::from_transcript_path(&format!("/p/{i}.jsonl")));
    let mut dispatched = plain.clone();
    dispatched
        .agents
        .get_mut(&child)
        .expect("the child")
        .parent_id = Some(lead);
    let placed = |scene: &SceneState| {
        let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
        let world = FloorInputs {
            scene,
            now,
            conditions,
            pets: PetInputs::default(),
        };
        let frame = session.step(world, PAINTED).expect("lays out").frame;
        frame
            .characters
            .iter()
            .map(|c| (frame.agents[c.agent_idx].agent_id, c.clone()))
            .collect::<std::collections::HashMap<_, _>>()
    };
    let caps = |c: &crate::sim::CharacterPlacement| {
        c.effects
            .iter()
            .filter(|e| matches!(e.kind, crate::effects::EffectKind::SubagentCap(_)))
            .count()
    };
    let (before, after) = (placed(&plain), placed(&dispatched));
    assert!(before.values().all(|c| caps(c) == 0), "a lead wore a cap");
    assert_eq!(caps(&after[&lead]), 0, "the lead wore a cap");
    assert_eq!(caps(&after[&child]), 1, "the subagent wore no cap");
    assert_eq!(
        after[&child].label_anchor, before[&child].label_anchor,
        "the cap moved the classic's badge"
    );
    let (classic, cutaway) = both_painters(&dispatched, conditions, None, now);
    let (bare_classic, bare_cutaway) = both_painters(&plain, conditions, None, now);
    assert!(classic != bare_classic, "the classic drew no cap");
    assert!(cutaway != bare_cutaway, "the cutaway drew no cap");
}

#[test]
fn the_classic_paints_records_coffee_state_and_survives_a_tiny_buffer() {
    let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let scene = SceneState::new([8; MAX_FLOORS]);
    let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));

    let none = classic_frame(
        &mut session,
        &scene,
        now,
        Conditions::default(),
        Viewport::full(8, 8),
    );
    assert!(none.is_none(), "an unlayoutable size returns None");
    let buf = session.floor().raster.pixels().expect("classic buffer");
    assert_eq!(
        (buf.width(), buf.height()),
        (8, 8),
        "the buffer was still sized"
    );

    let layout = classic_frame(
        &mut session,
        &scene,
        now,
        Conditions::default(),
        Viewport::full(160, 96),
    );
    assert!(layout.is_some(), "a layoutable size returns the layout");
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let bg = theme.surface.bg_fallback;
    let buf = session.picture().expect("classic buffer").pixels;
    assert!(
        buf.as_slice()
            .iter()
            .any(|p| *p != crate::sprite::Rgb { r: 0, g: 0, b: 0 } && *p != bg),
        "the pixel pass painted office content"
    );
}

#[test]
fn floor_session_render_owns_the_dual_eviction() {
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let gone = AgentId::from_parts("claude-code", "session-evict");
    let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
    session
        .floor_mut()
        .ctx
        .walks
        .insert(gone, WalkState::default());
    session.office.coffee.insert(gone, now);

    let scene = SceneState::new([8; MAX_FLOORS]);
    session.render(
        crate::look::Look::HALF_BLOCKS,
        crate::look::RenderInputs {
            world: FloorInputs {
                scene: &scene,
                now,
                conditions: Conditions::default(),
                pets: PetInputs::default(),
            },
            theme,
            viewport: Viewport::full(160, 96),
            gateway: None,
            debug_walkable: false,
            dim: crate::look::Dim::NONE,
        },
    );
    assert!(session.picture().is_some(), "a layoutable size renders");
    assert!(
        !session.floor().ctx.walks.contains_key(&gone),
        "render() evicts the floor half (walks) — the floating-leak class"
    );
    assert!(
        !session.office.coffee.map().contains_key(&gone),
        "render() evicts the office half (coffee) — the cup leaves with the agent"
    );
}

#[test]
fn floor_session_render_surfaces_the_sims_occupied_waypoints() {
    // `last_occupied` is the set the shared `AudioObserver` reads, so recording it
    // here is what lets a windowed painter avoid re-running the sim.
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let now0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut scene = make_scene(1, 8);
    for slot in scene.agents.values_mut() {
        slot.created_at = now0;
        slot.arrived_at = Some(slot.created_at);
        slot.state_started_at = now0;
        slot.last_event_at = now0;
    }
    let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
    assert!(
        session.view.last_occupied.is_empty(),
        "empty before any render"
    );
    // Requiring the FALL back to empty is the anti-stick tooth: an accumulating
    // `last_occupied` is monotone non-decreasing and can never produce it.
    let mut occupied_ever = false;
    let mut fell_back_empty = false;
    for step in 0..600u64 {
        let now = now0 + Duration::from_secs(3 * step);
        session.render(
            crate::look::Look::HALF_BLOCKS,
            crate::look::RenderInputs {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                viewport: Viewport::full(160, 96),
                gateway: None,
                debug_walkable: false,
                dim: crate::look::Dim::NONE,
            },
        );
        let layout = Arc::clone(session.picture().expect("160x96 lays out").hits.layout());
        if session.view.last_occupied.is_empty() {
            if occupied_ever {
                fell_back_empty = true;
                break;
            }
        } else {
            for &wp in &session.view.last_occupied {
                assert!(
                    wp < layout.waypoints.len(),
                    "occupied index {wp} must be a real waypoint"
                );
            }
            occupied_ever = true;
        }
    }
    assert!(
        occupied_ever,
        "the idle agent never occupied a waypoint in 30 min of sim"
    );
    assert!(
        fell_back_empty,
        "occupancy never fell back to empty — last_occupied accumulates instead of tracking the frame"
    );
    session.render(
        crate::look::Look::HALF_BLOCKS,
        crate::look::RenderInputs {
            world: FloorInputs {
                scene: &scene,
                now: now0,
                conditions: Conditions::default(),
                pets: PetInputs::default(),
            },
            theme,
            viewport: Viewport::full(8, 8),
            gateway: None,
            debug_walkable: false,
            dim: crate::look::Dim::NONE,
        },
    );
    assert!(session.picture().is_none());
    assert!(
        session.view.last_occupied.is_empty(),
        "an unlayoutable render clears the stale occupancy"
    );
}

#[test]
fn floor_session_step_advances_the_world_without_a_pixel_buffer() {
    let scene = make_scene(1, 8);
    let id = AgentId::from_transcript_path("/p/0.jsonl");
    let t = t0() + FRAME; // a frame in: entry walk in flight
    let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));

    let frame = session
        .step(
            crate::floor::FloorInputs {
                scene: &scene,
                now: t,
                conditions: Conditions::default(),
                pets: crate::floor::PetInputs::default(),
            },
            Viewport::full(160, 96),
        )
        .expect("a layoutable size steps")
        .frame;
    assert!(
        frame.poses.contains_key(&id),
        "the frame carries the agent's routed pose"
    );
    assert!(
        session.floor().ctx.walks.contains_key(&id),
        "the sim advanced: the entry leg was snapshotted into walks"
    );
    assert!(
        session.floor().ctx.door_anim_max_ms > 0,
        "the epilogue ran headlessly: the in-flight entry drives the door clamp"
    );
    assert!(
        session.floor().raster.pixels().is_none(),
        "no pixel buffer was bought"
    );

    assert!(
        session
            .step(
                crate::floor::FloorInputs {
                    scene: &scene,
                    now: t,
                    conditions: Conditions::default(),
                    pets: crate::floor::PetInputs::default()
                },
                Viewport::full(8, 8)
            )
            .is_none(),
        "an unlayoutable size steps nothing"
    );
}

/// `step` hands back the memoized layout itself, not an equal copy.
#[test]
fn step_hands_back_the_layout_the_sim_stepped_on() {
    let scene = make_scene(1, 8);
    let viewport = Viewport::full(160, 96);
    let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
    let stepped = session
        .step(
            crate::floor::FloorInputs {
                scene: &scene,
                now: t0(),
                conditions: Conditions::default(),
                pets: crate::floor::PetInputs::default(),
            },
            viewport,
        )
        .expect("a layoutable size steps");
    let memoized = session
        .floor_mut()
        .ctx
        .frame_layout(viewport, floor_seed(0), t0())
        .expect("the memoized layout");
    assert!(Arc::ptr_eq(&stepped.layout, &memoized));
}

/// A painter steps one floor through its projected scene, which holds no
/// other floor's agents: their coffee must outlive it.
#[test]
fn stepping_a_projected_floor_keeps_other_floors_coffee() {
    let scene = make_scene(17, 16);
    let downstairs = AgentId::from_transcript_path("/p/0.jsonl");
    assert_eq!(scene.agents[&downstairs].desk.map(|s| s.floor), Some(0));
    let mut office = PerOffice::new();
    office.coffee.insert(downstairs, t0());
    let mut upstairs = PerFloor::new(Arc::new(crate::pack::test_office()));
    let floor_scene = project_floor_scene(&scene, 1);
    let stepped = step_floor(
        &mut upstairs,
        office.stores(),
        crate::floor::FloorInputs {
            scene: &floor_scene,
            now: t0(),
            conditions: Conditions::default(),
            pets: crate::floor::PetInputs::default(),
        },
        Viewport::full(160, 96),
    );
    assert!(stepped.is_some());
    assert!(office.coffee.map().contains_key(&downstairs));
}

#[test]
fn audio_observer_frame_composes_stems_and_music_from_the_scene() {
    // Noon, where a storm-dimmed light would read short of full day.
    let now = crate::localclock::at_hour(12);
    let scene = make_scene(4, 16);
    let occupied = std::collections::HashSet::new();
    let mut obs = AudioObserver::default();
    let storm = crate::sky::WeatherPolicy::Forced(crate::sky::Weather::Storm);
    let frame = obs.frame(&scene, Some(&occupied), |_| None, (0, storm), now);
    let sky = crate::sky::Sky::at(crate::anim::Motion::Full.timing(now), storm);
    let counts = crate::tally::per_floor_counts(&scene)[0];
    assert_eq!(
        frame.stems,
        crate::audio::stem_levels(&counts, sky.rain()),
        "stems must equal stem_levels(per_floor_counts[floor], rain)"
    );
    assert_eq!(
        frame.music,
        crate::audio::music_controls(&counts, sky.nightfall(), sky.rain()),
        "music must ask music_controls of the same counts and sky"
    );
    assert_eq!(
        frame.music.rain, 1.0,
        "a storm passes its rain to the music"
    );
    let clear = crate::sky::Sky::at(
        crate::anim::Motion::Full.timing(now),
        crate::sky::WeatherPolicy::Forced(crate::sky::Weather::Clear),
    );
    assert_eq!(
        frame.music.daylight,
        crate::audio::music_controls(&counts, clear.nightfall(), 0.0).daylight,
        "the storm's daylight is a clear sky's: a storm never flips the family"
    );
    assert_eq!(
        frame.music.daylight, 1.0,
        "a stormy noon is full day to the music"
    );
}

#[test]
fn audio_observer_reprimes_on_floor_switch_so_the_new_floor_is_silent() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let scene = make_scene(4, 16); // agents live on floor 0
    let printer = |i: usize| (i == 0 || i == 1).then_some(crate::layout::WaypointKind::Printer);
    let mut obs = AudioObserver::default();

    let _ = obs.frame(
        &scene,
        Some(&std::collections::HashSet::new()),
        printer,
        (0, crate::sky::WeatherPolicy::default()),
        now,
    );
    assert_eq!(obs.primed_floor(), Some(0));

    // Switch to floor 1 with an appliance ALREADY occupied — this would fire
    // PrinterWhir without the reprime.
    let occ0: std::collections::HashSet<usize> = [0usize].into_iter().collect();
    let switch = obs.frame(
        &scene,
        Some(&occ0),
        printer,
        (1, crate::sky::WeatherPolicy::default()),
        now,
    );
    assert_eq!(obs.primed_floor(), Some(1));
    assert!(
        switch.events.is_empty(),
        "a floor switch reprimes silently — no cue volley for the new floor"
    );

    let occ01: std::collections::HashSet<usize> = [0usize, 1usize].into_iter().collect();
    let next = obs.frame(
        &scene,
        Some(&occ01),
        printer,
        (1, crate::sky::WeatherPolicy::default()),
        now,
    );
    assert!(
        next.events.contains(&crate::audio::OneShot::PrinterWhir),
        "after the reprime, a newly occupied printer still fires"
    );
}

#[test]
fn audio_observer_keeps_cue_edges_warm_so_delivery_resume_fires_no_volley() {
    // Mute-gating: the painter calls frame() EVERY world-frame and gates only
    // DELIVERY, so an arrival during a muted stretch is still consumed here.
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let empty = make_scene(0, 16);
    let one = make_scene(1, 16);
    let occ = std::collections::HashSet::new();
    let mut obs = AudioObserver::default();

    let ground_clear = (
        0,
        crate::sky::WeatherPolicy::Forced(crate::sky::Weather::Clear),
    );
    let _ = obs.frame(&empty, Some(&occ), |_| None, ground_clear, now);
    let arrival = obs.frame(&one, Some(&occ), |_| None, ground_clear, now);
    assert!(
        arrival.events.contains(&crate::audio::OneShot::DoorChime),
        "an arrival chimes on the frame it happens"
    );
    let resumed = obs.frame(&one, Some(&occ), |_| None, ground_clear, now);
    assert!(
        !resumed.events.contains(&crate::audio::OneShot::DoorChime),
        "no volley on resume — the observer saw the agent while muted"
    );
}

// The frame-seam scale-invariance property lives in `render_scale.rs` — the
// version here asserted only desk count + buffer width, which hold on a garbled frame.

#[test]
fn the_foreground_layer_is_lit_by_the_clock() {
    // The day/night overlays sweep the floor band BEFORE the drawables paint, so
    // every enqueued piece — desks, appliances, plants, wall decor, characters,
    // chairs, partitions — carried no time-of-day term at all. Measured at the
    // whole LAYER rather than one piece: the paint loop is the shared seam, so a
    // new DrawableKind inherits this without touching the test.
    use crate::localclock::at_hour;
    // The weather is picked per UTC slot, so the same two local hours land on
    // different weathers in different zones: pinned, the pair differs by the
    // clock alone.
    let clear = crate::sky::WeatherPolicy::Forced(crate::sky::Weather::Clear);
    let render = |now: SystemTime| {
        let scene = make_scene(6, 8);
        let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
        let layout = classic_frame(
            &mut session,
            &scene,
            now,
            Conditions::default().with_weather(clear),
            Viewport::full(192, 160),
        )
        .expect("layout");
        (session, layout)
    };
    let ((noon_session, layout), (night_session, _)) = (render(at_hour(12)), render(at_hour(2)));
    let (noon, night) = (
        noon_session.picture().expect("classic buffer").pixels,
        night_session.picture().expect("classic buffer").pixels,
    );
    let (w, h) = (noon.width(), noon.height());
    let frozen = |x: u16, y: u16| noon.get(x, y) == night.get(x, y);
    // CLUSTERED, not counted. Two different blends can round to one u8, so a few
    // scattered matches are arithmetic — a painter left outside the clock instead
    // freezes a whole PIECE, and every pixel of it has a frozen neighbour. A
    // count needs a threshold, and a threshold is what let the corridor runner
    // and the pantry mats pass at 8.3% under a 12% ceiling.
    let mut clustered = Vec::new();
    for y in layout.top_margin..(h * 92 / 100) {
        for x in 0..w {
            if frozen(x, y)
                && [(1i32, 0i32), (-1, 0), (0, 1), (0, -1)]
                    .iter()
                    .any(|(dx, dy)| {
                        let (nx, ny) = (i32::from(x) + dx, i32::from(y) + dy);
                        (0..i32::from(w)).contains(&nx)
                            && (0..i32::from(h)).contains(&ny)
                            && frozen(nx as u16, ny as u16)
                    })
            {
                clustered.push((x, y));
            }
        }
    }
    assert!(
        clustered.is_empty(),
        "{} interior pixels are byte-identical at noon and midnight AND adjacent \
         to another such pixel — a painter is running outside the clock, first at \
         {:?}",
        clustered.len(),
        clustered.first()
    );
}

fn neon_mood(running: usize, requires_action: usize, idle: usize) -> crate::neon_sign::OfficeMood {
    crate::neon_sign::OfficeMood::of(crate::tally::StateCounts {
        running,
        requires_action,
        idle,
        exiting: 0,
        total: running + requires_action + idle,
    })
}

const ROOM_LIT: bool = false;
const ROOM_DIMMED: bool = true;
/// A live painter's frame tick — well under the shortest stutter flash.
const FRAME: Duration = crate::anim::PAINT_FRAME;

#[test]
fn neon_first_tick_snaps_to_its_target() {
    for (mood, room, want) in [
        (neon_mood(2, 1, 0), ROOM_LIT, NeonLevels::ALERT),
        (neon_mood(2, 0, 3), ROOM_LIT, NeonLevels::RUNNING),
        (neon_mood(0, 0, 3), ROOM_LIT, NeonLevels::CALM),
        (neon_mood(0, 0, 0), ROOM_DIMMED, NeonLevels::VACANT),
        (neon_mood(0, 0, 0), ROOM_LIT, NeonLevels::CALM),
        (neon_mood(2, 1, 0), ROOM_DIMMED, NeonLevels::VACANT),
    ] {
        assert_eq!(
            NeonState::new().tick(mood, room, Motion::Full.timing(t0())),
            want,
            "{mood:?}"
        );
    }
}

/// The `--empty` still: one tick after the snap must still judge the floor vacant.
#[test]
fn light_snap_to_vacant_survives_its_first_tick_and_reads_dimmed() {
    let mut dim = VacancyDim::new();
    dim.snap_to_vacant();
    assert!(dim.dimmed());
    let level = dim.tick(true, t0());
    assert_eq!(level, VacancyDim::MIN_LEVEL);
    assert!(dim.dimmed(), "the debounce was back-dated, not re-armed");
    dim.tick(false, t0() + FRAME);
    assert!(!dim.dimmed(), "and a populated floor clears it");
}

#[test]
fn light_is_dimmed_exactly_once_the_debounce_runs_out() {
    let mut dim = VacancyDim::new();
    let debounce = Duration::from_millis(VacancyDim::VACANCY_DEBOUNCE_MS);
    dim.tick(true, t0());
    dim.tick(true, t0() + debounce - Duration::from_millis(1));
    assert!(!dim.dimmed());
    dim.tick(true, t0() + debounce);
    assert!(dim.dimmed());
}

#[test]
fn neon_eases_into_a_new_mood_and_lands_on_it() {
    let mut neon = NeonState::new();
    let fade = Duration::from_millis(u64::from(NeonState::FADE_MS));
    let alert = neon_mood(2, 1, 0);
    neon.tick(neon_mood(2, 0, 0), ROOM_LIT, Motion::Full.timing(t0()));
    let changed = t0() + FRAME;
    let first = neon.tick(alert, ROOM_LIT, Motion::Full.timing(changed));
    assert_eq!(
        first,
        NeonLevels::RUNNING,
        "the change frame still shows the old mood"
    );
    let mid = neon.tick(alert, ROOM_LIT, Motion::Full.timing(changed + fade / 2));
    assert!(
        mid.alert > NeonLevels::RUNNING.alert && mid.alert < NeonLevels::ALERT.alert,
        "mid-fade alert is between the moods: {mid:?}"
    );
    // Not `fade - 1ms`: an ease-out's last millisecond rounds to the target in f32.
    let late = neon.tick(alert, ROOM_LIT, Motion::Full.timing(changed + fade * 3 / 4));
    assert_ne!(
        late,
        NeonLevels::ALERT,
        "still crossing over late in the fade"
    );
    assert_eq!(
        neon.tick(alert, ROOM_LIT, Motion::Full.timing(changed + fade)),
        NeonLevels::ALERT
    );
}

/// A sign nobody has drawn for longer than a fade has no light to ease from — the
/// wasm still's warm-up step, a floor switched back to.
#[test]
fn neon_snaps_when_its_last_light_is_older_than_a_fade() {
    let fade = Duration::from_millis(u64::from(NeonState::FADE_MS));
    let (calm, running) = (neon_mood(0, 0, 1), neon_mood(3, 0, 0));
    let mut fresh = NeonState::new();
    fresh.tick(calm, ROOM_LIT, Motion::Full.timing(t0()));
    assert_eq!(
        fresh.tick(running, ROOM_LIT, Motion::Full.timing(t0() + fade)),
        NeonLevels::CALM,
        "fades"
    );
    let mut stale = NeonState::new();
    stale.tick(calm, ROOM_LIT, Motion::Full.timing(t0()));
    let later = t0() + fade + Duration::from_millis(1);
    assert_eq!(
        stale.tick(running, ROOM_LIT, Motion::Full.timing(later)),
        NeonLevels::RUNNING,
        "snaps"
    );
}

#[test]
fn neon_ignores_a_count_change_within_a_mood() {
    let mut neon = NeonState::new();
    neon.tick(neon_mood(0, 2, 0), ROOM_LIT, Motion::Full.timing(t0()));
    assert_eq!(
        neon.tick(
            neon_mood(0, 3, 0),
            ROOM_LIT,
            Motion::Full.timing(t0() + FRAME)
        ),
        NeonLevels::ALERT
    );
}

#[test]
fn neon_reversing_mid_fade_starts_from_the_current_light() {
    let mut neon = NeonState::new();
    neon.tick(neon_mood(0, 0, 3), ROOM_LIT, Motion::Full.timing(t0()));
    let half = Duration::from_millis(u64::from(NeonState::FADE_MS) / 2);
    neon.tick(neon_mood(0, 1, 3), ROOM_LIT, Motion::Full.timing(t0()));
    let mid = neon.tick(
        neon_mood(0, 1, 3),
        ROOM_LIT,
        Motion::Full.timing(t0() + half),
    );
    let reversed = neon.tick(
        neon_mood(0, 0, 3),
        ROOM_LIT,
        Motion::Full.timing(t0() + half),
    );
    assert_eq!(
        reversed, mid,
        "the reversal frame holds the light it interrupted"
    );
}

#[test]
fn neon_holds_on_a_backward_clock() {
    let mut neon = NeonState::new();
    neon.tick(
        neon_mood(2, 0, 0),
        ROOM_LIT,
        Motion::Full.timing(t0() + Duration::from_secs(5)),
    );
    neon.tick(
        neon_mood(0, 0, 3),
        ROOM_LIT,
        Motion::Full.timing(t0() + Duration::from_secs(5)),
    );
    let earlier = t0() + Duration::from_secs(1);
    assert_eq!(
        neon.tick(neon_mood(0, 0, 3), ROOM_LIT, Motion::Full.timing(earlier)),
        NeonLevels::RUNNING
    );
}

/// The instant `offset` ms into the stutter cycle that contains `t0()`.
fn in_stutter_cycle(offset: u64) -> SystemTime {
    let base = crate::anim::epoch_ms(t0());
    SystemTime::UNIX_EPOCH + Duration::from_millis(base - base % NeonState::STUTTER_MS + offset)
}

/// A starved sign ticked every `step` across one whole stutter cycle.
fn starved_cycle(step: Duration) -> Vec<(u64, NeonLevels)> {
    let mut neon = NeonState::new();
    let empty = neon_mood(0, 0, 0);
    (0..NeonState::STUTTER_MS)
        .step_by(step.as_millis() as usize)
        .map(|ms| {
            (
                ms,
                neon.tick(
                    empty,
                    ROOM_DIMMED,
                    Motion::Full.timing(in_stutter_cycle(ms)),
                ),
            )
        })
        .collect()
}

#[test]
fn neon_a_starved_tube_flashes_inside_its_windows_and_only_there() {
    for (ms, levels) in starved_cycle(Duration::from_millis(1)).into_iter().skip(1) {
        let in_window = NeonState::STUTTER_FLASHES_MS
            .iter()
            .any(|&(start, end)| (start..end).contains(&ms));
        let want = if in_window {
            NeonLevels::FLASH
        } else {
            NeonLevels::VACANT
        };
        assert_eq!(levels, want, "{ms}ms");
    }
}

/// Calm plays every loop slower, the stutter too: an empty, dimmed sign
/// repainted at Calm's cadence flashes within one stutter cycle of its loop
/// time.
#[test]
fn neon_a_starved_tube_stutters_at_the_calm_pace() {
    use crate::anim::{CALM_TICK_MS, FULL_TICK_MS};
    let mut neon = NeonState::new();
    let repaints = NeonState::STUTTER_MS / FULL_TICK_MS;
    let flashed = (0..=repaints)
        .map(|n| {
            let at = in_stutter_cycle(0) + Duration::from_millis(n * CALM_TICK_MS);
            neon.tick(neon_mood(0, 0, 0), ROOM_DIMMED, Motion::Calm.timing(at))
        })
        .any(|levels| levels == NeonLevels::FLASH);
    assert!(flashed, "the stutter never played at Calm");
}

/// On every moving tier, ticked at a live painter's [`FRAME`], a starved tube
/// catches on exactly the frames whose loop time lies in a window, and each
/// catch and each dark between, timed in loop time from its first frame to
/// the next's, lasts at least the photosensitive floor, across the cycle's
/// wrap too.
#[test]
fn neon_a_starved_tube_holds_each_flash_and_dark_the_floor() {
    const CYCLES: u64 = 2;
    for motion in Motion::ALL {
        let Some(pace) = motion.pace() else {
            continue;
        };
        let mut neon = NeonState::new();
        let mut runs: Vec<(bool, u64)> = Vec::new();
        for n in 0..frames_in(Duration::from_millis(CYCLES * NeonState::STUTTER_MS * pace)) {
            let timing = motion.timing(in_stutter_cycle(0) + FRAME * n);
            let lit = neon.tick(neon_mood(0, 0, 0), ROOM_DIMMED, timing) == NeonLevels::FLASH;
            let loop_ms = timing.beat.ms();
            let in_window = NeonState::STUTTER_FLASHES_MS
                .iter()
                .any(|&(start, end)| (start..end).contains(&(loop_ms % NeonState::STUTTER_MS)));
            // The first frame has no step to be drawn across.
            if n > 0 {
                assert_eq!(lit, in_window, "{motion:?} at {loop_ms} ms of loop time");
            }
            if runs.last().is_none_or(|&(was, _)| was != lit) {
                runs.push((lit, loop_ms));
            }
        }
        assert!(runs.iter().any(|&(lit, _)| lit), "{motion:?} never flashed");
        // The first run opens with the frames, not with a catch or a dark.
        for pair in runs[1..].windows(2) {
            let ms = pair[1].1 - pair[0].1;
            assert!(
                ms >= crate::anim::PHOTOSENSITIVE_PHASE_MIN_MS,
                "{motion:?}: {runs:?}"
            );
        }
    }
}

/// A starved tube records the catch it draws, from the tick that draws it to
/// the one that ends it.
#[test]
fn neon_records_the_catch_it_draws() {
    let mut neon = NeonState::new();
    let mut tick = |ms| {
        let at = in_stutter_cycle(ms);
        let levels = neon.tick(neon_mood(0, 0, 0), ROOM_DIMMED, Motion::Full.timing(at));
        (levels == NeonLevels::FLASH, neon.stutters())
    };
    let (start, end) = NeonState::STUTTER_FLASHES_MS[0];
    assert_eq!(tick(start - crate::anim::FULL_TICK_MS), (false, false));
    assert_eq!(tick(start), (true, true));
    assert_eq!(tick(end), (false, false));
}

/// On every tier, ticked at a live painter's [`FRAME`], a starved tube
/// flashes at most [`PHOTOSENSITIVE_FLASHES_PER_SECOND`] times in any second
/// of wall time.
///
/// [`PHOTOSENSITIVE_FLASHES_PER_SECOND`]: crate::anim::PHOTOSENSITIVE_FLASHES_PER_SECOND
#[test]
fn neon_a_starved_tube_flashes_at_most_three_times_a_second() {
    use crate::anim::{PHOTOSENSITIVE_FLASHES_PER_SECOND, most_flashes_in_a_second};
    const CYCLES: u64 = 2;
    for motion in Motion::ALL {
        let mut neon = NeonState::new();
        let span = CYCLES * NeonState::STUTTER_MS * motion.pace().unwrap_or(1);
        let samples = (0..frames_in(Duration::from_millis(span))).map(|n| {
            let timing = motion.timing(in_stutter_cycle(0) + FRAME * n);
            let lit = neon.tick(neon_mood(0, 0, 0), ROOM_DIMMED, timing) == NeonLevels::FLASH;
            ((FRAME * n).as_millis() as u64, if lit { 1.0 } else { 0.0 })
        });
        let most = most_flashes_in_a_second(samples);
        assert!(
            most <= PHOTOSENSITIVE_FLASHES_PER_SECOND,
            "{motion:?}: {most}"
        );
        assert!(
            motion == Motion::Still || most > 0,
            "{motion:?} never flashed"
        );
    }
}

/// At rest a starved tube holds steady: no flash, for the photosensitive.
#[test]
fn neon_a_starved_tube_never_flashes_at_rest() {
    let mut neon = NeonState::new();
    for ms in (0..NeonState::STUTTER_MS).step_by(10) {
        let timing = Motion::Still.timing(in_stutter_cycle(ms));
        let levels = neon.tick(neon_mood(0, 0, 0), ROOM_DIMMED, timing);
        assert_eq!(levels, NeonLevels::VACANT, "{ms}ms");
    }
}

/// A painter stepping further than a flash can't draw it: a still (one tick)
/// gets the steady tube, never a held flash.
#[test]
fn neon_a_painter_slower_than_a_flash_never_shows_one() {
    let shortest = Duration::from_millis(NeonState::shortest_flash_ms());
    let slower = shortest + Duration::from_millis(crate::anim::FULL_TICK_MS);
    for (ms, levels) in starved_cycle(slower) {
        assert_eq!(levels, NeonLevels::VACANT, "{ms}ms at a {slower:?} tick");
    }
    assert!(
        starved_cycle(shortest)
            .iter()
            .any(|(_, levels)| *levels == NeonLevels::FLASH),
        "a painter stepping a flash at a time draws each"
    );
    let in_a_flash = in_stutter_cycle(NeonState::STUTTER_FLASHES_MS[0].0);
    assert_eq!(
        NeonState::new().tick(
            neon_mood(0, 0, 0),
            ROOM_DIMMED,
            Motion::Full.timing(in_a_flash)
        ),
        NeonLevels::VACANT,
        "a still's single tick"
    );
}

#[test]
fn neon_never_flashes_while_lit_or_while_still_coasting_down() {
    let flash_at = in_stutter_cycle(NeonState::STUTTER_FLASHES_MS[0].0);
    let mut lit = NeonState::new();
    lit.tick(
        neon_mood(0, 0, 3),
        ROOM_LIT,
        Motion::Full.timing(flash_at - FRAME),
    );
    assert_eq!(
        lit.tick(neon_mood(0, 0, 3), ROOM_LIT, Motion::Full.timing(flash_at)),
        NeonLevels::CALM
    );
    let mut coasting = NeonState::new();
    let mut now = flash_at - Duration::from_millis(u64::from(NeonState::FADE_MS) / 2);
    coasting.tick(
        neon_mood(2, 0, 0),
        ROOM_LIT,
        Motion::Full.timing(now - FRAME),
    );
    let mut last = coasting.tick(neon_mood(0, 0, 0), ROOM_DIMMED, Motion::Full.timing(now));
    while now < flash_at {
        now += FRAME;
        last = coasting.tick(neon_mood(0, 0, 0), ROOM_DIMMED, Motion::Full.timing(now));
    }
    assert_ne!(last, NeonLevels::FLASH);
    assert!(last.power > NeonLevels::VACANT.power, "{last:?}");
}

/// The classic looks out from its own floor: the ground floor of an empty
/// office and the floor above it, laid out alike.
#[test]
fn the_classic_sees_the_skyline_from_its_floors_altitude() {
    let pack = Arc::new(crate::pack::test_office());
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let render = |floor| {
        let floor_scene =
            project_floor_scene(&SceneState::uniform(8), floor).with_floor_seed(floor_seed(0));
        let mut per_floor = PerFloor::new(Arc::clone(&pack));
        let mut office = PerOffice::new();
        let rendered = crate::look::render(
            &mut per_floor,
            office.stores(),
            crate::look::Look::HALF_BLOCKS,
            crate::look::RenderInputs {
                world: FloorInputs {
                    scene: &floor_scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme: crate::theme::theme_by_name("normal").expect("normal theme exists"),
                viewport: Viewport::full(192, 160),
                gateway: None,
                debug_walkable: false,
                dim: crate::look::Dim::NONE,
            },
        )
        .expect("layout");
        rendered
            .picture(&per_floor.raster)
            .expect("classic buffer")
            .pixels
            .clone()
    };
    let (ground, top) = (render(0), render(1));
    assert!(
        (0..ground.height())
            .flat_map(|y| (0..ground.width()).map(move |x| (x, y)))
            .any(|(x, y)| ground.get(x, y) != top.get(x, y)),
        "the top floor's windows show the ground floor's skyline"
    );
}

/// An office with every ambient loop running at `t0`, long settled: two
/// typists, a waiter and a wandering gateway mascot; at rest also idle
/// sleepers, whose wander leaves the sim's walks for real time.
fn ambient_office(t0: SystemTime, resting: bool) -> SceneState {
    use pixtuoid_core::state::ToolKind;
    let typing = || ActivityState::Running {
        item: Some(ToolUse {
            tool_use_id: None,
            detail: None,
            kind: ToolKind::Edit,
        }),
    };
    let settled = t0 - Duration::from_secs(3_600);
    let n = if resting { 5 } else { 3 };
    let mut scene = make_scene(n, 8);
    for (i, slot) in scene.agents.values_mut().enumerate() {
        slot.created_at = settled;
        slot.arrived_at = Some(slot.created_at);
        slot.state_started_at = settled;
        slot.last_event_at = settled;
        slot.state = match i {
            0 | 1 => typing(),
            2 => ActivityState::RequiresAction {
                reason: Some(Arc::from("ok?")),
            },
            _ => ActivityState::Idle,
        };
    }
    gateway_at(&mut scene, settled);
    scene
}

/// A gateway in `scene` up since `at`.
fn gateway_at(scene: &mut SceneState, at: SystemTime) {
    use pixtuoid_core::source::daemon::{DaemonInstanceKey, DaemonPresenceUpdate, apply_presence};
    let key = DaemonInstanceKey::new(
        pixtuoid_core::source::openclaw::SOURCE_NAME,
        pixtuoid_core::state::DaemonInstanceId::new("18789".to_string()).expect("id"),
    );
    apply_presence(
        scene,
        &key,
        DaemonPresenceUpdate::GatewayUp { pid: Some(7) },
        at,
    );
}

/// The painters' office extent and the cutaway's scale over it.
const PAINTED: Viewport = Viewport::full(192, 80);

fn looks() -> [crate::look::Look; 2] {
    let scale = crate::render_scale::RenderScale::new(4).expect("nonzero");
    [
        crate::look::Look::HALF_BLOCKS,
        crate::look::Look::Cutaway {
            scale,
            text: crate::look::WorldText::Baked,
        },
    ]
}

/// `session`'s pixels for `scene` under `conditions` at `now`, in `look`.
fn paint(
    session: &mut FloorSession,
    look: crate::look::Look,
    scene: &SceneState,
    conditions: Conditions,
    pet: Option<&Pet>,
    now: SystemTime,
) -> Vec<Rgb> {
    let theme = crate::theme::theme_by_name("normal").expect("theme");
    let inputs = crate::look::RenderInputs {
        world: FloorInputs {
            scene,
            now,
            conditions,
            pets: PetInputs { pet, petting: None },
        },
        theme,
        viewport: PAINTED,
        gateway: crate::tally::office_gateway(scene),
        debug_walkable: false,
        dim: crate::look::Dim::NONE,
    };
    session.render(look, inputs);
    session
        .picture()
        .expect("lays out")
        .pixels
        .as_slice()
        .to_vec()
}

/// Both looks' pixels for `scene` under `conditions` at `now`, each from fresh
/// stores so only the instant differs.
fn both_painters(
    scene: &SceneState,
    conditions: Conditions,
    pet: Option<&Pet>,
    now: SystemTime,
) -> (Vec<Rgb>, Vec<Rgb>) {
    let pack = Arc::new(crate::pack::test_office());
    let [classic, cutaway_px] = looks().map(|look| {
        let mut session = FloorSession::new(Arc::clone(&pack));
        paint(&mut session, look, scene, conditions, pet, now)
    });
    (classic, cutaway_px)
}

/// A one-floor office draws, counts and names only the agents at its
/// desks, as each floor of an [`OfficeSession`] does: an unseated namesake
/// waiting on its user changes neither the picture nor the wall board.
#[test]
fn a_one_floor_session_draws_and_counts_only_the_agents_at_its_desks() {
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let conditions = Conditions::default();
    let at_desks = make_scene(1, 8);
    let namesake = at_desks.agents.values().next().expect("one agent").clone();
    let id = AgentId::from_transcript_path("/p/unseated.jsonl");
    let mut with_unseated = at_desks.clone();
    with_unseated.agents.insert(
        id,
        AgentSlot {
            agent_id: id,
            desk: None,
            state: ActivityState::RequiresAction { reason: None },
            ..namesake
        },
    );
    assert!(
        both_painters(&at_desks, conditions, None, now)
            == both_painters(&with_unseated, conditions, None, now),
        "an unseated agent changed the picture"
    );
    let session = FloorSession::new(Arc::new(crate::pack::test_office()));
    assert_eq!(
        session.board(&with_unseated, Motion::Full, now),
        session.board(&at_desks, Motion::Full, now),
        "an unseated agent changed the board"
    );
}

/// Every ambient loop either painter draws reads its floor's beat: two
/// instants on one beat paint one frame, and at rest every instant does — no
/// loop, wander or flash moves.
#[test]
fn both_painters_paint_one_frame_per_beat() {
    use crate::anim::{CALM_TICK_MS, FULL_TICK_MS};
    use crate::sky::{Weather, WeatherPolicy};
    let cat = Pet {
        kind: crate::pet::PetKind::Cat,
        name: "cat".into(),
    };
    for (hour, weather) in [(23, Weather::Storm), (12, Weather::Clear)] {
        // On every tier's tick: an hour is a whole number of beats.
        let t0 = crate::localclock::at_hour(hour) + Duration::from_secs(5);
        for (motion, later_ms) in [
            (Motion::Full, FULL_TICK_MS - 1),
            (Motion::Calm, CALM_TICK_MS - 1),
            (Motion::Still, 3 * CALM_TICK_MS),
        ] {
            let resting = motion == Motion::Still;
            let scene = ambient_office(t0, resting);
            let conditions = Conditions::default()
                .with_weather(WeatherPolicy::Forced(weather))
                .with_motion(motion);
            let pet = Some(&cat);
            let (classic, cutaway_px) = both_painters(&scene, conditions, pet, t0);
            let later = both_painters(
                &scene,
                conditions,
                pet,
                t0 + Duration::from_millis(later_ms),
            );
            assert!(
                classic == later.0,
                "{motion:?} {weather:?}: the classic moved"
            );
            assert!(
                cutaway_px == later.1,
                "{motion:?} {weather:?}: the cutaway moved"
            );
        }
    }
}

/// Every wait an office names while nothing moves, woken a frame late, stays
/// under its sign's fade: past it a watched floor's lights would snap.
#[test]
fn every_resting_wait_stays_under_the_signs_fade() {
    // on a turn of every tier's beat, where its wait is longest
    let t0 = crate::localclock::at_hour(12);
    let late = FRAME;
    let fade = Duration::from_millis(u64::from(NeonState::FADE_MS));
    for motion in Motion::ALL {
        let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
        render_office(
            &mut office,
            crate::look::Look::HALF_BLOCKS,
            &settled_typists(t0),
            motion,
            t0,
        );
        let wait = office.until_next_paint(t0).expect("nothing moves");
        assert!(wait + late < fade, "{motion:?} waits {wait:?}");
    }
}

/// What lets a painter sleep: through each case below, fed between two beats,
/// a frame is the frame painted until the wait
/// [`OfficeSession::until_next_paint`] names after it runs out, short of a new
/// feed, which a painter wakes for; and an office painted only when those
/// waits and feeds say, each paint up to a frame late as an event loop wakes,
/// paints what an office painted every frame does.
#[test]
fn a_frame_holds_for_the_wait_its_office_names() {
    use crate::sky::{Weather, WeatherPolicy};
    /// What a case plays under, its scene before and after a feed at
    /// `switch`, how long it runs, whether a wander must set off in it, and a
    /// stretch its sparse office sleeps through, waking at its end.
    struct Case<'a> {
        name: &'static str,
        motion: Motion,
        weather: Weather,
        pet: Option<&'a Pet>,
        petted: bool,
        before: &'a SceneState,
        after: &'a SceneState,
        switch: Duration,
        window: Duration,
        sets_off: bool,
        asleep: Option<(Duration, Duration)>,
    }
    let cat = Pet {
        kind: crate::pet::PetKind::Cat,
        name: "cat".into(),
    };
    // between two beats, as a feed lands
    let t0 = crate::localclock::at_hour(23) + Duration::from_millis(5_037);
    let pack = Arc::new(crate::pack::test_office());
    let lived_in = ambient_office(t0, false);
    // no gateway: its mascot's walks would outlast the arrival's
    let mut arriving = make_scene(3, 8);
    for slot in arriving.agents.values_mut() {
        (slot.created_at, slot.state_started_at, slot.last_event_at) = (t0, t0, t0);
        slot.arrived_at = Some(t0);
    }
    let empty = make_scene(0, 8);
    let switch = Duration::from_secs(2);
    // a room of typists, then one turns to the user: the sign fades to its
    // alert while nobody walks
    let typing = settled_typists(t0);
    let mut asking = typing.clone();
    if let Some(slot) = asking.agents.values_mut().next() {
        slot.state = ActivityState::RequiresAction {
            reason: Some(Arc::from("ok?")),
        };
        slot.state_started_at = t0 + switch;
        slot.last_event_at = t0 + switch;
    }
    let mut reading = typing.clone();
    if let Some(slot) = reading.agents.values_mut().next() {
        // a tower for the sheet to fall onto
        slot.tokens_used = 1_000_000;
        slot.last_usage = Some(pixtuoid_core::state::UsageObservation::new(
            crate::token_meter::SHEET_MIN_DELTA_TOKENS,
            t0 + switch,
        ));
    }
    let mut leaving = typing.clone();
    for slot in leaving.agents.values_mut() {
        slot.exiting_at = Some(t0 + switch);
    }
    let mut gateway_up = empty.clone();
    gateway_at(&mut gateway_up, t0 + switch);
    // idle at their desks since long before: each sets off on a wander once
    // its desk dwell (`pose::seated_dwell_ms`) is up
    let mut idling = make_scene(3, 8);
    for slot in idling.agents.values_mut() {
        let settled = t0 - Duration::from_secs(3_600);
        (slot.created_at, slot.state_started_at, slot.last_event_at) = (settled, settled, settled);
        slot.arrived_at = Some(settled);
    }
    let a_second_past = |at: Duration| at + Duration::from_secs(1);
    let calm = Conditions::default().with_motion(Motion::Calm);
    // One of them idle alone among typists, so no other wanderer is re-seated
    // when the sparse office sleeps past the stale-resume gap, standing at a
    // waypoint longer than that gap; and a feed past it after its first
    // resting paint there, which the sparse office sleeps through as a painter
    // called away does: the walk back or the exit still starts where the
    // agent was last drawn.
    let frames = |from: SystemTime| (0..).map(move |tick| from + tick * FRAME);
    // A BUDGET for a wander to reach a waypoint it stays at, not part of the
    // assertion: two of the longest wander cycles.
    let cycles = (idling.agents.keys())
        .map(|id| Duration::from_millis(2 * crate::pose::est_wander_cycle_ms(*id)))
        .max()
        .expect("agents");
    let beat = Duration::from_millis(crate::anim::CALM_TICK_MS);
    let gap_of = |id| Duration::from_millis(crate::pose::stale_resume_gap_ms(id)) + FRAME;
    let stands_long = |idle: AgentId| {
        let mut alone = idling.clone();
        for (id, slot) in &mut alone.agents {
            // Created after the run, so the sign's uptime, a minute-stepped
            // change no wait counts, holds still through it.
            slot.created_at = t0 + 2 * cycles;
            if *id != idle {
                slot.state = typing
                    .agents
                    .values()
                    .next()
                    .expect("typists")
                    .state
                    .clone();
            }
        }
        let mut scout = FloorSession::new(Arc::clone(&pack));
        let mut arrived = None;
        for now in frames(t0).take_while(|&now| now < t0 + cycles) {
            // A scout reads only the walks: a step runs the `step_floor` a painted frame does.
            scout.step(
                FloorInputs {
                    scene: &alone,
                    now,
                    conditions: calm,
                    pets: PetInputs::default(),
                },
                PAINTED,
            );
            let walks = &scout.floor().ctx.walks;
            let standing = (walks.get(&idle))
                .is_some_and(|w| matches!(w.wander.phase, crate::walk::WanderPhase::AtWaypoint(_)));
            arrived = standing.then(|| arrived.unwrap_or(now));
            if let Some(at) = arrived
                && now >= at + gap_of(idle) + 2 * beat
            {
                return Some((idle, alone, at));
            }
        }
        None
    };
    let (dweller, alone, at_waypoint) = (idling.agents.keys())
        .find_map(|id| stands_long(*id))
        .expect("an agent idle alone stands at a waypoint past its gap");
    let paint_after = |turn: SystemTime| {
        let since = (turn + PAST_THE_TURN).duration_since(t0).expect("after t0");
        t0 + FRAME * since.as_nanos().div_ceil(FRAME.as_nanos()) as u32
    };
    let turn = at_waypoint
        + Motion::Calm
            .until_next_beat(at_waypoint)
            .expect("Calm turns");
    let resting_paint = paint_after(turn);
    let prompt = resting_paint + gap_of(dweller);
    let prompt_at = prompt.duration_since(t0).expect("after t0");
    let overslept = Some((
        (resting_paint - FRAME)
            .duration_since(t0)
            .expect("after t0"),
        prompt_at,
    ));
    let mut prompted = alone.clone();
    if let Some(slot) = prompted.agents.get_mut(&dweller) {
        slot.state = ActivityState::Running { item: None };
        (slot.state_started_at, slot.last_event_at) = (t0 + prompt_at, t0 + prompt_at);
    }
    let mut quit = alone.clone();
    if let Some(slot) = quit.agents.get_mut(&dweller) {
        slot.exiting_at = Some(t0 + prompt_at);
    }
    // past the switch, the debounce and the ease to a still room
    let emptied = switch
        + Duration::from_millis(VacancyDim::VACANCY_DEBOUNCE_MS + 6 * VacancyDim::FADE_TAU_MS);
    let fed = |name, motion, before, after| Case {
        name,
        motion,
        weather: Weather::Clear,
        pet: None,
        petted: false,
        before,
        after,
        switch,
        window: Duration::from_secs(8),
        sets_off: false,
        asleep: None,
    };
    // the cat walks most of a window, so it rides only where nothing else must
    let cases = [
        Case {
            weather: Weather::Storm,
            ..fed("arrival", Motion::Full, &arriving, &arriving)
        },
        Case {
            pet: Some(&cat),
            window: Duration::from_secs(12),
            ..fed("calm", Motion::Calm, &lived_in, &lived_in)
        },
        Case {
            window: emptied,
            ..fed("emptying", Motion::Full, &typing, &empty)
        },
        Case {
            window: switch + 2 * Duration::from_millis(u64::from(NeonState::FADE_MS)),
            ..fed("asking", Motion::Full, &typing, &asking)
        },
        fed("gateway", Motion::Full, &empty, &gateway_up),
        Case {
            switch: prompt_at,
            window: a_second_past(prompt_at),
            sets_off: true,
            asleep: overslept,
            ..fed("prompted at a waypoint", Motion::Calm, &alone, &prompted)
        },
        Case {
            switch: prompt_at,
            window: a_second_past(prompt_at),
            sets_off: true,
            asleep: overslept,
            ..fed("quit at a waypoint", Motion::Calm, &alone, &quit)
        },
        Case {
            window: a_second_past(
                switch + Duration::from_millis(crate::token_meter::SHEET_FALL_MS),
            ),
            ..fed("reading", Motion::Full, &typing, &reading)
        },
        Case {
            pet: Some(&cat),
            petted: true,
            window: a_second_past(switch + Duration::from_millis(crate::pet::PET_DURATION_MS)),
            ..fed("petting", Motion::Full, &typing, &typing)
        },
        Case {
            window: a_second_past(switch + pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW),
            ..fed("leaving", Motion::Full, &typing, &leaving)
        },
        Case {
            switch: emptied,
            window: a_second_past(emptied),
            ..fed("refilling a dimmed floor", Motion::Still, &empty, &typing)
        },
    ];
    // the beat is the cutaway's at every scale, so the cheapest checks it
    let looks = [
        crate::look::Look::HALF_BLOCKS,
        crate::look::Look::Cutaway {
            scale: crate::render_scale::RenderScale::new(1).expect("nonzero"),
            text: crate::look::WorldText::Baked,
        },
    ];
    for case in cases {
        let conditions = Conditions::default()
            .with_weather(WeatherPolicy::Forced(case.weather))
            .with_motion(case.motion);
        let pets: Vec<Pet> = case.pet.into_iter().cloned().collect();
        let name = case.name;
        for look in looks {
            let mut office = OfficeSession::new(Arc::clone(&pack));
            let mut sparse = OfficeSession::new(Arc::clone(&pack));
            // never petted, so the petting has teeth only if a frame shows it
            let mut plain = case.petted.then(|| OfficeSession::new(Arc::clone(&pack)));
            let petted_until = case.switch + Duration::from_millis(crate::pet::PET_DURATION_MS);
            let mut petting_drawn = false;
            let mut sparse_due = t0;
            let mut held: Option<(SystemTime, Vec<Rgb>)> = None;
            let (mut slept, mut set_off, mut ticks) = (0, false, 0);
            while ticks * FRAME < case.window {
                let now = t0 + ticks * FRAME;
                let fed = ticks * FRAME >= case.switch;
                let feed = fed && (ticks == 0 || (ticks - 1) * FRAME < case.switch);
                if feed {
                    held = None;
                }
                if feed && case.petted {
                    assert!(office.pet(cat.kind, now) && sparse.pet(cat.kind, now));
                }
                let scene = if fed { case.after } else { case.before };
                let draw = |office: &mut OfficeSession| {
                    render_office_with(office, look, scene, conditions, now, &pets);
                    let picture = office.picture().expect("lays out");
                    picture.pixels().as_slice().to_vec()
                };
                let px = draw(&mut office);
                if let Some(plain) = plain.as_mut().filter(|_| ticks * FRAME < petted_until) {
                    let unpetted = draw(plain);
                    petting_drawn |= fed && unpetted != px;
                }
                if let Some((until, held_px)) = &held
                    && now < *until
                {
                    assert!(
                        *held_px == px,
                        "{name} {look:?}: the frame moved before its wait ran out, at {} ms",
                        (ticks * FRAME).as_millis()
                    );
                }
                // painted at the first frame its wait or a feed reaches, as
                // late as an event loop's wake
                if feed || now >= sparse_due {
                    assert!(
                        draw(&mut sparse) == px,
                        "{name} {look:?}: painted only when it said, it drew another frame at {} ms",
                        (ticks * FRAME).as_millis()
                    );
                    let due = now + sparse.until_next_paint(now).unwrap_or(FRAME);
                    sparse_due = match case.asleep {
                        Some((from, until)) if (t0 + from..t0 + until).contains(&due) => t0 + until,
                        _ => due,
                    };
                }
                let wait = office.until_next_paint(now);
                set_off |= ticks > 0 && wait.is_none();
                held = wait.map(|wait| (now + wait - PAST_THE_TURN, px));
                slept += usize::from(held.is_some());
                ticks += 1;
            }
            assert!(slept > 0, "{name} {look:?}: never still off the beat");
            assert!(
                set_off || !case.sets_off,
                "{name} {look:?}: no wander set off"
            );
            assert!(
                petting_drawn || plain.is_none(),
                "{name} {look:?}: no frame drew the petting"
            );
        }
    }
}

/// The census above has teeth: the same office a beat on paints anew.
#[test]
fn a_full_beat_on_moves_both_painters() {
    use crate::anim::FULL_TICK_MS;
    let t0 = crate::localclock::at_hour(23) + Duration::from_secs(5);
    let scene = ambient_office(t0, false);
    let conditions = Conditions::default().with_motion(Motion::Full);
    let (classic, cutaway_px) = both_painters(&scene, conditions, None, t0);
    let later = both_painters(
        &scene,
        conditions,
        None,
        t0 + Duration::from_millis(FULL_TICK_MS),
    );
    assert!(classic != later.0, "the classic held still");
    assert!(cutaway_px != later.1, "the cutaway held still");
}

/// The loop clock is closed-form, never accumulated: whatever renderer paints
/// it, one instant on one tier is one frame.
#[test]
fn a_frame_is_a_function_of_its_instant_and_tier() {
    let t = crate::localclock::at_hour(23) + Duration::from_millis(5_321);
    let scene = ambient_office(t, false);
    for motion in Motion::ALL {
        let conditions = Conditions::default().with_motion(motion);
        let (a, b) = (
            both_painters(&scene, conditions, None, t),
            both_painters(&scene, conditions, None, t),
        );
        assert!(a == b, "{motion:?}");
    }
}

/// `office`'s frame of `scene` at `now` in `look`, its floors moving at `motion`.
fn render_office(
    office: &mut OfficeSession,
    look: crate::look::Look,
    scene: &SceneState,
    motion: Motion,
    now: SystemTime,
) {
    let conditions = Conditions::default().with_motion(motion);
    render_office_with(office, look, scene, conditions, now, &[]);
}

/// [`render_office`] under `conditions`, its floors picking their pet of `pets`.
fn render_office_with(
    office: &mut OfficeSession,
    look: crate::look::Look,
    scene: &SceneState,
    conditions: Conditions,
    now: SystemTime,
    pets: &[Pet],
) {
    let theme = crate::theme::theme_by_name("normal").expect("theme");
    let _ = office.render(
        look,
        crate::look::RenderInputs {
            world: FloorInputs {
                scene,
                now,
                conditions,
                pets: PetInputs::default(),
            },
            theme,
            viewport: PAINTED,
            gateway: crate::tally::office_gateway(scene),
            debug_walkable: false,
            dim: crate::look::Dim::NONE,
        },
        pets,
        theme.surface.bg_fallback,
    );
}

/// Three typists long at their desks: a room nobody walks in.
fn settled_typists(t0: SystemTime) -> SceneState {
    let settled = t0 - Duration::from_secs(3_600);
    let mut scene = make_scene(3, 8);
    for slot in scene.agents.values_mut() {
        (slot.created_at, slot.state_started_at, slot.last_event_at) = (settled, settled, settled);
        slot.arrived_at = Some(settled);
        slot.state = ActivityState::Running {
            item: Some(ToolUse {
                tool_use_id: None,
                detail: None,
                kind: pixtuoid_core::state::ToolKind::Edit,
            }),
        };
    }
    scene
}

/// Under Still a token sheet lands as it drops and a petted pet's hearts hold
/// their first frame, as every motion does there: the frame a reading or a
/// petting brings holds while they last.
#[test]
fn under_still_a_reading_and_a_petting_hold_their_frame() {
    let t0 = crate::localclock::at_hour(12) + Duration::from_millis(37);
    let mut scene = settled_typists(t0);
    if let Some(slot) = scene.agents.values_mut().next() {
        // a tower for the sheet to fall onto
        slot.tokens_used = 1_000_000;
        slot.last_usage = Some(pixtuoid_core::state::UsageObservation::new(
            crate::token_meter::SHEET_MIN_DELTA_TOKENS,
            t0,
        ));
    }
    let cat = Pet {
        kind: crate::pet::PetKind::Cat,
        name: "cat".into(),
    };
    let conditions = Conditions::default().with_motion(Motion::Still);
    for look in looks() {
        let pack = Arc::new(crate::pack::test_office());
        let mut office = OfficeSession::new(Arc::clone(&pack));
        let mut plain = OfficeSession::new(pack);
        assert!(office.pet(cat.kind, t0));
        let frame_at = |office: &mut OfficeSession, since: Duration| {
            let pets = std::slice::from_ref(&cat);
            render_office_with(office, look, &scene, conditions, t0 + since, pets);
            office
                .picture()
                .expect("lays out")
                .pixels()
                .as_slice()
                .to_vec()
        };
        let first = frame_at(&mut office, FRAME);
        assert!(
            first != frame_at(&mut plain, FRAME),
            "{look:?}: premise: the frame draws the petting"
        );
        assert!(
            first
                == frame_at(
                    &mut office,
                    Duration::from_millis(crate::token_meter::SHEET_FALL_MS - 1)
                ),
            "{look:?}: the frame moved"
        );
    }
}

/// Under Still, the tier a Reduce Motion user rests on, a lived-in room waits
/// the rest tick through a turn's token reading, a gateway coming up, a
/// petting and an idle agent's dwell running out: none of them moves there,
/// and a mascot that appears a wait late skips nothing.
#[test]
fn under_still_a_lived_in_room_waits_the_rest_tick() {
    let t0 = crate::localclock::at_hour(12) + Duration::from_millis(37);
    let mut idle = make_scene(5, 8);
    for slot in idle.agents.values_mut() {
        let settled = t0 - Duration::from_secs(3_600);
        (slot.created_at, slot.state_started_at, slot.last_event_at) = (settled, settled, settled);
        slot.arrived_at = Some(settled);
    }
    let mut turn_ended = idle.clone();
    if let Some(slot) = turn_ended.agents.values_mut().next() {
        (slot.state_started_at, slot.last_event_at) = (t0, t0);
        // a tower for the sheet to fall onto
        slot.tokens_used = 1_000_000;
        slot.last_usage = Some(pixtuoid_core::state::UsageObservation::new(
            crate::token_meter::SHEET_MIN_DELTA_TOKENS,
            t0,
        ));
    }
    let mut gateway_up = idle.clone();
    gateway_at(&mut gateway_up, t0);
    let cat = Pet {
        kind: crate::pet::PetKind::Cat,
        name: "cat".into(),
    };
    let conditions = Conditions::default().with_motion(Motion::Still);
    let now = t0 + FRAME;
    let draw = |office: &mut OfficeSession, scene| {
        let pets = std::slice::from_ref(&cat);
        let look = crate::look::Look::HALF_BLOCKS;
        render_office_with(office, look, scene, conditions, now, pets);
        office
            .picture()
            .expect("lays out")
            .pixels()
            .as_slice()
            .to_vec()
    };
    for (case, scene, petted) in [
        ("a turn just ended", &turn_ended, false),
        ("a gateway just came up", &gateway_up, false),
        ("a pet being petted", &idle, true),
    ] {
        let pack = Arc::new(crate::pack::test_office());
        let mut office = OfficeSession::new(Arc::clone(&pack));
        assert!(!petted || office.pet(cat.kind, t0), "{case}");
        let drawn = draw(&mut office, scene);
        if petted {
            assert!(
                drawn != draw(&mut OfficeSession::new(pack), scene),
                "{case}: premise: the frame draws the petting"
            );
        }
        assert_eq!(office.until_next_paint(now), Some(REST_TICK), "{case}");
    }
    let dwell = (idle.agents.keys())
        .map(|id| crate::pose::seated_dwell_ms(*id))
        .min()
        .expect("agents");
    let late = t0 + Duration::from_millis(dwell - crate::anim::CALM_TICK_MS);
    let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
    // drawn on each rest tick, as a painter resting on Still draws it
    let ticks = (0..).map(|tick| t0 + tick * REST_TICK);
    for at in ticks.take_while(|&at| at < late).chain([late]) {
        render_office(
            &mut office,
            crate::look::Look::HALF_BLOCKS,
            &idle,
            Motion::Still,
            at,
        );
    }
    assert_eq!(
        office.until_next_paint(late),
        Some(REST_TICK),
        "a dwell running out"
    );
}

/// A change its floor scheduled wakes an office while it stands, and once it
/// fires, or is called off, or the wall runs past it with no step past it (a
/// paused clock), the wait is the rest tick again.
#[test]
fn a_scheduled_change_wakes_its_office_only_while_it_stands() {
    let t0 = crate::localclock::at_hour(12) + Duration::from_millis(37);
    let look = crate::look::Look::HALF_BLOCKS;
    let empty = make_scene(0, 8);
    let fades_at = t0 + Duration::from_millis(VacancyDim::VACANCY_DEBOUNCE_MS);
    let soon = Duration::from_millis(crate::anim::CALM_TICK_MS);
    let drawn = |at: &[(SystemTime, &SceneState)]| {
        let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
        for &(now, scene) in at {
            render_office(&mut office, look, scene, Motion::Still, now);
        }
        office
    };
    assert_eq!(
        drawn(&[(t0, &empty)]).until_next_paint(t0),
        Some(REST_TICK),
        "a fade further off than the rest tick"
    );
    assert_eq!(
        drawn(&[(t0, &empty), (fades_at - soon, &empty)]).until_next_paint(fades_at - soon),
        Some(soon + PAST_THE_TURN),
        "a fade sooner than the rest tick"
    );
    assert_eq!(
        drawn(&[(t0, &empty), (fades_at + PAST_THE_TURN, &empty)])
            .until_next_paint(fades_at + PAST_THE_TURN),
        None,
        "the fade under way"
    );
    let faded = fades_at + Duration::from_millis(6 * VacancyDim::FADE_TAU_MS);
    assert_eq!(
        drawn(&[
            (t0, &empty),
            (fades_at + PAST_THE_TURN, &empty),
            (faded, &empty)
        ])
        .until_next_paint(faded),
        Some(REST_TICK),
        "the fade done"
    );
    let refilled = settled_typists(t0);
    assert_eq!(
        drawn(&[(t0, &empty), (fades_at - soon, &refilled)]).until_next_paint(fades_at - soon),
        Some(REST_TICK),
        "the fade called off"
    );
    assert_eq!(
        drawn(&[(t0, &empty)]).until_next_paint(fades_at + PAST_THE_TURN),
        Some(REST_TICK),
        "the fade passed unstepped"
    );
}

/// An office that drew `scene` in `look` under `motion` at `t0`.
fn office_drawn_at(
    look: crate::look::Look,
    scene: &SceneState,
    motion: Motion,
    t0: SystemTime,
) -> OfficeSession {
    let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
    render_office(&mut office, look, scene, motion, t0);
    office
}

/// An office never rendered has no frame to hold: it paints now.
#[test]
fn an_office_never_rendered_paints_now() {
    let office = OfficeSession::new(Arc::new(crate::pack::test_office()));
    assert_eq!(
        office.until_next_paint(crate::localclock::at_hour(12)),
        None
    );
}

/// Hearing settles the office as drawing does: once the floor showing empties
/// out of the building, a walk-in on the floor it lands on chimes.
#[test]
fn hearing_settles_the_floor_showing_as_drawing_does() {
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + 3_600);
    let look = crate::look::Look::HALF_BLOCKS;
    // Desks 0 and 2 of two-desk floors: one agent downstairs, one upstairs.
    let mut two_floors = make_scene(3, 2);
    two_floors
        .agents
        .remove(&AgentId::from_transcript_path("/p/1.jsonl"));
    let mut office = office_drawn_at(look, &two_floors, Motion::Still, t0);
    assert!(office.navigate(1, t0));
    let landed = t0 + Duration::from_millis(TRANSITION_DURATION_MS + 1);
    render_office(&mut office, look, &two_floors, Motion::Still, landed);
    assert_eq!(office.nav().current(), 1);
    let _ = office.hear(&make_scene(1, 2), Conditions::default(), landed);
    assert_eq!(office.nav().current(), 0, "floor 1 emptied out");
    let walk_in = office.hear(&make_scene(2, 2), Conditions::default(), landed);
    assert!(
        walk_in.events.contains(&crate::audio::OneShot::DoorChime),
        "{:?}",
        walk_in.events
    );
}

/// An office paints every frame of a slide between two floors.
#[test]
fn an_office_mid_slide_paints_every_frame() {
    let scene = make_scene(3, 2);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + 3_600);
    let look = crate::look::Look::HALF_BLOCKS;
    let mut office = office_drawn_at(look, &scene, Motion::Full, t0);
    assert!(office.navigate(1, t0), "a second floor to slide to");
    let mid = t0 + Duration::from_millis(TRANSITION_DURATION_MS / 2);
    render_office(&mut office, look, &scene, Motion::Full, mid);
    assert!(
        !office.moves_off_beat(),
        "nothing moves on the floor it leaves"
    );
    assert_eq!(office.until_next_paint(mid), None);
}

/// Where no motion takes time, under Still or on a held clock, the frame after
/// a floor key shows the floor it asked for, and one a slide was under way to
/// lands there.
#[test]
fn a_floor_change_lands_at_once_where_no_motion_takes_time() {
    let scene = make_scene(3, 2);
    let t0 = crate::localclock::at_hour(12);
    let mid = t0 + Duration::from_millis(TRANSITION_DURATION_MS / 2);
    let look = crate::look::Look::HALF_BLOCKS;
    let still = Conditions::default().with_motion(Motion::Still);
    let paused = Conditions {
        paused: true,
        ..Conditions::default()
    };
    // Whether the frame at `now` still slides, and the floor it shows.
    let after = |first: Conditions, then: Conditions, now| {
        let mut office = office_drawn_at(look, &scene, Motion::Full, t0);
        assert!(office.navigate(1, t0), "a second floor to slide to");
        render_office_with(&mut office, look, &scene, first, t0, &[]);
        render_office_with(&mut office, look, &scene, then, now, &[]);
        let slides = matches!(office.picture(), Some(crate::look::Picture::Slide(_)));
        (slides, office.nav().current())
    };
    let full = Conditions::default();
    assert_eq!(after(full, full, mid), (true, 0), "premise: Full slides");
    for (what, rests) in [("Still", still), ("a pause", paused)] {
        assert_eq!(after(rests, rests, t0), (false, 1), "under {what}");
        assert_eq!(after(full, rests, mid), (false, 1), "{what} mid-slide");
    }
}

/// On a held clock nothing moves between beats, so a walk, a token sheet or a
/// petting under way as the pause falls holds its frame until the next beat.
#[test]
fn a_held_clock_paints_per_beat_whatever_was_under_way() {
    let t0 = crate::localclock::at_hour(12) + Duration::from_millis(37);
    let settled = settled_typists(t0);
    let mut walking = settled.clone();
    if let Some(slot) = walking.agents.values_mut().next() {
        (slot.created_at, slot.state_started_at, slot.arrived_at) = (t0, t0, Some(t0));
    }
    let mut reading = settled.clone();
    if let Some(slot) = reading.agents.values_mut().next() {
        // a tower for the sheet to fall onto
        slot.tokens_used = 1_000_000;
        slot.last_usage = Some(pixtuoid_core::state::UsageObservation::new(
            crate::token_meter::SHEET_MIN_DELTA_TOKENS,
            t0,
        ));
    }
    let cat = Pet {
        kind: crate::pet::PetKind::Cat,
        name: "cat".into(),
    };
    let now = t0 + FRAME;
    for (what, scene, petted) in [
        ("a walk", &walking, false),
        ("a token sheet", &reading, false),
        ("a petting", &settled, true),
    ] {
        let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
        if petted {
            assert!(office.pet(cat.kind, t0));
        }
        let mut wait = |paused| {
            let conditions = Conditions {
                paused,
                ..Conditions::default()
            };
            let pets: &[Pet] = if petted {
                std::slice::from_ref(&cat)
            } else {
                &[]
            };
            let look = crate::look::Look::HALF_BLOCKS;
            render_office_with(&mut office, look, scene, conditions, now, pets);
            office.until_next_paint(now)
        };
        assert_eq!(wait(false), None, "premise: {what} moves off the beat");
        assert!(wait(true).is_some(), "{what}");
    }
}

/// On a held clock the wall sign reads its counts, as under Still, not the roll
/// the pause fell on: letters half turned, for as long as it lasts.
#[test]
fn a_held_clock_leaves_the_wall_sign_no_half_turned_roll() {
    let t0 = crate::localclock::at_hour(12);
    let scene = settled_typists(t0);
    let mid_roll = t0 + Duration::from_millis(3_900);
    let sign = |conditions| {
        let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
        let look = crate::look::Look::HALF_BLOCKS;
        render_office_with(&mut office, look, &scene, conditions, mid_roll, &[]);
        let Some(crate::look::Picture::Floor(floor)) = office.picture() else {
            panic!("premise: a floor is drawn");
        };
        let signs = floor.text.expect("the host's text").signs;
        let line = (signs.iter()).find(|run| run.role == crate::display::TextRole::Board);
        line.expect("the sign hangs").spans.clone()
    };
    let paused = Conditions {
        paused: true,
        ..Conditions::default()
    };
    let rest = sign(Conditions::default().with_motion(Motion::Still));
    assert_ne!(sign(Conditions::default()), rest, "premise: mid-roll");
    assert_eq!(sign(paused), rest);
}

/// A room nothing moves in between beats paints just past the next turn of
/// its tier's beat.
#[test]
fn a_room_nothing_moves_in_paints_just_past_its_beats_turn() {
    let t0 = crate::localclock::at_hour(12) + Duration::from_millis(37);
    let scene = settled_typists(t0);
    for motion in [Motion::Full, Motion::Calm] {
        let office = office_drawn_at(crate::look::Look::HALF_BLOCKS, &scene, motion, t0);
        assert!(
            !office.moves_off_beat(),
            "{motion:?}: nothing moves off the beat"
        );
        let wait = office
            .until_next_paint(t0)
            .expect("a moving tier's beat turns");
        let turn = t0 + wait - PAST_THE_TURN;
        assert_ne!(
            motion.beat(turn),
            motion.beat(t0),
            "{motion:?}: painted before the turn"
        );
        assert_eq!(
            motion.beat(turn - Duration::from_millis(1)),
            motion.beat(t0),
            "{motion:?}: painted past the next turn"
        );
    }
}

/// The wait follows the tier of the last render, one whose picture held
/// included: a switch from Still to Full that draws nothing new still turns
/// the office's beat.
#[test]
fn the_wait_follows_the_last_renders_tier_though_its_picture_held() {
    // The epoch's first beat, where Full's loop clock reads Still's 0.
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_millis(37);
    let scene = make_scene(0, 8);
    let [_, look] = looks();
    let mut office = office_drawn_at(look, &scene, Motion::Still, t0);
    render_office(&mut office, look, &scene, Motion::Full, t0);
    assert_eq!(
        office.picture().expect("lays out").dirty(),
        &crate::look::Dirty::Unchanged,
        "the switch held the picture"
    );
    assert_eq!(
        office.until_next_paint(t0),
        Motion::Full
            .until_next_beat(t0)
            .map(|until| until + PAST_THE_TURN)
    );
}

/// A slide never begins during one; it lands on its destination when it
/// finishes or a floor of it goes, and a cancel lands it at once.
#[test]
fn floor_nav_slides_lands_and_clamps() {
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let done = t0 + Duration::from_millis(TRANSITION_DURATION_MS);
    let mut nav = FloorNav::default();
    assert!(!nav.navigate(0, t0), "no floor slides to itself");
    assert!(nav.navigate(1, t0));
    assert!(!nav.navigate(2, t0), "no slide begins during one");
    nav.settle(3, t0);
    assert_eq!(
        (nav.current(), nav.transition().is_some()),
        (0, true),
        "a slide shows its floor until it lands"
    );
    nav.settle(3, done);
    assert_eq!((nav.current(), nav.transition().is_none()), (1, true));
    // The top floor goes mid-slide: one from it lands where it was going, one
    // to it on the last floor left.
    for (from, to, lands) in [(2, 0, 0), (0, 2, 1)] {
        let mut nav = FloorNav::default();
        nav.navigate(from, t0);
        nav.cancel(3);
        assert!(nav.navigate(to, t0));
        nav.settle(2, t0);
        assert_eq!(
            (nav.current(), nav.transition().is_none()),
            (lands, true),
            "{from} to {to}"
        );
    }
    assert!(nav.navigate(0, done));
    nav.cancel(3);
    assert_eq!((nav.current(), nav.transition().is_none()), (0, true));
    assert!(nav.navigate(2, done));
    nav.cancel(3);
    nav.settle(1, done);
    assert_eq!(nav.current(), 0, "the floor showing stays in the building");
}

/// A slide's footer speaks for its destination from the first frame, so its
/// count matches the `F{floor}/{floors}` it names.
#[test]
fn a_slides_footer_speaks_for_its_destination() {
    let pack = Arc::new(crate::pack::test_office());
    let scene = make_scene(3, 2);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let mut office = OfficeSession::new(pack);
    office.prepare(&scene, t0);
    assert_eq!(
        office
            .footer_scene(&scene)
            .floor_place()
            .of_floors()
            .map(|(floor, _)| floor),
        Some(1)
    );
    assert!(office.navigate(1, t0));
    assert_eq!(
        office
            .footer_scene(&scene)
            .floor_place()
            .of_floors()
            .map(|(floor, _)| floor),
        Some(2)
    );
    assert_eq!(
        office.footer_scene(&scene).scene().agents.len(),
        project_floor_scene(&scene, 1).scene().agents.len()
    );
}

/// The anim floor `floor` of `office` last drew its pet in.
fn drawn_pet_anim(office: &OfficeSession, floor: usize) -> crate::pack::Piece {
    let hovers = (office.floor(floor).and_then(|f| f.raster.hovers())).expect("a frame");
    (hovers.listed().iter())
        .find_map(|hover| match hover.target {
            crate::hit::HoverTarget::Pet(pet) => Some(pet.anim),
            _ => None,
        })
        .expect("a pet drawn")
}

/// An office of two idle floors and its twin no one pets, drawn at the same
/// instants: on an idle floor an unpetted pet walks or sleeps, so a sitting
/// one is petted.
struct PettedTwins {
    scene: SceneState,
    petted: OfficeSession,
    plain: OfficeSession,
}

impl PettedTwins {
    fn new() -> Self {
        let pack = Arc::new(crate::pack::test_office());
        Self {
            scene: make_scene(3, 2),
            petted: OfficeSession::new(Arc::clone(&pack)),
            plain: OfficeSession::new(pack),
        }
    }

    /// Both drawn at `now`, each floor picking its pet of `pets`.
    fn render(&mut self, pets: &[Pet], now: SystemTime) {
        for office in [&mut self.petted, &mut self.plain] {
            let look = crate::look::Look::HALF_BLOCKS;
            render_office_with(office, look, &self.scene, Conditions::default(), now, pets);
        }
    }

    fn navigate(&mut self, floor: usize, now: SystemTime) {
        for office in [&mut self.petted, &mut self.plain] {
            assert!(office.navigate(floor, now), "premise: a slide to {floor}");
        }
    }

    /// Whether floor `floor`'s `kind` pet sat in the petted office's last
    /// frame of it.
    fn sits(&self, floor: usize, kind: crate::pet::PetKind) -> bool {
        assert_ne!(
            drawn_pet_anim(&self.plain, floor),
            kind.sit_anim(),
            "premise: an unpetted pet sits on floor {floor}"
        );
        drawn_pet_anim(&self.petted, floor) == kind.sit_anim()
    }
}

/// A petting plays on the floor it was given on, which a slide away shows
/// beside the floor it lands on, and what a press, the cursor and a tooltip
/// read over a floor is that floor's: a pet petted on one floor, then
/// another, plays on each.
#[test]
fn a_petting_plays_only_on_its_own_floor() {
    use crate::pet::{PET_DURATION_MS, PetKind};
    const { assert!(2 * TRANSITION_DURATION_MS < PET_DURATION_MS) };
    let slide = Duration::from_millis(TRANSITION_DURATION_MS);
    let pets = [Pet::defaulted(PetKind::Cat)];
    let mut twins = PettedTwins::new();
    let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    twins.render(&pets, start);
    twins.navigate(1, start);
    let t0 = start + slide;
    twins.render(&pets, t0);
    assert!(twins.petted.pet(PetKind::Cat, t0), "the record");
    twins.render(&pets, t0);
    assert!(twins.sits(1, PetKind::Cat), "the floor showing plays it");
    twins.navigate(0, t0);
    twins.render(&pets, t0 + slide / 2);
    assert_eq!(twins.petted.nav().current(), 1, "premise: mid-slide");
    assert!(twins.sits(1, PetKind::Cat), "the floor it leaves plays it");
    assert!(
        !twins.sits(0, PetKind::Cat),
        "the floor it reaches does not"
    );
    let t1 = t0 + slide;
    twins.render(&pets, t1);
    assert!(!twins.sits(0, PetKind::Cat));
    assert!(
        (twins.petted.showing_pets(&pets, t1).petting).is_none(),
        "a pointer over floor 0 reads no petting"
    );
    assert!(twins.petted.pet(PetKind::Cat, t1), "floor 0's own record");
    twins.navigate(1, t1);
    let t2 = t1 + slide;
    twins.render(&pets, t2);
    assert!(twins.sits(1, PetKind::Cat), "floor 1's petting plays on");
    assert!(
        (twins.petted.showing_pets(&pets, t2).petting).is_some(),
        "a pointer over floor 1 reads its petting"
    );
}

/// A petting refuses another until it is over: a millisecond short of its
/// length it still plays and still refuses, and at its length it is over and
/// a new one is recorded.
#[test]
fn a_petting_refuses_another_while_it_plays() {
    use crate::pet::{PET_DURATION_MS, PetKind};
    let pets = [Pet::defaulted(PetKind::Cat)];
    let mut twins = PettedTwins::new();
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    twins.render(&pets, t);
    assert!(twins.petted.pet(PetKind::Cat, t));
    let last = t + Duration::from_millis(PET_DURATION_MS - 1);
    twins.render(&pets, last);
    assert!(
        twins.sits(0, PetKind::Cat),
        "it plays to its last millisecond"
    );
    assert!((twins.petted.showing_pets(&pets, last).petting).is_some());
    assert!(!twins.petted.pet(PetKind::Cat, last), "and refuses another");
    let over = t + Duration::from_millis(PET_DURATION_MS);
    twins.render(&pets, over);
    assert!(!twins.sits(0, PetKind::Cat), "over at its length");
    assert!((twins.petted.showing_pets(&pets, over).petting).is_none());
    assert!(
        twins.petted.pet(PetKind::Cat, over),
        "a new one is recorded"
    );
}

/// A petting plays for the pet petted: a floor that draws another kind since
/// plays none, and that pet can be petted at once.
#[test]
fn a_petting_plays_only_for_the_pet_petted() {
    use crate::pet::PetKind;
    let (cats, dogs) = (
        [Pet::defaulted(PetKind::Cat)],
        [Pet::defaulted(PetKind::Dog)],
    );
    let mut twins = PettedTwins::new();
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    twins.render(&cats, t);
    assert!(twins.petted.pet(PetKind::Cat, t));
    let later = t + FRAME;
    twins.render(&dogs, later);
    assert!(!twins.sits(0, PetKind::Dog));
    assert!((twins.petted.showing_pets(&dogs, later).petting).is_none());
    assert!(twins.petted.pet(PetKind::Dog, later));
}

/// A lift goes to the floor showing and nothing during a slide; its carry and
/// drop go to the floor it lifted on, whatever shows since, and nothing after.
#[test]
fn a_grip_stays_on_the_floor_it_lifted_on() {
    use crate::interact::{Figure, Gesture, GripFloor};
    use crate::layout::Point;
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let at = Point { x: 4, y: 4 };
    let lift = Gesture::Lift {
        figure: Figure::Pet(crate::pet::PetKind::Cat),
        at,
    };
    let mut nav = FloorNav::default();
    let mut gripped = GripFloor::default();
    assert_eq!(gripped.of(&lift, &nav), Some(0));
    assert!(nav.navigate(1, t0));
    assert_eq!(gripped.of(&Gesture::Carry(at), &nav), Some(0));
    nav.settle(2, t0 + Duration::from_millis(TRANSITION_DURATION_MS));
    assert_eq!(nav.current(), 1);
    assert_eq!(gripped.of(&Gesture::Drop(at), &nav), Some(0));
    assert_eq!(
        gripped.of(&Gesture::Carry(at), &nav),
        None,
        "a drop ends the grip"
    );
    assert!(nav.navigate(0, t0));
    assert_eq!(
        gripped.of(&lift, &nav),
        None,
        "a slide shows no floor to lift on"
    );
    assert_eq!(gripped.of(&Gesture::Drop(at), &nav), None);
}

/// An office shows the floor its navigation holds, of the floors its scene
/// fills, with that floor's `F{floor}/{floors}`; a slide composes both floors, hits
/// nothing, and lands on its destination.
#[test]
fn an_office_session_shows_each_floor_and_slides_between_them() {
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let scene = make_scene(3, 2);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
    let render = |office: &mut OfficeSession, now| {
        office.render(
            crate::look::Look::HALF_BLOCKS,
            crate::look::RenderInputs {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                viewport: Viewport::full(160, 96),
                gateway: None,
                debug_walkable: false,
                dim: crate::look::Dim::NONE,
            },
            &[],
            theme.surface.bg_fallback,
        )
    };
    let _ = render(&mut office, t0);
    assert!(
        matches!(office.picture(), Some(crate::look::Picture::Floor(_))),
        "floor 1 lays out"
    );
    assert_eq!(office.n_floors(), 2);
    let shown_floor = |office: &OfficeSession| {
        office
            .footer_scene(&scene)
            .floor_place()
            .of_floors()
            .map(|(floor, _)| floor)
    };
    assert_eq!(shown_floor(&office), Some(1));
    assert!(office.navigate(1, t0));
    let mid = t0 + Duration::from_millis(TRANSITION_DURATION_MS / 2);
    let _ = render(&mut office, mid);
    let slide = office.picture().expect("the slide is composed");
    assert!(
        matches!(slide, crate::look::Picture::Slide(_)),
        "a slide has no one layout"
    );
    assert!(slide.hits().is_none(), "a slide hits nothing");
    let landed = t0 + Duration::from_millis(TRANSITION_DURATION_MS);
    let _ = render(&mut office, landed);
    assert!(matches!(
        office.picture(),
        Some(crate::look::Picture::Floor(_))
    ));
    assert_eq!((office.nav().current(), shown_floor(&office)), (1, Some(2)));
    let pets: Vec<crate::pet::Pet> = (0..8)
        .map(|i| crate::pet::Pet {
            kind: crate::pet::PetKind::Cat,
            name: format!("cat{i}"),
        })
        .collect();
    assert_eq!(
        office
            .showing_pets(&pets, landed)
            .pet
            .map(|p| p.name.as_str()),
        crate::pet::select_pet_for_floor(floor_seed(1), &pets).map(|p| p.name.as_str()),
        "the floor showing's pet"
    );
}

/// The whole office's [`FloorNamesakes`](crate::nameplate::FloorNamesakes)
/// name each agent as its floor's badge does, so a namesake upstairs leaves a
/// label bare.
#[test]
fn every_floors_badges_read_the_offices_floor_nameplates() {
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let mut scene = make_scene(4, 2);
    let labels = ["cc\u{b7}api", "cc\u{b7}api", "cc\u{b7}web", "cc\u{b7}api"];
    for (i, label) in labels.into_iter().enumerate() {
        let id = AgentId::from_transcript_path(&format!("/p/{i}.jsonl"));
        let agent = scene.agents.get_mut(&id).expect("make_scene's agent");
        agent.label = label.into();
    }
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
    let namesakes = crate::nameplate::FloorNamesakes::of(&scene);
    let mut badged = 0;
    let landed = t0 + Duration::from_millis(TRANSITION_DURATION_MS);
    for (floor, now) in [(0, t0), (1, landed)] {
        if floor > 0 {
            assert!(office.navigate(floor, t0));
        }
        let _ = office.render(
            crate::look::Look::HALF_BLOCKS,
            crate::look::RenderInputs {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                viewport: Viewport::full(160, 96),
                gateway: None,
                debug_walkable: false,
                dim: crate::look::Dim::NONE,
            },
            &[],
            theme.surface.bg_fallback,
        );
        let Some(crate::look::Picture::Floor(picture)) = office.picture() else {
            panic!("floor {floor} lays out");
        };
        let text = picture.text.expect("a classic floor hands its text over");
        for badge in text.badges {
            let whole = namesakes.nameplate(&scene.agents[&badge.agent]);
            assert_eq!(badge.name.text(), whole.to_string(), "floor {floor}");
            badged += 1;
        }
    }
    assert_eq!(badged, labels.len(), "premise: every agent wears a badge");
    let upstairs = &scene.agents[&AgentId::from_transcript_path("/p/3.jsonl")];
    assert!(
        crate::nameplate::Namesakes::of(scene.agents.values())
            .nameplate(upstairs)
            .suffix()
            .is_some(),
        "premise: one count over the whole office would suffix the namesake upstairs"
    );
}

/// A cutaway slide bakes both floors' text whoever sets it on a floor
/// showing, so the text moves with its floor: it starts on the leaving
/// floor's own frame, its board and badges included.
#[test]
fn a_cutaway_slide_bakes_its_floors_text() {
    use crate::look::{Look, WorldText};
    let pack = Arc::new(crate::pack::test_office());
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let scene = make_scene(3, 2);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    // The slide `after` its start, or the floor showing.
    let frame = |text, after: Option<u64>| {
        let mut office = OfficeSession::new(Arc::clone(&pack));
        let look = Look::Cutaway {
            scale: crate::render_scale::RenderScale::new(4).expect("nonzero"),
            text,
        };
        let render = |office: &mut OfficeSession, now| {
            office.render(
                look,
                crate::look::RenderInputs {
                    world: FloorInputs {
                        scene: &scene,
                        now,
                        conditions: Conditions::default(),
                        pets: PetInputs::default(),
                    },
                    theme,
                    viewport: Viewport::full(160, 96),
                    gateway: None,
                    debug_walkable: false,
                    dim: crate::look::Dim::NONE,
                },
                &[],
                theme.surface.bg_fallback,
            )
        };
        let _ = render(&mut office, t0);
        if let Some(after) = after {
            assert!(office.navigate(1, t0));
            let _ = render(&mut office, t0 + Duration::from_millis(after));
        }
        office
            .picture()
            .expect("composed")
            .pixels()
            .as_slice()
            .to_vec()
    };
    let baked = frame(WorldText::Baked, None);
    assert_ne!(
        frame(WorldText::HALF_BLOCKS, None),
        baked,
        "a floor showing leaves its text to the host"
    );
    assert_eq!(
        frame(WorldText::HALF_BLOCKS, Some(0)),
        baked,
        "a slide starts on it"
    );
    assert_eq!(
        frame(WorldText::HALF_BLOCKS, Some(TRANSITION_DURATION_MS / 2)),
        frame(WorldText::Baked, Some(TRANSITION_DURATION_MS / 2)),
        "a slide bakes it"
    );
}

/// Under a host's dim, the gap a slide leaves between its floors is dimmed
/// as the floors are: no band of it shows at full brightness.
#[test]
fn a_slides_gap_dims_with_its_floors() {
    use crate::look::{Dim, Look};
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let scene = make_scene(3, 2);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let gap = crate::sprite::Rgb {
        r: u8::MAX,
        g: 0,
        b: u8::MAX,
    };
    let dim = Dim::from_brightness(0.4);
    let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
    let render = |office: &mut OfficeSession, now| {
        office.render(
            Look::HALF_BLOCKS,
            crate::look::RenderInputs {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                viewport: Viewport::full(160, 96),
                gateway: None,
                debug_walkable: false,
                dim,
            },
            &[],
            gap,
        )
    };
    let _ = render(&mut office, t0);
    assert!(office.navigate(1, t0));
    let _ = render(
        &mut office,
        t0 + Duration::from_millis(TRANSITION_DURATION_MS / 2),
    );
    let slide = office.picture().expect("composed").pixels();
    let rows = |rgb| {
        (0..slide.height())
            .filter(|&y| (0..slide.width()).all(|x| slide.get(x, y) == rgb))
            .count()
    };
    assert!(rows(dim.of(gap)) > 0, "the slide shows its gap");
    assert_eq!(rows(gap), 0, "a gap row at full brightness");
}

/// A frame that drew no office keeps nothing of the last: a pointer hits
/// nothing and the audio hears no one at the floor's waypoints.
#[test]
fn a_frame_without_the_office_forgets_the_last() {
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let now0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let mut scene = make_scene(1, 8);
    for slot in scene.agents.values_mut() {
        slot.created_at = now0;
        slot.arrived_at = Some(slot.created_at);
        slot.state_started_at = now0;
        slot.last_event_at = now0;
    }
    let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
    // A BUDGET for the wander to bring someone to a waypoint, not part of
    // the assertion.
    let occupied = (0..600u64).any(|step| {
        let _ = office.render(
            crate::look::Look::HALF_BLOCKS,
            crate::look::RenderInputs {
                world: FloorInputs {
                    scene: &scene,
                    now: now0 + Duration::from_secs(3 * step),
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                viewport: Viewport::full(160, 96),
                gateway: None,
                debug_walkable: false,
                dim: crate::look::Dim::NONE,
            },
            &[],
            theme.surface.bg_fallback,
        );
        office.picture().is_some() && !office.heard_occupied().is_empty()
    });
    assert!(occupied, "someone reaches a waypoint the audio hears");
    let whole = crate::layout::Bounds {
        x: 0,
        y: 0,
        width: 160,
        height: 96,
    };
    assert!(
        office
            .picture()
            .and_then(|p| p.hits().map(|h| h.at(whole, None).is_some()))
            .unwrap_or_default(),
        "the frame drawn shows its agents"
    );
    let _ = office.drew_no_office(&scene, Conditions::default(), now0);
    assert!(office.picture().is_none(), "a pointer hits nothing");
    assert!(office.heard_occupied().is_empty());
}

/// A frame that draws no office ends a slide at once on its destination,
/// whichever refuses it: a viewport the scene can't lay out, in either look,
/// or a screen its painter finds too small. No slide of the last frames
/// drawn runs on unseen.
#[test]
fn a_frame_without_the_office_ends_a_slide_on_its_destination() {
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let scene = make_scene(3, 2);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let mid = t0 + Duration::from_millis(TRANSITION_DURATION_MS / 2);
    let min = crate::layout::min_layout_size();
    let refused = Viewport::full(min.w, min.h - 1);
    let render = |office: &mut OfficeSession, look, viewport, now| {
        let _ = office.render(
            look,
            crate::look::RenderInputs {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                viewport,
                gateway: None,
                debug_walkable: false,
                dim: crate::look::Dim::NONE,
            },
            &[],
            theme.surface.bg_fallback,
        );
    };
    let sliding = |look| {
        let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
        render(&mut office, look, PAINTED, t0);
        assert!(office.navigate(1, t0), "a second floor to slide to");
        render(&mut office, look, PAINTED, t0);
        assert!(
            matches!(office.picture(), Some(crate::look::Picture::Slide(_))),
            "{look:?}: premise: a slide that lays out composes"
        );
        office
    };
    let landed = |office: &OfficeSession| {
        (
            office.picture().is_none(),
            office.nav().transition().is_none(),
            office.nav().current(),
        )
    };
    for look in looks() {
        let mut office = sliding(look);
        render(&mut office, look, refused, mid);
        assert_eq!(landed(&office), (true, true, 1), "{look:?}");
    }
    let [look, _] = looks();
    let mut office = sliding(look);
    let _ = office.drew_no_office(&scene, Conditions::default(), mid);
    assert_eq!(landed(&office), (true, true, 1), "a painter's refusal");
}

/// An office whose upper floor empties shows one floor: the count and the
/// `F{floor}/{floors}` follow the live scene, not the views kept.
#[test]
fn an_office_session_follows_its_floors_down() {
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
    let render = |office: &mut OfficeSession, scene: &SceneState| {
        office.render(
            crate::look::Look::HALF_BLOCKS,
            crate::look::RenderInputs {
                world: FloorInputs {
                    scene,
                    now: t0,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                viewport: Viewport::full(160, 96),
                gateway: None,
                debug_walkable: false,
                dim: crate::look::Dim::NONE,
            },
            &[],
            theme.surface.bg_fallback,
        )
    };
    let two = make_scene(3, 2);
    let _ = render(&mut office, &two);
    assert_eq!(office.n_floors(), 2);
    let one = make_scene(2, 2);
    let _ = render(&mut office, &one);
    assert_eq!(office.n_floors(), 1);
    assert!(
        office
            .footer_scene(&one)
            .floor_place()
            .of_floors()
            .is_none(),
        "one floor shows no F1/1"
    );
}

/// A lifted agent hangs where the pointer is, in front of the room; set
/// down, it walks home from the floor near the drop and sits.
#[test]
fn a_lifted_agent_hangs_from_the_pointer_and_walks_home_when_set_down() {
    use crate::interact::{Figure, Gesture};
    use crate::layout::Point;
    use crate::pose::Pose;
    let scene = make_scene(1, 4);
    let id = *scene.agents.keys().next().expect("one agent");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
    let viewport = Viewport::full(160, 96);
    let step = |session: &mut FloorSession, now| {
        session
            .step(
                FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                viewport,
            )
            .expect("lays out")
    };
    step(&mut session, t0);
    let at = Point { x: 40, y: 70 };
    session.floor_mut().grip(&Gesture::Lift {
        figure: Figure::Agent(id),
        at,
    });
    let held = step(&mut session, t0 + Duration::from_millis(100));
    assert_eq!(held.frame.poses[&id], Some(Pose::Held { at }));
    assert_eq!(
        held.frame.characters.iter().map(|c| c.sort_row).max(),
        Some(u16::MAX),
        "drawn in front of the room"
    );
    let at = Point { x: 50, y: 72 };
    session.floor_mut().grip(&Gesture::Carry(at));
    session.floor_mut().grip(&Gesture::Drop(at));
    let dropped = step(&mut session, t0 + Duration::from_millis(200));
    let Some(Pose::Walking { segment, .. }) = dropped.frame.poses[&id] else {
        panic!("set down, it walks home: {:?}", dropped.frame.poses[&id]);
    };
    let from = segment.from();
    assert!(
        from.x.abs_diff(at.x) <= 8 && from.y.abs_diff(at.y) <= 8,
        "from the floor near the drop: {from:?}"
    );
    // Set down where no leg reaches, it lands home rather than off the floor.
    let lift_again = Gesture::Lift {
        figure: Figure::Agent(id),
        at,
    };
    let far = Point {
        x: u16::MAX,
        y: u16::MAX,
    };
    session.floor_mut().grip(&lift_again);
    session.floor_mut().grip(&Gesture::Drop(far));
    let landed = step(&mut session, t0 + Duration::from_millis(300));
    let desk = landed
        .layout
        .home_desk_of(&scene.agents[&id])
        .expect("a desk");
    let home = crate::pose::desk_leg_endpoint(desk, &landed.layout).0;
    match landed.frame.poses[&id] {
        Some(Pose::Walking { segment, .. }) => {
            assert_eq!(segment.from(), home, "it walks from home");
        }
        Some(Pose::Held { .. }) | None => panic!("not landed: {:?}", landed.frame.poses[&id]),
        Some(_) => {}
    }
    let sat = (1..300)
        .map(|tenth| step(&mut session, t0 + Duration::from_millis(200 + 100 * tenth)))
        .find_map(|s| s.frame.poses[&id].filter(|p| !matches!(p, Pose::Walking { .. })));
    assert_eq!(sat, Some(Pose::SeatedIdle), "home, it sits");
}

/// `scene` stepped on `session` at `now`, its floor moving at `motion`.
fn frame_at(
    session: &mut FloorSession,
    scene: &SceneState,
    motion: Motion,
    now: SystemTime,
) -> crate::sim::SimFrame {
    session
        .step(
            FloorInputs {
                scene,
                now,
                conditions: Conditions::default().with_motion(motion),
                pets: PetInputs::default(),
            },
            Viewport::full(160, 96),
        )
        .expect("lays out")
        .frame
}

/// The elevator follows each walk, not the tier: a walk set off under Full and
/// still under way when Still comes on opens it, and one Still ended at once
/// opens it for no one when Full comes back.
#[test]
fn the_elevator_opens_for_a_walk_through_it_across_a_tier_change() {
    let scene = make_scene(1, 4);
    let pack = Arc::new(crate::pack::test_office());
    let door = |first: Motion, then: Motion| {
        let mut session = FloorSession::new(Arc::clone(&pack));
        frame_at(&mut session, &scene, first, t0() + FRAME);
        frame_at(&mut session, &scene, then, t0() + 10 * FRAME).door_frame
    };
    assert_ne!(
        door(Motion::Full, Motion::Full),
        0,
        "premise: it opens under Full"
    );
    assert_ne!(
        door(Motion::Full, Motion::Still),
        0,
        "a walk under way opens it"
    );
    assert_eq!(
        door(Motion::Still, Motion::Full),
        0,
        "a walk Still ended opens nothing"
    );
}

/// Under Still the pairing swap takes one frame: the frame the device's office
/// changes machine draws the demo cast gone and the live cast seated.
#[test]
fn under_still_a_machine_change_swaps_the_cast_in_one_frame() {
    use crate::pose::Pose;
    use pixtuoid_core::remote::{Machine, Os, RemoteOffice, encode};
    use pixtuoid_core::state::MAX_FLOORS;
    let cast = |names: [&str; 2]| {
        let mut scene = SceneState::uniform(MAX_FLOORS);
        for name in names {
            let id = AgentId::from_transcript_path(&format!("/{name}.jsonl"));
            scene.agents.insert(id, make_slot(id, ActivityState::Idle));
        }
        scene
    };
    let received = |office: &mut RemoteOffice, scene: &SceneState, from: &Machine, at| {
        let line = encode(scene, from, at).expect("a scene encodes");
        office.apply(line.as_bytes(), at).expect("it applies");
    };
    let (demo, live) = (cast(["a", "b"]), cast(["c", "d"]));
    let switch = t0() + Duration::from_secs(1);
    // The demo cast's poses before the switch, and everyone's at it.
    let swap = |motion: Motion| {
        let mut office = RemoteOffice::new([2; MAX_FLOORS]);
        let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
        received(&mut office, &demo, &Machine::new("demo", Os::Other), t0());
        let before = frame_at(&mut session, office.scene(), motion, t0()).poses;
        let live_machine = Machine::new("studio", Os::Macos);
        received(&mut office, &live, &live_machine, switch);
        (
            before,
            frame_at(&mut session, office.scene(), motion, switch).poses,
        )
    };
    let (_, full) = swap(Motion::Full);
    assert!(
        live.agents
            .keys()
            .all(|id| matches!(full.get(id), Some(Some(Pose::Walking { .. })))),
        "premise: under Full the live cast walks in"
    );
    let (before, after) = swap(Motion::Still);
    for id in demo.agents.keys() {
        assert_eq!(before.get(id), Some(&Some(Pose::SeatedIdle)), "premise");
    }
    for id in demo.agents.keys() {
        assert_eq!(
            after.get(id).copied().flatten(),
            None,
            "the demo cast is gone"
        );
    }
    for id in live.agents.keys() {
        assert_eq!(
            after.get(id),
            Some(&Some(Pose::SeatedIdle)),
            "the live cast sits"
        );
    }
}

/// Calm walks every agent walk as Full does, since it slows only the ambient
/// loops: each frame poses each agent alike.
#[test]
fn calm_walks_as_full_does() {
    use crate::pose::Pose;
    let arriving = make_scene(2, 4);
    let mut leaving = arriving.clone();
    let exit = t0() + Duration::from_secs(1);
    if let Some(slot) = leaving.agents.values_mut().nth(1) {
        slot.exiting_at = Some(exit);
    }
    let pack = Arc::new(crate::pack::test_office());
    let (mut full, mut calm) = (
        FloorSession::new(Arc::clone(&pack)),
        FloorSession::new(pack),
    );
    let mut walked = false;
    for i in 0..200 {
        let now = t0() + FRAME * i;
        let scene = if now < exit { &arriving } else { &leaving };
        let poses = frame_at(&mut full, scene, Motion::Full, now).poses;
        assert_eq!(
            poses,
            frame_at(&mut calm, scene, Motion::Calm, now).poses,
            "frame {i}"
        );
        walked |= (poses.values().flatten()).any(|pose| matches!(pose, Pose::Walking { .. }));
    }
    assert!(walked, "premise: the agents walk");
}

/// A drop and another figure's lift that reach a floor between two of its
/// steps both land: the one set down leaves the hand, an agent to walk home
/// and sit, a pet to rest and roam on.
#[test]
fn a_drop_and_the_next_lift_between_two_steps_both_land() {
    use crate::interact::{Figure, Gesture};
    use crate::layout::Point;
    use crate::pose::Pose;
    let pack = Arc::new(crate::pack::test_office());
    let scene = make_scene(2, 4);
    let mut ids = scene.agents.keys().copied();
    let (a, b) = (
        ids.next().expect("two agents"),
        ids.next().expect("two agents"),
    );
    let cat = crate::pet::Pet {
        kind: crate::pet::PetKind::Cat,
        name: "Mochi".into(),
    };
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let step = |session: &mut FloorSession, ms: u64| {
        session
            .step(
                FloorInputs {
                    scene: &scene,
                    now: t0 + Duration::from_millis(ms),
                    conditions: Conditions::default(),
                    pets: PetInputs {
                        pet: Some(&cat),
                        petting: None,
                    },
                },
                Viewport::full(160, 96),
            )
            .expect("lays out")
            .frame
    };
    let at = Point { x: 40, y: 70 };
    for first in [Figure::Agent(a), Figure::Pet(cat.kind)] {
        let mut session = FloorSession::new(Arc::clone(&pack));
        step(&mut session, 0);
        session.floor_mut().grip(&Gesture::Lift {
            figure: first.clone(),
            at,
        });
        step(&mut session, 100);
        session.floor_mut().grip(&Gesture::Drop(at));
        session.floor_mut().grip(&Gesture::Lift {
            figure: Figure::Agent(b),
            at,
        });
        let set_down = step(&mut session, 200);
        session.floor_mut().grip(&Gesture::Drop(at));
        let later = (3..).map(|tenth| step(&mut session, 100 * tenth));
        match first {
            Figure::Agent(_) => assert!(
                later
                    .take(300)
                    .any(|f| matches!(f.poses[&a], Some(Pose::SeatedIdle | Pose::SeatedTyping))),
                "the agent set down walks home and sits"
            ),
            _ => {
                let rests = set_down.pet.expect("the cat is drawn").pos;
                let paints = crate::creatures::PET_LONGEST_REST_MS / 100 + 50;
                assert!(
                    later
                        .take(paints as usize)
                        .any(|f| f.pet.is_some_and(|p| p.pos != rests)),
                    "the cat set down rests, then roams on from {rests:?}"
                );
            }
        }
    }
}

/// A pet or a mascot in hand is in front of the whole room, as an agent in
/// hand is: held over a sitter's head, it is what the pointer finds there.
#[test]
fn a_lifted_creature_is_in_front_of_the_room() {
    use crate::hit::HoverTarget;
    use crate::hit::SceneHit;
    use crate::interact::{Figure, Gesture};
    use crate::layout::{Bounds, Point};
    let pack = Arc::new(crate::pack::test_office());
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let mut scene = make_scene(1, 4);
    let id = *scene.agents.keys().next().expect("one agent");
    // At work, so it stays in its chair.
    for slot in scene.agents.values_mut() {
        slot.state = ActivityState::Running {
            item: Some(ToolUse {
                tool_use_id: None,
                detail: None,
                kind: pixtuoid_core::state::ToolKind::Edit,
            }),
        };
    }
    let lobster = crate::creatures::openclaw_key("18789");
    scene.insert_daemon(
        lobster.source(),
        lobster.instance().clone(),
        pixtuoid_core::state::DaemonPresence {
            liveness: pixtuoid_core::state::DaemonLiveness::UP,
            active_sessions: 0,
            last_seen: SystemTime::UNIX_EPOCH,
            entered_at: SystemTime::UNIX_EPOCH,
            in_flight_turns: Default::default(),
            current_pid: Some(1),
        },
    );
    let cat = crate::pet::Pet {
        kind: crate::pet::PetKind::Cat,
        name: "Mochi".into(),
    };
    let viewport = Viewport::full(160, 96);
    let render = |session: &mut FloorSession, look, now| {
        session.render(
            look,
            crate::look::RenderInputs {
                world: FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs {
                        pet: Some(&cat),
                        petting: None,
                    },
                },
                theme,
                viewport,
                gateway: None,
                debug_walkable: false,
                dim: crate::look::Dim::NONE,
            },
        );
        assert!(session.picture().is_some(), "lays out");
    };
    let cell = |at: Point| Bounds {
        x: at.x,
        y: at.y,
        width: 1,
        height: 1,
    };
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_060);
    let looks = [
        crate::look::Look::HALF_BLOCKS,
        crate::look::Look::Cutaway {
            scale: crate::render_scale::RenderScale::new(4).expect("nonzero"),
            text: crate::look::WorldText::Baked,
        },
    ];
    for (look, figure) in looks.into_iter().flat_map(|look| {
        [Figure::Pet(cat.kind), Figure::Mascot(lobster.clone())].map(|figure| (look, figure))
    }) {
        let mut session = FloorSession::new(Arc::clone(&pack));
        render(&mut session, look, now);
        let head = (0..viewport.size.h)
            .flat_map(|y| (0..viewport.size.w).map(move |x| Point { x, y }))
            .find(|&p| {
                session.picture().is_some_and(|picture| {
                    matches!(
                        picture.hits.at(cell(p), None),
                        Some(SceneHit::Figure(HoverTarget::Agent(a))) if *a == id
                    )
                })
            })
            .expect("the sitter is drawn");
        session.floor_mut().grip(&Gesture::Lift {
            figure: figure.clone(),
            at: head,
        });
        // Every frame of the carry, so it never flickers behind.
        for paint in 1..=crate::anim::PAINT_FPS {
            session.floor_mut().grip(&Gesture::Carry(head));
            render(&mut session, look, now + FRAME * paint);
            let picture = session.picture().expect("drawn");
            let hit = picture.hits.at(cell(head), None);
            assert!(
                matches!(
                    (&figure, hit),
                    (Figure::Pet(_), Some(SceneHit::Figure(HoverTarget::Pet(_))))
                ) || matches!(
                    (&figure, hit),
                    (Figure::Mascot(k), Some(SceneHit::Figure(HoverTarget::Mascot(m)))) if k == m
                ),
                "{look:?} paint {paint}, {figure:?} in hand over {head:?}: {hit:?}"
            );
        }
    }
}

mod figure_box {
    use super::*;
    use crate::look::{Look, LookKind, WorldText};
    use crate::render_scale::RenderScale;

    /// A test per look, and the roster [`every_look_kind_has_a_figure_test`]
    /// reads, from the one list: a look here is a look tested.
    macro_rules! looks {
        ($($test:ident: $look:expr,)+) => {
            $(
                #[test]
                fn $test() {
                    holds_its_outfit_every_frame_in($look);
                }
            )+
            const LOOKS: &[fn(RenderScale) -> Look] = &[$($look),+];
        };
    }

    looks! {
        holds_its_outfit_every_frame_in_half_blocks: |_| Look::HALF_BLOCKS,
        holds_its_outfit_every_frame_in_the_classic_at_its_densest_art: |densest| Look::Classic {
            scale: densest,
            text: WorldText::HALF_BLOCKS,
        },
        holds_its_outfit_every_frame_in_the_classic_past_its_densest_art: |densest| Look::Classic {
            scale: past(densest),
            text: WorldText::HALF_BLOCKS,
        },
        holds_its_outfit_every_frame_in_the_cutaway_at_one: |_| Look::Cutaway {
            scale: RenderScale::ONE,
            text: WorldText::HALF_BLOCKS,
        },
        holds_its_outfit_every_frame_in_the_cutaway_at_its_densest_art: |densest| Look::Cutaway {
            scale: densest,
            text: WorldText::HALF_BLOCKS,
        },
        holds_its_outfit_every_frame_in_the_cutaway_past_its_densest_art: |densest| Look::Cutaway {
            scale: past(densest),
            text: WorldText::HALF_BLOCKS,
        },
    }

    /// A kind added to [`LookKind`] fails here until [`looks!`] tests a look of it.
    #[test]
    fn every_look_kind_has_a_figure_test() {
        let densest = RenderScale::from(crate::pack::test_office().max_density_variant());
        for kind in LookKind::ALL {
            assert!(
                LOOKS.iter().any(|at| at(densest).kind() == *kind),
                "{kind:?}"
            );
        }
    }

    /// Past its densest art a look blits each art pixel larger, and
    /// `paint_figure` cuts hair by whole art rows.
    fn past(densest: RenderScale) -> RenderScale {
        RenderScale::new(2 * densest.get()).expect("nonzero")
    }

    /// A host crops and rings a person by the box its picture's own hits give: on
    /// every frame of a walk in the look `at` its pack's densest art gives, at the
    /// canvas's edges too, the box lies on the canvas, holds what the person's
    /// outfit draws at the picture's scale, and stands on the half blocks' columns
    /// and feet; it leaves with its agent's floor and its agent. A test per look,
    /// so the suite runs them side by side.
    fn holds_its_outfit_every_frame_in(at: fn(RenderScale) -> Look) {
        use crate::hit::HoverTarget;
        use crate::interact::{Figure, Gesture};
        use crate::layout::{Bounds, Point};
        let pack = Arc::new(crate::pack::test_office());
        let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
        let viewport = Viewport::full(160, 96);
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        // Long idle, their trips walk one to the canvas's west edge and one to its
        // east; the third is held at its top.
        let [west, east, held] = ["/edge/9.jsonl", "/edge/22.jsonl", "/edge/held5.jsonl"]
            .map(AgentId::from_transcript_path);
        // Twins but for their cwd, so for their outfit: where their pictures
        // differ, a sprite drew.
        let mut twins = ["/alpha", "/omega"].map(|cwd| {
            let mut scene = SceneState::uniform(16);
            let idle = t0 - Duration::from_secs(900);
            for (desk, id) in [(1, west), (6, east), (0, held)] {
                scene.agents.insert(
                    id,
                    AgentSlot {
                        cwd: Arc::from(Path::new(cwd)),
                        state_started_at: idle,
                        created_at: idle,
                        arrived_at: Some(idle),
                        last_event_at: idle,
                        desk: Some(FloorDesk::new(0, desk)),
                        ..make_slot(id, ActivityState::Idle)
                    },
                );
            }
            scene
        });
        let densest = RenderScale::from(pack.max_density_variant());
        let look = at(densest);
        let scale = |look| match look {
            Look::Classic { scale, .. } | Look::Cutaway { scale, .. } => scale,
        };
        let looks: Vec<Look> = [Look::HALF_BLOCKS]
            .into_iter()
            .chain((look != Look::HALF_BLOCKS).then_some(look))
            .collect();
        let mut offices: Vec<[OfficeSession; 2]> = looks
            .iter()
            .map(|_| [(); 2].map(|()| OfficeSession::new(Arc::clone(&pack))))
            .collect();
        // Each look's agent boxes at `now`, the twins' alike, every pixel where
        // the twins differ inside one of them, and whose outfit showed.
        let frame = |offices: &mut [OfficeSession; 2], twins: &[SceneState; 2], look, now| {
            let [a, b] = [0, 1].map(|i| {
                let _feed = offices[i].render(
                    look,
                    crate::look::RenderInputs {
                        world: FloorInputs {
                            scene: &twins[i],
                            now,
                            conditions: Conditions::default(),
                            pets: PetInputs::default(),
                        },
                        theme,
                        viewport,
                        gateway: None,
                        debug_walkable: false,
                        dim: crate::look::Dim::NONE,
                    },
                    &[],
                    crate::sprite::Rgb { r: 0, g: 0, b: 0 },
                );
                let picture = offices[i].picture().expect("lays out");
                let hits = picture.hits().expect("a floor, not a slide");
                let boxes: Vec<(AgentId, Bounds)> = hits
                    .figures()
                    .filter_map(|(target, at)| match target {
                        HoverTarget::Agent(id) => Some((*id, at)),
                        _ => None,
                    })
                    .collect();
                (picture.pixels().clone(), boxes, hits.layout().clone())
            });
            assert_eq!(a.1, b.1, "{look:?}: premise: the twins draw alike");
            let (pixels, boxes, layout) = a;
            let per_unit = scale(look).to_buffer(1);
            let mut shown = vec![false; boxes.len()];
            let width = usize::from(pixels.width());
            let rows = pixels
                .as_slice()
                .chunks(width)
                .zip(b.0.as_slice().chunks(width));
            for (y, (ours, theirs)) in (0..).zip(rows) {
                if ours == theirs {
                    continue;
                }
                let differ = (0..)
                    .zip(ours.iter().zip(theirs))
                    .filter(|(_, (o, t))| o != t);
                for (x, _) in differ {
                    let (ux, uy) = (x / per_unit, y / per_unit);
                    let whose = boxes.iter().position(|(_, at)| {
                        (at.x..at.x + at.width).contains(&ux)
                            && (at.y..at.y + at.height).contains(&uy)
                    });
                    let whose = whose.unwrap_or_else(|| {
                        panic!("{look:?} at {now:?}: ({x}, {y}) drawn outside {boxes:?}")
                    });
                    shown[whose] = true;
                }
            }
            for (id, at) in &boxes {
                assert!(
                    at.x + at.width <= layout.buf_w && at.y + at.height <= layout.buf_h,
                    "{look:?}: {id:?}'s {at:?} leaves the canvas"
                );
            }
            let showed = boxes.iter().zip(shown).filter(|(_, s)| *s);
            let showed: Vec<AgentId> = showed.map(|((id, _), _)| *id).collect();
            (boxes, showed)
        };
        let (mut west_edge, mut east_edge, mut top_edge, mut rose) = (false, false, false, false);
        let mut showed = std::collections::HashSet::new();
        for step in 0..140 {
            let now = t0 + Duration::from_millis(250) * step;
            let mut flat = Vec::new();
            for (shown_in, offices) in looks.iter().zip(&mut offices) {
                let (boxes, shown) = frame(offices, &twins, *shown_in, now);
                if *shown_in == look {
                    showed.extend(shown);
                }
                let look = shown_in;
                assert_eq!(boxes.len(), 3, "{look:?}: premise: all three are drawn");
                if *look == Look::HALF_BLOCKS {
                    for &(_, at) in &boxes {
                        west_edge |= at.x == 0;
                        east_edge |= at.right() == viewport.size.w;
                        top_edge |= at.y == 0;
                    }
                    flat = boxes;
                    continue;
                }
                for (id, at) in &boxes {
                    let (_, f) = flat.iter().find(|(f, _)| f == id).expect("drawn flat too");
                    assert_eq!(
                        (at.x, at.width, at.y + at.height),
                        (f.x, f.width, f.y + f.height),
                        "{look:?}: {id:?} on other columns or feet than the classic's"
                    );
                    assert!(at.y <= f.y, "{look:?}: {id:?}'s {at:?} sinks below {f:?}");
                    rose |= at.y < f.y;
                }
            }
            // Lifted mid-room, where its hair rises over its frame, then carried
            // to the top, where the canvas cuts it.
            let x = viewport.size.w / 2;
            let grip = match step {
                0 => Gesture::Lift {
                    figure: Figure::Agent(held),
                    at: Point {
                        x,
                        y: viewport.size.h / 2,
                    },
                },
                1 => Gesture::Carry(Point { x, y: 0 }),
                _ => continue,
            };
            for office in offices.iter_mut().flatten() {
                office.grip(&grip);
            }
        }
        assert!(west_edge && east_edge && top_edge, "premise: the edges");
        let dense_cutaway =
            matches!(look, Look::Cutaway { scale, .. } if scale.get() >= densest.get());
        assert_eq!(
            rose, dense_cutaway,
            "premise: only the cutaway's dense art rises over the frame"
        );
        assert_eq!(showed.len(), 3, "premise: every outfit shows");
        let now = t0 + Duration::from_secs(60);
        for twin in &mut twins {
            let slot = twin.agents.get_mut(&west).expect("west");
            slot.desk = Some(FloorDesk::new(1, 0));
            twin.agents.remove(&east);
        }
        for (look, offices) in looks.iter().zip(&mut offices) {
            let (boxes, _) = frame(offices, &twins, *look, now);
            assert_eq!(
                boxes.iter().map(|&(id, _)| id).collect::<Vec<_>>(),
                [held],
                "{look:?}: one upstairs and one gone"
            );
        }
    }
}

/// A creature not in hand sorts on its frame's south row, both painters'
/// order: the pet and the mascot alike.
#[test]
fn a_creature_not_in_hand_sorts_on_its_frames_south_row() {
    use crate::layout::{Pivot, sort_row_at};
    let pack = Arc::new(crate::pack::test_office());
    let mut scene = make_scene(1, 4);
    let lobster = crate::creatures::openclaw_key("18789");
    scene.insert_daemon(
        lobster.source(),
        lobster.instance().clone(),
        pixtuoid_core::state::DaemonPresence {
            liveness: pixtuoid_core::state::DaemonLiveness::UP,
            active_sessions: 0,
            last_seen: SystemTime::UNIX_EPOCH,
            entered_at: SystemTime::UNIX_EPOCH,
            in_flight_turns: Default::default(),
            current_pid: Some(1),
        },
    );
    let cat = crate::pet::Pet {
        kind: crate::pet::PetKind::Cat,
        name: "Mochi".into(),
    };
    let mut session = FloorSession::new(Arc::clone(&pack));
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let (mut pets, mut mascots) = (0u32, 0u32);
    for paint in 0..crate::anim::PAINT_FPS * 60 {
        let frame = session
            .step(
                FloorInputs {
                    scene: &scene,
                    now: t0 + FRAME * paint,
                    conditions: Conditions::default(),
                    pets: PetInputs {
                        pet: Some(&cat),
                        petting: None,
                    },
                },
                Viewport::full(160, 96),
            )
            .expect("lays out")
            .frame;
        let row = |pos, anim, frame_idx| {
            let h = crate::sim::pack_frame_size(&pack, anim, frame_idx).h;
            sort_row_at(Pivot::Center, pos, h)
        };
        if let Some(p) = &frame.pet {
            assert_eq!(p.sort_row, row(p.pos, p.anim_name, p.frame_idx), "the pet");
            pets += 1;
        }
        for m in &frame.mascots {
            assert_eq!(
                m.sort_row,
                row(m.pos, m.anim_name, m.frame_idx),
                "the mascot"
            );
            mascots += 1;
        }
    }
    assert!(pets > 0 && mascots > 0, "both drawn: {pets}/{mascots}");
}

/// A lift names an agent a frame drew, and every agent a frame draws has a
/// walk for the lift to land on, from its first frame: walking in, seated,
/// or walking out.
#[test]
fn every_drawn_agent_has_a_walk_a_lift_lands_on() {
    let mut scene = make_scene(3, 4);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let mut slots = scene.agents.values_mut();
    let seated = slots.next().expect("three agents");
    seated.created_at = t0 - Duration::from_secs(120);
    seated.arrived_at = Some(seated.created_at);
    let leaving = slots.next().expect("three agents");
    leaving.exiting_at = Some(t0);
    let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
    let stepped = session
        .step(
            FloorInputs {
                scene: &scene,
                now: t0 + FRAME,
                conditions: Conditions::default(),
                pets: PetInputs::default(),
            },
            Viewport::full(160, 96),
        )
        .expect("lays out");
    assert_eq!(stepped.frame.characters.len(), 3, "all three drawn");
    for c in &stepped.frame.characters {
        let id = stepped.frame.agents[c.agent_idx].agent_id;
        assert!(
            session.floor().ctx.walks.contains_key(&id),
            "{id:?} is drawn with no walk"
        );
    }
}

/// A pet lifted and set down within one paint lands at the drop, as an agent
/// does.
#[test]
fn a_pet_flicked_within_one_paint_lands_at_the_drop() {
    use crate::interact::{Figure, Gesture};
    use crate::layout::Point;
    let scene = make_scene(1, 4);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let cat = crate::pet::Pet {
        kind: crate::pet::PetKind::Cat,
        name: "Mochi".into(),
    };
    let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
    let pet_at = |session: &mut FloorSession, now| {
        session
            .step(
                FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs {
                        pet: Some(&cat),
                        petting: None,
                    },
                },
                Viewport::full(160, 96),
            )
            .expect("lays out")
            .frame
            .pet
            .expect("the cat is drawn")
            .pos
    };
    let before = pet_at(&mut session, t0);
    let at = Point { x: 130, y: 70 };
    let near = |p: Point| p.x.abs_diff(at.x) <= 8 && p.y.abs_diff(at.y) <= 8;
    assert!(!near(before), "setup: the cat starts away from {at:?}");
    session.floor_mut().grip(&Gesture::Lift {
        figure: Figure::Pet(cat.kind),
        at,
    });
    session.floor_mut().grip(&Gesture::Drop(at));
    let landed = pet_at(&mut session, t0 + Duration::from_millis(100));
    assert!(near(landed), "it lands at the drop {at:?}: {landed:?}");
}

/// A lifted pet hangs where the pointer is; set down, it rests on the floor
/// there.
#[test]
fn a_lifted_pet_rests_where_it_is_set_down() {
    use crate::interact::{Figure, Gesture};
    use crate::layout::Point;
    let scene = make_scene(1, 4);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let cat = crate::pet::Pet {
        kind: crate::pet::PetKind::Cat,
        name: "Mochi".into(),
    };
    let mut session = FloorSession::new(Arc::new(crate::pack::test_office()));
    let viewport = Viewport::full(160, 96);
    let pet_at = |session: &mut FloorSession, now| {
        let stepped = session
            .step(
                FloorInputs {
                    scene: &scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs {
                        pet: Some(&cat),
                        petting: None,
                    },
                },
                viewport,
            )
            .expect("lays out");
        stepped.frame.pet.expect("the cat is drawn").pos
    };
    let before = pet_at(&mut session, t0);
    let at = Point { x: 60, y: 60 };
    session.floor_mut().grip(&Gesture::Lift {
        figure: Figure::Pet(crate::pet::PetKind::Cat),
        at,
    });
    let held = pet_at(&mut session, t0 + Duration::from_millis(100));
    assert_ne!(held, before, "it left where it was");
    session.floor_mut().grip(&Gesture::Drop(at));
    let set_down = pet_at(&mut session, t0 + Duration::from_millis(200));
    let later = pet_at(&mut session, t0 + Duration::from_millis(1_200));
    assert_eq!(set_down, later, "it rests where it was set down");
    assert!(
        set_down.x.abs_diff(held.x) <= 8 && set_down.y.abs_diff(held.y) <= 8,
        "on the floor near the drop: {set_down:?} vs held {held:?}"
    );
    let unseen = Duration::from_millis(2 * crate::pose::STALE_RESUME_GAP_BASE_MS);
    let back = pet_at(&mut session, t0 + Duration::from_millis(1_200) + unseen);
    assert_eq!(back, later, "and a while undrawn leaves it there");
}

/// The App's office on a phone, `top_px` of its device pixels under the
/// chrome: a top deeper than the wall's share of the canvas moves the floor,
/// while the canvas, and with it the walkable mask, keeps its size.
fn phone_office(top_px: u16) -> Viewport {
    use crate::layout::{Insets, Size};
    let density = crate::pack::test_office().max_density_variant();
    let insets = Insets {
        top: top_px,
        bottom: 258,
        ..Insets::default()
    };
    let per_point = std::num::NonZeroU16::new(3).expect("nonzero");
    Viewport::fitted(Size { w: 1206, h: 2622 }, insets, density, per_point)
        .expect("fits")
        .viewport
}

/// Each figure `session` draws of `scene` at `now` on `viewport` moving at
/// `motion`, `pet` the floor's.
fn figures_on(
    session: &mut FloorSession,
    scene: &SceneState,
    viewport: Viewport,
    motion: Motion,
    pet: Option<&Pet>,
    now: SystemTime,
) -> Vec<(crate::hit::HoverTarget, crate::layout::Bounds)> {
    session.render(
        crate::look::Look::HALF_BLOCKS,
        crate::look::RenderInputs {
            world: FloorInputs {
                scene,
                now,
                conditions: Conditions::default().with_motion(motion),
                pets: PetInputs { pet, petting: None },
            },
            theme: crate::theme::theme_by_name("normal").expect("theme"),
            viewport,
            gateway: crate::tally::office_gateway(scene),
            debug_walkable: false,
            dim: crate::look::Dim::NONE,
        },
    );
    let picture = session.picture().expect("lays out");
    picture
        .hits
        .figures()
        .map(|(who, at)| (who.clone(), at))
        .collect()
}

/// A refit that moves the floor re-seats the pet and the gateway's mascot
/// where a floor fitted there directly seats them: in one jump or in steps,
/// down or up. Under Still, which starts no roam to carry them off a seat
/// left on the last layout.
#[test]
fn a_refit_that_moves_the_floor_re_seats_its_creatures_where_a_direct_fit_does() {
    use crate::hit::HoverTarget;
    let pack = Arc::new(crate::pack::test_office());
    let cat = Pet {
        kind: crate::pet::PetKind::Cat,
        name: "Mochi".into(),
    };
    let mut scene = make_scene(3, 8);
    let gateway = crate::creatures::openclaw_key("18789");
    scene.insert_daemon(
        gateway.source(),
        gateway.instance().clone(),
        pixtuoid_core::state::DaemonPresence {
            liveness: pixtuoid_core::state::DaemonLiveness::UP,
            active_sessions: 0,
            last_seen: SystemTime::UNIX_EPOCH,
            entered_at: SystemTime::UNIX_EPOCH,
            in_flight_turns: Default::default(),
            current_pid: Some(1),
        },
    );
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let creatures = |session: &mut FloorSession, top_px: u16, now| {
        let mut drawn = figures_on(
            session,
            &scene,
            phone_office(top_px),
            Motion::Still,
            Some(&cat),
            now,
        );
        drawn.retain(|(who, _)| matches!(who, HoverTarget::Pet(_) | HoverTarget::Mascot(_)));
        drawn
    };
    let direct = |top_px, now| creatures(&mut FloorSession::new(Arc::clone(&pack)), top_px, now);
    let (deep, shallow) = (direct(474, t0), direct(348, t0));
    assert_eq!(deep.len(), 2, "setup: the pet and the mascot: {deep:?}");
    // One pet and one mascot, so the kind of target names the creature.
    let kind = std::mem::discriminant::<HoverTarget>;
    for (who, at) in &deep {
        assert!(
            (shallow.iter()).any(|(w, other)| kind(w) == kind(who) && other != at),
            "setup: the refit moves {who:?}'s seat"
        );
    }
    let refits: [&[u16]; 3] = [&[474, 348], &[474, 427, 395, 363, 348], &[348, 474]];
    let stale: Vec<_> = (refits.iter())
        .filter_map(|tops| {
            let mut session = FloorSession::new(Arc::clone(&pack));
            let mut now = t0;
            for &top in *tops {
                for _ in 0..3 {
                    creatures(&mut session, top, now);
                    now += FRAME;
                }
            }
            let last = tops[tops.len() - 1];
            let (refit, fresh) = (creatures(&mut session, last, now), direct(last, now));
            (refit != fresh).then_some((tops, refit, fresh))
        })
        .collect();
    assert!(
        stale.is_empty(),
        "refit through px, then fitted directly: {stale:#?}"
    );
}

/// A refit mid-walk re-arms every walk on the new layout as a floor fitted
/// there directly arms it, keeping no point of the last: one walking in from
/// the elevator, one walking out to it, one out on an errand and one walking
/// home from where a pointer set it down each stand where a direct fit draws
/// them.
#[test]
fn a_refit_mid_walk_draws_every_walker_where_a_direct_fit_does() {
    use crate::hit::HoverTarget;
    use crate::walk::WanderPhase;
    let pack = Arc::new(crate::pack::test_office());
    let (deep, shallow) = (700, 348);
    let people = |session: &mut FloorSession, scene: &SceneState, top_px, now| {
        let mut drawn = figures_on(
            session,
            scene,
            phone_office(top_px),
            Motion::Full,
            None,
            now,
        );
        drawn.retain(|(who, _)| matches!(who, HoverTarget::Agent(_)));
        drawn
    };
    let direct = |scene: &SceneState, top_px, now| {
        people(
            &mut FloorSession::new(Arc::clone(&pack)),
            scene,
            top_px,
            now,
        )
    };
    // `session`, drawn on `deep` up to `at`, then on `shallow` for a few
    // frames: what it draws, and what a direct fit draws.
    let refit = |mut session: FloorSession, scene: &SceneState, at: SystemTime| {
        let mut now = at;
        for _ in 0..3 {
            people(&mut session, scene, shallow, now);
            now += FRAME;
        }
        let drawn = people(&mut session, scene, shallow, now);
        (drawn, direct(scene, shallow, now))
    };

    let t_refit = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let set_off = t_refit - Duration::from_secs(1);
    let mut doors = make_scene(2, 8);
    let mut slots = doors.agents.values_mut();
    let entering = slots.next().expect("two agents");
    (entering.created_at, entering.arrived_at) = (set_off, Some(set_off));
    entering.state_started_at = set_off;
    let leaving = slots.next().expect("two agents");
    leaving.created_at = t_refit - Duration::from_secs(3_600);
    leaving.arrived_at = Some(leaving.created_at);
    leaving.exiting_at = Some(set_off);
    let mut session = FloorSession::new(Arc::clone(&pack));
    let mut now = set_off;
    while now < t_refit {
        people(&mut session, &doors, deep, now);
        now += FRAME;
    }
    let (deep_fit, shallow_fit) = (direct(&doors, deep, now), direct(&doors, shallow, now));
    assert!(
        deep_fit.len() == 2 && deep_fit.iter().all(|w| !shallow_fit.contains(w)),
        "setup: the refit moves both walkers: {deep_fit:?} vs {shallow_fit:?}"
    );
    let (drawn, fresh) = refit(session, &doors, now);
    assert_eq!(drawn, fresh, "through the door");

    let mut idle = make_scene(4, 8);
    for slot in idle.agents.values_mut() {
        slot.created_at = t_refit - Duration::from_secs(3_600);
        slot.arrived_at = Some(slot.created_at);
        slot.state_started_at = slot.created_at;
    }
    let mut session = FloorSession::new(Arc::clone(&pack));
    let mut now = t_refit;
    let out = |session: &FloorSession| {
        (session.floor().ctx.walks.values())
            .any(|w| matches!(w.wander.phase, WanderPhase::WalkingOut(_)))
    };
    while !out(&session) {
        assert!(
            now < t_refit + Duration::from_secs(600),
            "setup: no one sets off"
        );
        people(&mut session, &idle, deep, now);
        now += FRAME;
    }
    for _ in 0..10 {
        people(&mut session, &idle, deep, now);
        now += FRAME;
    }
    assert!(out(&session), "setup: still out when the refit lands");
    let (drawn, fresh) = refit(session, &idle, now);
    assert_eq!(drawn, fresh, "out on an errand");

    let mut typing = make_scene(1, 8);
    let typist = typing.agents.values_mut().next().expect("one agent");
    typist.created_at = t_refit - Duration::from_secs(3_600);
    (typist.arrived_at, typist.state_started_at) = (Some(typist.created_at), typist.created_at);
    typist.state = ActivityState::Running { item: None };
    let id = typist.agent_id;
    let mut session = FloorSession::new(Arc::clone(&pack));
    let mut now = t_refit;
    people(&mut session, &typing, deep, now);
    let far = crate::layout::SceneLayout::compute(phone_office(deep), None, floor_seed(0))
        .expect("lays out")
        .door_threshold;
    let figure = crate::interact::Figure::Agent(id);
    let floor = session.floor_mut();
    floor.grip(&crate::interact::Gesture::Lift { figure, at: far });
    floor.grip(&crate::interact::Gesture::Drop(far));
    for _ in 0..10 {
        now += FRAME;
        people(&mut session, &typing, deep, now);
    }
    assert!(
        matches!(
            session.floor().ctx.walks[&id].lifted,
            Some(crate::walk::Lifted::Home(_))
        ),
        "setup: walking home when the refit lands"
    );
    let (drawn, fresh) = refit(session, &typing, now + FRAME);
    assert_eq!(
        drawn, fresh,
        "walking home from where a pointer set it down"
    );
}

/// The frames an office of `scene` shows in `look` with its wall board hung or
/// not: its floor, then, where it has a second, midway down a slide to it and
/// landed there.
fn office_frames(
    scene: &SceneState,
    look: crate::look::Look,
    hung: bool,
) -> Vec<(&'static str, crate::sprite::RgbBuffer)> {
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    crate::layout::roster::BOARD_HUNG.set(hung);
    let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
    let shot = |office: &mut OfficeSession, now| {
        let _ = office.render(
            look,
            crate::look::RenderInputs {
                world: FloorInputs {
                    scene,
                    now,
                    conditions: Conditions::default(),
                    pets: PetInputs::default(),
                },
                theme,
                viewport: Viewport::full(160, 96),
                gateway: None,
                debug_walkable: false,
                dim: crate::look::Dim::NONE,
            },
            &[],
            theme.surface.bg_fallback,
        );
        office.picture().expect("drawn").pixels().clone()
    };
    let mut frames = vec![("floor", shot(&mut office, t0))];
    if office.n_floors() > 1 {
        assert!(office.navigate(1, t0));
        let half = Duration::from_millis(TRANSITION_DURATION_MS / 2);
        frames.push(("slide", shot(&mut office, t0 + half)));
        frames.push(("upstairs", shot(&mut office, t0 + half + half)));
    }
    crate::layout::roster::BOARD_HUNG.set(true);
    frames
}

/// A frame hiding its world text draws nothing that only carries it: in
/// either look, on a floor showing, on a slide and upstairs, it is the frame
/// of the same office with no wall board hung, and off a slide it is the
/// frame whose host sets the text, which bakes none, the floor indicator's
/// plate included. A frame showing its text, baked or by its host, hangs the
/// board.
#[test]
fn a_frame_hiding_its_text_shows_the_room_with_no_board() {
    use crate::look::{Look, WorldText};
    type Frames = Vec<(&'static str, crate::sprite::RgbBuffer)>;
    let pairs = |a: &Frames, b: &Frames| -> Vec<(&'static str, bool)> {
        (a.iter().zip(b))
            .map(|((at, a), (_, b))| (*at, a.as_slice() == b.as_slice()))
            .collect()
    };
    let scale =
        crate::render_scale::RenderScale::from(crate::pack::test_office().max_density_variant());
    let looks = [
        |scale, text| Look::Classic { scale, text },
        |scale, text| Look::Cutaway { scale, text },
    ];
    // One floor, then two: its floor, the slide and upstairs.
    for (scene, frames) in [(make_scene(3, 8), 1), (make_scene(3, 2), 3)] {
        for look in looks {
            let hidden = office_frames(&scene, look(scale, WorldText::Hidden), true);
            assert_eq!(hidden.len(), frames);
            let no_board = office_frames(&scene, look(scale, WorldText::Hidden), false);
            let same = pairs(&hidden, &no_board);
            assert!(
                same.iter().all(|&(_, same)| same),
                "{:?}: the board hangs: {same:?}",
                look(scale, WorldText::Hidden)
            );
            let host = office_frames(&scene, look(scale, WorldText::HALF_BLOCKS), false);
            for (at, same) in pairs(&hidden, &host) {
                assert!(same || at == "slide", "{at}: text drawn");
            }
            for text in [WorldText::Baked, WorldText::HALF_BLOCKS] {
                let hung = office_frames(&scene, look(scale, text), true);
                let bare = office_frames(&scene, look(scale, text), false);
                for (at, same) in pairs(&hung, &bare) {
                    assert!(!same, "{:?} {at}: no board hangs", look(scale, text));
                }
            }
        }
    }
}

/// Hiding the world text only paints: the walkable mask, the seats and where
/// each figure stands are the same whoever sets the text, frame by frame.
#[test]
fn who_sets_the_world_text_moves_nothing() {
    use crate::look::{Look, WorldText};
    let theme = crate::theme::theme_by_name("normal").expect("normal theme exists");
    let scene = make_scene(4, 8);
    let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let scale =
        crate::render_scale::RenderScale::from(crate::pack::test_office().max_density_variant());
    let looks = [
        |scale, text| Look::Classic { scale, text },
        |scale, text| Look::Cutaway { scale, text },
    ];
    for look in looks {
        let [baked, host, hidden] = [WorldText::Baked, WorldText::HALF_BLOCKS, WorldText::Hidden]
            .map(|text| {
                let mut office = OfficeSession::new(Arc::new(crate::pack::test_office()));
                (0..40u64)
                    .map(|step| {
                        let _ = office.render(
                            look(scale, text),
                            crate::look::RenderInputs {
                                world: FloorInputs {
                                    scene: &scene,
                                    now: t0 + Duration::from_millis(step * 250),
                                    conditions: Conditions::default(),
                                    pets: PetInputs::default(),
                                },
                                theme,
                                viewport: Viewport::full(160, 96),
                                gateway: None,
                                debug_walkable: false,
                                dim: crate::look::Dim::NONE,
                            },
                            &[],
                            theme.surface.bg_fallback,
                        );
                        let picture = office.picture().expect("drawn");
                        let hits = picture.hits().expect("a floor");
                        let figures: Vec<_> = (hits.figures())
                            .map(|(target, at)| (target.clone(), at))
                            .collect();
                        let layout = hits.layout();
                        (layout.walkable.clone(), layout.home_desks.clone(), figures)
                    })
                    .collect::<Vec<_>>()
            });
        assert!(!baked[0].2.is_empty(), "premise: figures stand");
        assert!(host == baked, "{:?}", look(scale, WorldText::HALF_BLOCKS));
        assert!(hidden == baked, "{:?}", look(scale, WorldText::Hidden));
    }
}
