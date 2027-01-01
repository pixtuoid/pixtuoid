#![allow(
    dead_code,
    reason = "every test crate includes `common` whole, and none uses every helper"
)]

/// Binds `$name` to a `DrawCtx::offscreen` of `$scene`'s ground floor under
/// `$conditions`; a macro so the stores it borrows live in the caller's scope.
/// `$pack` is the `Arc<OfficeArt>` its floor draws with.
#[macro_export]
macro_rules! make_draw_ctx {
    ($name:ident, $scene:expr, $pack:expr, $now:expr, $conditions:expr) => {
        let mut _floor = pixtuoid_scene::floor::PerFloor::new(std::sync::Arc::clone($pack));
        let mut _office = pixtuoid_scene::floor::PerOffice::new();
        let mut $name = pixtuoid::dev::DrawCtx::offscreen(
            &mut _floor,
            _office.stores(),
            &pixtuoid_scene::theme::NORMAL,
            $scene,
            0,
            $now,
            $conditions,
        );
    };
}

pub(crate) fn fixture_scene(now: std::time::SystemTime) -> pixtuoid_core::SceneState {
    use pixtuoid_core::state::{ActivityState, CalledTool, ToolUse};
    use pixtuoid_core::{AgentId, AgentSlot, FloorDesk};
    use std::sync::Arc;

    let mut s = pixtuoid_core::SceneState::uniform(12);
    let age_offset = std::time::Duration::from_secs(60);
    let cases: &[(&str, ActivityState)] = &[
        (
            "agent-a",
            ActivityState::Running {
                item: Some(ToolUse {
                    tool_use_id: Some("tu_a".into()),
                    tool: CalledTool::Detail("Write".into()),
                }),
            },
        ),
        ("agent-b", ActivityState::Idle),
        (
            "agent-c",
            ActivityState::RequiresAction {
                reason: Some("perm?".into()),
            },
        ),
        ("agent-d", ActivityState::Idle),
    ];
    for (i, (key, state)) in cases.iter().enumerate() {
        let id = AgentId::from_transcript_path(&format!("/demo/{key}.jsonl"));
        let created_at = now - age_offset;
        s.agents.insert(
            id,
            AgentSlot {
                agent_id: id,
                source: Arc::from("claude-code"),
                session_id: Arc::from(format!("session-{i}").as_str()),
                cwd: Arc::from(std::path::PathBuf::from("/demo").as_path()),
                label: (*key).into(),
                state: state.clone(),
                state_started_at: now,
                last_event_at: now,
                created_at,
                arrived_at: Some(created_at),
                exiting_at: None,

                desk: Some(FloorDesk::new(0, i)),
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
            },
        );
    }
    s
}

pub(crate) fn render_hash(
    scene: &pixtuoid_core::SceneState,
    now: std::time::SystemTime,
    theme: &'static pixtuoid_scene::theme::Theme,
    conditions: pixtuoid_scene::floor::Conditions,
) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(96, 36)).unwrap();
    let pack = std::sync::Arc::new(pixtuoid_scene::pack::load_bundled_pack().unwrap());
    make_draw_ctx!(draw_ctx, scene, &pack, now, conditions);
    draw_ctx.theme = theme;
    pixtuoid::dev::draw_scene(&mut term, &mut draw_ctx).unwrap();

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for px in draw_ctx.floor.raster.pixels().expect("a frame").as_slice() {
        px.r.hash(&mut hasher);
        px.g.hash(&mut hasher);
        px.b.hash(&mut hasher);
    }
    hasher.finish()
}

/// `pixtuoid args` with its env cleared to `home`, so nothing reads the
/// developer's real config or CLI dirs, nor asks their live office anything: the
/// default hook endpoint is keyed by uid, not `HOME`. PATH is replaced with a minimal one so
/// the spawn works, and `LLVM_PROFILE_FILE` survives: `just coverage` sets it so
/// an instrumented child writes its profile where the run collects it rather
/// than into the crate dir.
///
/// A fake of each plugin host's CLI leads PATH, since connecting one runs its
/// `plugin` commands. A connect gets a stand-in shim, since `-p pixtuoid` alone builds
/// none for it to locate.
#[cfg(unix)]
pub(crate) fn isolated(args: &[&str], home: &std::path::Path) -> std::process::Command {
    use std::os::unix::fs::PermissionsExt;
    let bin = home.join(".fake-bin");
    std::fs::create_dir_all(&bin).expect("fake bin dir");
    for cli in ["claude", "codex", "reasonix"] {
        let fake = bin.join(cli);
        std::fs::write(
            &fake,
            "#!/bin/sh\ncase \"$*\" in *--json) echo '[]' ;; esac\n",
        )
        .expect("fake host CLI");
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_pixtuoid"));
    cmd.args(args)
        .env_clear()
        .env("HOME", home)
        .env(
            pixtuoid_core::source::hook::SOCKET_ENV,
            home.join("hook.sock"),
        )
        .env("PIXTUOID_HOOK", "/usr/bin/true")
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()));
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        cmd.env("LLVM_PROFILE_FILE", profile);
    }
    cmd
}
