use super::*;
use crate::install::target::{
    ANTIGRAVITY, CLAUDE, CODEX, HERMES, MergeOutcome, OPENCLAW, Pickup, Primary, REASONIX, Target,
};

/// Claude's owned hooks file without its plugin registration or presence probe,
/// for the tests of the primary-write path itself.
const CLAUDE_FILE: Target = Target {
    pickup: Pickup::NextStart,
    presence_probe: || false,
    ..CLAUDE
};

// A fn-pointer `default_config_path` can't capture a TempDir, so FAKE2/FAKE_DIR
// use a fixed temp path; the PID suffix keeps concurrent runs from racing on it.
fn fake2_config_path() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("pixtuoid-test-fake2-{}.toml", std::process::id()))
}

fn fake_dir_config_path() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("pixtuoid-test-fake-dir-{}", std::process::id()))
}

// FAKE2's merge_uninstall reports `changed` iff the content is non-empty, so
// has_hooks can be driven through both arms by controlling the on-disk content.
static FAKE2: Target = Target {
    name: "fake2",
    core_source: "fake2",
    default_config_path: || Ok(fake2_config_path()),
    hook_command: |_, _| Ok("x".into()),
    primary: Primary::Config {
        merge_install: |c, _| {
            Ok(MergeOutcome {
                content: c.to_string(),
                changed: false,
            })
        },
        merge_uninstall: |c| {
            Ok(MergeOutcome {
                content: c.to_string(),
                changed: !c.trim().is_empty(),
            })
        },
        verify_schema: |_| crate::install::verify::SchemaParse::broken("test fake"),
        beside: None,
        no_owned_route: "",
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    presence_probe: || false,
    own_step: None,
    pickup: Pickup::NextStart,
    registers: Vec::new,
};

// FAKE_DIR's config path is created as a DIRECTORY, so read_config errors.
static FAKE_DIR: Target = Target {
    name: "fakedir",
    core_source: "fakedir",
    default_config_path: || Ok(fake_dir_config_path()),
    hook_command: |_, _| Ok("x".into()),
    primary: Primary::Config {
        merge_install: |c, _| {
            Ok(MergeOutcome {
                content: c.to_string(),
                changed: false,
            })
        },
        merge_uninstall: |c| {
            Ok(MergeOutcome {
                content: c.to_string(),
                changed: false,
            })
        },
        verify_schema: |_| crate::install::verify::SchemaParse::broken("test fake"),
        beside: None,
        no_owned_route: "",
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    presence_probe: || false,
    own_step: None,
    pickup: Pickup::NextStart,
    registers: Vec::new,
};

// FAKE_NO_HOME's default_config_path Errs — the no-home-dir arm.
static FAKE_NO_HOME: Target = Target {
    name: "fakenohome",
    core_source: "fakenohome",
    default_config_path: || Err(anyhow::anyhow!("no home dir")),
    hook_command: |_, _| Ok("x".into()),
    primary: Primary::Config {
        merge_install: |c, _| {
            Ok(MergeOutcome {
                content: c.to_string(),
                changed: false,
            })
        },
        merge_uninstall: |c| {
            Ok(MergeOutcome {
                content: c.to_string(),
                changed: false,
            })
        },
        verify_schema: |_| crate::install::verify::SchemaParse::broken("test fake"),
        beside: None,
        no_owned_route: "",
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    presence_probe: || false,
    own_step: None,
    pickup: Pickup::NextStart,
    registers: Vec::new,
};

/// The files a target owns beside its config, `None` for every other target.
fn beside_of(t: &Target) -> Option<target::RenderBeside> {
    match t.primary {
        Primary::Config { beside, .. } => beside,
        Primary::Owned { .. } => None,
    }
}

/// [`verify_target`] over the primary at `cfg`, which the gate must find installed.
fn verify_installed(t: &'static Target, cfg: &std::path::Path) -> verify::SchemaVerifyResult {
    let primary = installed_primary(t, Some(cfg.to_path_buf()))
        .unwrap_or_else(|| panic!("{}: {} reads uninstalled", t.name, cfg.display()));
    verify_target(t, &primary)
}

/// `/x/hook` is DRIVE-RELATIVE on Windows, where the absolutization rewrites it.
fn abs_fixture(unix: &str, windows: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(windows)
    } else {
        PathBuf::from(unix)
    }
}

#[test]
fn resolve_hook_binary_env_override_wins() {
    let p = abs_fixture("/x/hook", r"C:\x\hook");
    let logged = crate::test_capture::capture(|| {
        let got = resolve_hook_binary_from(CLAUDE_FILE.binary_strategy, Some(p.clone()), || {
            panic!("locate must not be called when PIXTUOID_HOOK is set")
        });
        assert_eq!(got.unwrap(), (p, true));
    });
    // Nothing is at `p`, and the next launch may re-point the hook before anything is.
    assert!(logged.contains("connect again once it does"), "{logged}");
}

#[cfg(unix)]
#[test]
fn resolve_hook_binary_claude_falls_back_to_bare_name_when_unresolvable() {
    // Routed through the injected seam (env_hook: None) so an ambient
    // PIXTUOID_HOOK on the dev machine can't short-circuit the staged failure.
    let got = resolve_hook_binary_from(CLAUDE_FILE.binary_strategy, None, || {
        Err(anyhow::anyhow!("could not locate"))
    });
    assert_eq!(got.unwrap(), (PathBuf::from("pixtuoid-hook"), false));
}

// The bare-name fallback is a unix-only contract: the Windows exec form embeds
// the absolute path, so an unresolvable binary is fatal there.
#[cfg(windows)]
#[test]
fn resolve_hook_binary_claude_errors_when_unresolvable_on_windows() {
    let got = resolve_hook_binary_from(CLAUDE_FILE.binary_strategy, None, || {
        Err(anyhow::anyhow!("could not locate"))
    });
    assert!(got.is_err(), "exec form requires a real resolved .exe");
}

#[test]
fn resolve_hook_binary_codex_errors_when_unresolvable() {
    let got = resolve_hook_binary_from(CODEX.binary_strategy, None, || {
        Err(anyhow::anyhow!("could not locate"))
    });
    assert!(got.is_err());
}

#[test]
fn resolve_hook_binary_absolutizes_a_relative_env_override() {
    // An embedded relative path would resolve against the CLI's cwd at hook time
    // and silently never fire from other dirs.
    let (got, explicit) = resolve_hook_binary_from(
        CODEX.binary_strategy,
        Some(PathBuf::from("target/debug/pixtuoid-hook")),
        || unreachable!("the env override must win over locate"),
    )
    .unwrap();
    assert!(
        got.is_absolute(),
        "expected absolutized env path, got {got:?}"
    );
    assert!(got.ends_with("target/debug/pixtuoid-hook"));
    assert!(explicit);
}

#[test]
fn resolve_hook_binary_no_overrides_uses_locate() {
    let located = abs_fixture("/located/hook", r"C:\located\hook");
    let expect = located.clone();
    let got = resolve_hook_binary_from(CLAUDE_FILE.binary_strategy, None, || Ok(located));
    assert_eq!(got.unwrap(), (expect, false));
}

#[test]
fn empty_env_override_counts_as_unset_at_the_live_read() {
    // path_env is the live seam install_target reads PIXTUOID_HOOK
    // through: empty/whitespace must read as unset, or "" becomes the command.
    let read = |v| {
        temp_env::with_var("PIXTUOID_HOOK", Some(v), || {
            pixtuoid_core::platform::path_env("PIXTUOID_HOOK")
        })
    };
    assert_eq!(read(""), None);
    assert_eq!(read("   "), None);
    assert_eq!(read("/real/hook"), Some("/real/hook".into()));
}

#[test]
fn is_drive_relative_only_matches_prefix_without_root() {
    use std::path::Path;
    #[cfg(windows)]
    {
        assert!(is_drive_relative(Path::new(r"C:rel\hook.exe")));
        assert!(!is_drive_relative(Path::new(r"C:\abs\hook.exe")));
        assert!(!is_drive_relative(Path::new(r"rel\hook.exe")));
        // Rooted-no-prefix (`\x\hook`) IS handled by join (it keeps the cwd's
        // drive), so it must not trip the hard error.
        assert!(!is_drive_relative(Path::new(r"\rooted\hook.exe")));
    }
    // Unix has no path prefixes — `C:foo` is an ordinary relative path there.
    #[cfg(unix)]
    assert!(!is_drive_relative(Path::new("C:foo.exe")));
}

// For drive-relative `C:foo.exe` (prefix, no root) is_relative() is true but
// `cwd.join` no-ops, so the "absolutized" embed would still resolve against a
// per-drive cwd at hook time — hence the hard error.
#[cfg(windows)]
#[test]
fn resolve_hook_binary_rejects_a_drive_relative_env_override() {
    let override_path = PathBuf::from("C:rel\x1b[2J\u{202E}\\hook.exe");
    let err = resolve_hook_binary_from(CODEX.binary_strategy, Some(override_path), || {
        unreachable!("the env override must win")
    })
    .unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("PIXTUOID_HOOK")
            && msg.contains("drive-relative")
            && msg.contains("absolute path"),
        "the error must name the seam that supplied the bad path: {msg}"
    );
    assert!(
        !msg.chars()
            .any(pixtuoid_core::source::decoder::is_terminal_unsafe),
        "{msg:?}"
    );
}

#[cfg(windows)]
#[test]
fn resolve_hook_binary_refuses_the_quotes_cmds_set_keeps() {
    for t in [&CODEX, &CLAUDE_FILE] {
        let quoted = PathBuf::from(r#""C:\Jane Doe\pixtuoid-hook.exe""#);
        let refused = resolve_hook_binary_from(t.binary_strategy, Some(quoted), || {
            unreachable!("the env override must win")
        });
        let msg = format!("{:#}", refused.unwrap_err());
        assert!(
            msg.contains("PIXTUOID_HOOK") && msg.contains(r#"contains '"'"#),
            "{msg}"
        );
    }
}

#[test]
fn has_hooks_unreadable_config_is_true() {
    let dir = fake_dir_config_path();
    let _ = std::fs::remove_file(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    assert!(has_hooks(&FAKE_DIR, None));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A disconnect from before opencode 2 support left a stub opencode 2 lists as
/// a failed plugin; launch rewrites it, and only it, while `has_hooks` keeps
/// reading it disconnected.
#[test]
fn a_retired_stub_is_rewritten_and_stays_disconnected() {
    let t = &crate::install::target::OPENCODE;
    let Primary::Owned {
        retired: Some(was),
        removed,
        ..
    } = t.primary
    else {
        panic!("opencode declares its retired stub");
    };
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("plugins").join("pixtuoid.ts");

    assert!(!heal_retired_stub(t, Some(cfg.clone())).unwrap());
    assert!(
        !cfg.parent().unwrap().exists(),
        "no dir or lock is created beside a CLI the user may not have"
    );

    std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
    std::fs::write(&cfg, was).unwrap();
    assert!(!has_hooks(t, Some(cfg.clone())));
    assert!(heal_retired_stub(t, Some(cfg.clone())).unwrap());
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), removed().unwrap());
    assert!(!has_hooks(t, Some(cfg.clone())));
    assert!(!heal_retired_stub(t, Some(cfg.clone())).unwrap());

    let foreign = "export default { id: \"mine\", setup() {} }\n";
    std::fs::write(&cfg, foreign).unwrap();
    assert!(!heal_retired_stub(t, Some(cfg.clone())).unwrap());
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), foreign);
}

#[test]
fn has_hooks_changed_vs_unchanged_arms() {
    let path = fake2_config_path();
    std::fs::write(&path, "model = \"x\"\n").unwrap();
    assert!(has_hooks(&FAKE2, None));
    std::fs::write(&path, "   \n").unwrap();
    assert!(!has_hooks(&FAKE2, None));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn has_hooks_is_false_without_a_resolvable_config_path() {
    assert!(
        !has_hooks(&FAKE_NO_HOME, None),
        "no resolvable config path → no hooks"
    );
}

#[test]
fn install_target_claude_writes_the_hook_command() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("settings.json");
    std::fs::write(&cfg, "{}\n").unwrap();

    install_target_from(
        &CLAUDE_FILE,
        Some(cfg.clone()),
        Some(PathBuf::from("/fake/pixtuoid-hook")),
    )
    .unwrap();

    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    assert!(
        v["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .is_some_and(|c| c.contains("pixtuoid-hook"))
    );

    install_target_from(
        &CLAUDE_FILE,
        Some(cfg.clone()),
        Some(PathBuf::from("/fake/pixtuoid-hook")),
    )
    .unwrap();
}

#[test]
fn install_target_fails_fast_while_the_config_lock_is_held() {
    // Lock BEFORE read: even the up-to-date no-op path, which never reaches the
    // write, can't safely read/decide mid-flight of another writer.
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("settings.json");
    install_target_from(
        &CLAUDE_FILE,
        Some(cfg.clone()),
        Some(PathBuf::from("/fake/pixtuoid-hook")),
    )
    .unwrap();

    let _guard = io::lock_config(&cfg).unwrap();
    let err = install_target_from(
        &CLAUDE_FILE,
        Some(cfg.clone()),
        Some(PathBuf::from("/fake/pixtuoid-hook")),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("another pixtuoid is changing"),
        "got: {err:#}"
    );
}

#[test]
fn uninstall_target_fails_fast_while_the_config_lock_is_held() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("settings.json");
    install_target_from(
        &CLAUDE_FILE,
        Some(cfg.clone()),
        Some(PathBuf::from("/fake/pixtuoid-hook")),
    )
    .unwrap();

    let _guard = io::lock_config(&cfg).unwrap();
    let err = uninstall_target(&CLAUDE_FILE, Some(cfg.clone())).unwrap_err();
    assert!(
        err.to_string().contains("another pixtuoid is changing"),
        "got: {err:#}"
    );
}

#[test]
fn install_target_reports_installed_then_up_to_date() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("settings.json");
    std::fs::write(&cfg, "{}\n").unwrap();

    let r = install_target_from(
        &CLAUDE_FILE,
        Some(cfg.clone()),
        Some(PathBuf::from("/fake/pixtuoid-hook")),
    )
    .unwrap();
    assert!(matches!(r.outcome, InstallOutcome::Installed));

    let r2 = install_target_from(
        &CLAUDE_FILE,
        Some(cfg.clone()),
        Some(PathBuf::from("/fake/pixtuoid-hook")),
    )
    .unwrap();
    assert!(matches!(r2.outcome, InstallOutcome::AlreadyUpToDate));
    // A semantic no-op never rewrites a merged config: a hand-formatted file keeps
    // its bytes. An owned primary is ours whole, so the property is a merge's.
    let merged = tmp.path().join("openclaw.json");
    let openclaw = || {
        install_target_from(
            &OPENCLAW,
            Some(merged.clone()),
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap()
    };
    with_owned_homes(|| {
        openclaw();
        let formatted = std::fs::read_to_string(&merged)
            .unwrap()
            .replace("\n", "\n\n");
        std::fs::write(&merged, &formatted).unwrap();
        openclaw();
        assert_eq!(std::fs::read_to_string(&merged).unwrap(), formatted);
    });
}

#[test]
fn install_target_explicit_hook_suppresses_path_warning() {
    // An explicit PIXTUOID_HOOK embeds the absolute path, so PATH resolution never
    // happens and the expectation is deterministic — unlike the no-hook case.
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("settings.json");
    let r = install_target_from(
        &CLAUDE_FILE,
        Some(cfg),
        Some(PathBuf::from("/fake/pixtuoid-hook")),
    )
    .unwrap();
    assert!(!r.path_warning);
}

#[test]
fn uninstall_target_reports_removed_then_nothing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    std::fs::write(&cfg, "model = \"x\"\n").unwrap();

    let r = uninstall_target(&FAKE2, Some(cfg.clone())).unwrap();
    assert!(matches!(r.outcome, UninstallOutcome::Removed));

    // An absent config is decided BEFORE locking, so there are no side effects.
    let missing = tmp.path().join("missing").join("settings.json");
    let r2 = uninstall_target(&CLAUDE_FILE, Some(missing.clone())).unwrap();
    assert!(matches!(r2.outcome, UninstallOutcome::NothingToRemove));
    assert!(
        !missing.parent().unwrap().exists(),
        "a no-op uninstall leaves no dirs"
    );
}

#[test]
fn install_target_round_trips_every_registered_target() {
    // OpenClaw's plugin dir resolves from openclaw_state_dir(), NOT the config
    // override, so a temp home keeps this off the real ~/.openclaw.
    let oc_home = tempfile::TempDir::new().unwrap();
    // Same class: dsh's plugin file resolves from $DSH_HOME.
    let dsh_home = tempfile::TempDir::new().unwrap();
    temp_env::with_vars(
        [
            ("OPENCLAW_STATE_DIR", Some(oc_home.path())),
            ("DSH_HOME", Some(dsh_home.path())),
        ],
        || {
            with_fake_hosts(|_| {
                let mut steps = Vec::new();
                for t in target::TARGETS {
                    let tmp = tempfile::TempDir::new().unwrap();
                    // The path production takes wherever a fake home redirects it:
                    // hermes's CLI removes the plugin only from there.
                    let cfg = (t.default_config_path)()
                        .ok()
                        .filter(|p| p.starts_with(std::env::temp_dir()))
                        .unwrap_or_else(|| plugin_hooks_path(tmp.path()));
                    let hook = || Some(PathBuf::from("/fake/pixtuoid-hook"));

                    let r = install_target_from(t, Some(cfg.clone()), hook()).unwrap();
                    assert!(
                        matches!(r.outcome, InstallOutcome::Installed),
                        "{}: first install must write hooks",
                        t.name
                    );
                    assert!(cfg.exists(), "{}: install wrote a config", t.name);
                    steps.push((t.name, r.step));

                    let r2 = install_target_from(t, Some(cfg.clone()), hook()).unwrap();
                    assert!(
                        matches!(r2.outcome, InstallOutcome::AlreadyUpToDate),
                        "{}: re-install must be a no-op (sentinel idempotency)",
                        t.name
                    );

                    let u = uninstall_target(t, Some(cfg.clone())).unwrap();
                    assert!(
                        matches!(u.outcome, UninstallOutcome::Removed),
                        "{}: uninstall must remove the managed entries",
                        t.name
                    );
                    let u2 = uninstall_target(t, Some(cfg.clone())).unwrap();
                    assert!(
                        matches!(u2.outcome, UninstallOutcome::NothingToRemove),
                        "{}: re-uninstall must find nothing to remove",
                        t.name
                    );
                }
                // A session already running when its CLI connects keeps the hooks it
                // loaded, so a connect names the restart, unless the CLI watches its
                // files, the connect reloads them, or the target names a step of its own.
                let step = |name: &str| {
                    steps
                        .iter()
                        .find(|(n, _)| *n == name)
                        .unwrap_or_else(|| panic!("no {name} target"))
                        .1
                };
                let restart = Some(target::RESTART_STEP);
                assert_eq!(step("codewhale"), restart, "hook-only, loads at start");
                assert_eq!(step("claude"), restart, "a plugin it loads at start");
                assert_eq!(step("kimi"), None, "applies a saved config at once");
                assert_eq!(step("jcode"), None, "re-reads a changed config");
                assert_eq!(step("opencode"), None, "watches its plugin dir");
                assert_eq!(step("antigravity"), None, "re-reads its plugin");
                assert_eq!(step("hermes"), None, "the connect reloads it");
                let codex = step("codex").expect("its trust prompt");
                assert!(codex.contains("Hooks need review"), "{codex}");
                let dsh = step("dsh").expect("its web profile");
                assert!(dsh.contains("except web"), "{dsh}");
                assert_eq!(step("openclaw"), None, "its gateway applies the write");
            });
        },
    );
}

#[test]
fn openclaw_is_present_is_false_before_then_true_after_install() {
    // OPENCLAW_STATE_DIR points at a NON-EXISTENT dir so the probe starts FALSE.
    let oc_home = tempfile::TempDir::new().unwrap();
    let state = oc_home.path().join("ocstate"); // not yet created
    temp_env::with_var("OPENCLAW_STATE_DIR", Some(&state), || {
        assert!(
            !(OPENCLAW.presence_probe)(),
            "OpenClaw must be undetected before install (empty isolated state dir)"
        );

        let exe = std::env::current_exe().unwrap();
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("openclaw.json");
        install_target_from(&OPENCLAW, Some(cfg), Some(exe)).unwrap();

        assert!(
            (OPENCLAW.presence_probe)(),
            "install must create the state dir the presence probe detects \
         (detect⇄install symmetry — else installed-but-invisible)"
        );
    });
}

#[test]
fn uninstall_preserves_the_config_file_even_when_it_merges_to_empty() {
    // CodeWhale installed ALONE: the config holds only our managed entries, so
    // uninstall un-merges to an effectively EMPTY TOML doc — the exact case where a
    // naive "delete if empty" would lose the user's file.
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");

    let r = install_target_from(
        &target::CODEWHALE,
        Some(cfg.clone()),
        Some(PathBuf::from("/fake/pixtuoid-hook")),
    )
    .unwrap();
    assert!(matches!(r.outcome, InstallOutcome::Installed));
    assert!(cfg.exists());

    let u = uninstall_target(&target::CODEWHALE, Some(cfg.clone())).unwrap();
    assert!(
        matches!(u.outcome, UninstallOutcome::Removed),
        "uninstall must have removed the managed entry (the merge produced a change)"
    );
    assert!(
        cfg.exists(),
        "uninstall must PRESERVE the config file (un-merge, never delete)"
    );
    let content = io::read_config(&cfg).unwrap();
    assert!(
        !content.contains(SENTINEL_KEY),
        "the managed hook entry must be un-merged out: {content:?}"
    );
}

#[test]
fn install_on_a_malformed_config_errors_without_rewriting() {
    for (t, malformed) in [
        (&target::CODEWHALE, "this is = = not valid toml [[["),
        (&target::CODEWHALE, "hooks = 1\n"),
        (&target::CODEWHALE, "[hooks]\nhooks = 1\n"),
        (&target::KIMI, "hooks = 1\n"),
        (&target::KIMI, "hooks = [{ command = 'keep' }, 'stray']\n"),
    ] {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("cfg");
        std::fs::write(&cfg, malformed).unwrap();
        let before = std::fs::read_to_string(&cfg).unwrap();

        let err = install_target_from(
            t,
            Some(cfg.clone()),
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap_err();
        // "refusing to overwrite" is what proves the error came from a refusal and
        // not a downstream write failure.
        let msg = format!("{err:#}");
        assert!(
            msg.contains("refusing to overwrite"),
            "{}: the error must come from a refusal, got: {msg}",
            t.name
        );

        assert_eq!(
            std::fs::read_to_string(&cfg).unwrap(),
            before,
            "{}: a malformed config must NOT be rewritten/truncated",
            t.name
        );
    }
}

/// A running gateway applies a config write unless `gateway.reload.mode` is `off`,
/// so only then does a connect that changes it name the restart, as the note
/// doctor shows, even when it replaces the plugin too: a restart loads that.
#[test]
fn an_openclaw_connect_names_the_restart_only_when_its_gateway_never_reloads() {
    let oc_home = tempfile::TempDir::new().unwrap();
    temp_env::with_var("OPENCLAW_STATE_DIR", Some(oc_home.path()), || {
        let exe = std::env::current_exe().unwrap();
        let connect = |config: &str, hook: &std::path::Path| {
            let tmp = tempfile::TempDir::new().unwrap();
            let cfg = tmp.path().join("openclaw.json");
            std::fs::write(&cfg, config).unwrap();
            let step = install_target_from(&OPENCLAW, Some(cfg.clone()), Some(hook.to_path_buf()))
                .unwrap()
                .step;
            (step, verify_installed(&OPENCLAW, &cfg).notes)
        };
        let off = r#"{"gateway":{"reload":{"mode":"off"}}}"#;
        let (step, notes) = connect(off, &exe);
        let step = step.expect("`off` never applies the write to a running gateway");
        assert!(step.contains("openclaw gateway restart"), "{step}");
        assert!(notes.iter().any(|n| n == step), "{step} / {notes:?}");
        assert_eq!(
            connect("{}", &exe).0,
            None,
            "the default reloads the plugin itself"
        );
        assert_eq!(
            connect(off, std::path::Path::new("/b/pixtuoid-hook")).0,
            Some(step),
            "the plugin replaced under `off`"
        );
    });
}

/// A hot reload loads a first install's plugin, never an overwritten one, so a
/// connect that replaces the plugin, as a moved hook binary does, names its
/// reload whether or not the config changed too, as does one that recreates it
/// under a config left as it was.
#[test]
fn an_openclaw_connect_that_replaces_the_plugin_names_its_reload() {
    let oc_home = tempfile::TempDir::new().unwrap();
    temp_env::with_var("OPENCLAW_STATE_DIR", Some(oc_home.path()), || {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("openclaw.json");
        std::fs::write(&cfg, "{}").unwrap();
        let connect = |hook: &str| {
            install_target_from(&OPENCLAW, Some(cfg.clone()), Some(PathBuf::from(hook)))
                .unwrap()
                .step
        };
        let reload = format!("openclaw plugins reload {}", openclaw::PLUGIN_ID);
        assert_eq!(connect("/a/pixtuoid-hook"), None, "a first install");
        let config = std::fs::read_to_string(&cfg).unwrap();
        let step = connect("/b/pixtuoid-hook").expect("the plugin replaced");
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), config);
        assert!(step.contains(&reload), "{step}");
        std::fs::write(&cfg, "{}").unwrap();
        let step = connect("/c/pixtuoid-hook").expect("replaced beside a config write");
        assert!(step.contains(&reload), "{step}");
        assert_eq!(connect("/c/pixtuoid-hook"), None, "nothing changed");
        let plugin_dir = oc_home.path().join("plugins").join(openclaw::PLUGIN_ID);
        std::fs::remove_file(plugin_dir.join("index.js")).unwrap();
        let step = connect("/c/pixtuoid-hook").expect("recreated under an unchanged config");
        assert!(step.contains(&reload), "{step}");
    });
}

#[test]
fn install_on_a_malformed_config_leaves_no_orphan_beside_files() {
    // A present-but-malformed config must bail BEFORE the files beside it are
    // written, else a partial install strands orphan plugin files.
    let oc_home = tempfile::TempDir::new().unwrap();
    let dsh_home = tempfile::TempDir::new().unwrap();
    temp_env::with_vars(
        [
            ("OPENCLAW_STATE_DIR", Some(oc_home.path())),
            ("DSH_HOME", Some(dsh_home.path())),
        ],
        || {
            let tmp = tempfile::TempDir::new().unwrap();
            let cfg = tmp.path().join("openclaw.json");
            std::fs::write(&cfg, "{ not valid json,,, ").unwrap();
            let before = std::fs::read_to_string(&cfg).unwrap();

            let err = install_target_from(
                &OPENCLAW,
                Some(cfg.clone()),
                Some(PathBuf::from("/fake/pixtuoid-hook")),
            )
            .unwrap_err();
            // OpenClaw's parse guard words itself differently (its config is JSON5, so a
            // document our strict parser rejects may be perfectly valid).
            assert!(
                format!("{err:#}").contains("will not rewrite the file"),
                "the bail must come from the parse guard, got: {err:#}"
            );
            assert_eq!(std::fs::read_to_string(&cfg).unwrap(), before);
            assert!(
                !oc_home.path().join("plugins").exists(),
                "a malformed-config bail must not leave orphan plugin artifacts on disk"
            );
        },
    );
}

#[test]
fn verify_target_is_sound_after_a_real_install_for_every_target() {
    let oc_home = tempfile::TempDir::new().unwrap();
    let dsh_home = tempfile::TempDir::new().unwrap();
    temp_env::with_vars(
        [
            ("OPENCLAW_STATE_DIR", Some(oc_home.path())),
            ("DSH_HOME", Some(dsh_home.path())),
        ],
        || {
            let exe = std::env::current_exe().unwrap(); // a real, executable file
            with_fake_hosts(|_| {
                for &t in target::TARGETS {
                    let tmp = tempfile::TempDir::new().unwrap();
                    let cfg = plugin_hooks_path(tmp.path());
                    install_target_from(t, Some(cfg.clone()), Some(exe.clone())).unwrap();
                    let v = verify_installed(t, &cfg);
                    assert!(
                        v.is_sound(),
                        "{}: a fresh install must verify sound, got issues {:?}",
                        t.name,
                        v.issues
                    );
                    assert!(
                        v.shims.iter().any(|s| *s != verify::ShimRef::Unknown),
                        "{}: doctor must learn which shim this install runs, got {:?}",
                        t.name,
                        v.shims
                    );
                }
            });
        },
    );
}

#[test]
fn verify_target_flags_a_missing_shim_binary() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("settings.json");
    let ghost = tmp.path().join("ghost-pixtuoid-hook");
    install_target_from(&CLAUDE_FILE, Some(cfg.clone()), Some(ghost.clone())).unwrap();
    // Pin the shim the connect's preflight resolves, so the verdict doesn't depend
    // on this machine's.
    let v = temp_env::with_var(io::HOOK_OVERRIDE_ENV, Some(&ghost), || {
        verify_installed(&CLAUDE_FILE, &cfg)
    });
    assert!(!v.is_sound());
    assert_eq!(
        v.issues,
        [format!(
            "shim binary missing: {}",
            crate::display_path(&ghost)
        )]
    );
    assert!(v.by_hand.is_empty(), "{:?}", v.by_hand);
}

/// A folder's mode carries execute bits too, so only asking for a file tells it
/// from a program.
#[test]
fn verify_target_flags_a_folder_given_as_the_shim() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("settings.json");
    let folder = tmp.path().join("bin");
    std::fs::create_dir(&folder).unwrap();
    install_target_from(&CLAUDE_FILE, Some(cfg.clone()), Some(folder.clone())).unwrap();
    let v = temp_env::with_var(io::HOOK_OVERRIDE_ENV, Some(&folder), || {
        verify_installed(&CLAUDE_FILE, &cfg)
    });
    assert_eq!(
        v.issues,
        [format!(
            "shim binary missing: {}",
            crate::display_path(&folder)
        )]
    );
}

// A DIRECTORY exists, so read_config's missing-file early-Ok doesn't apply.
#[test]
fn verify_target_flags_an_unreadable_config() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("cfgdir");
    std::fs::create_dir_all(&dir).unwrap();
    let v = verify_installed(&CLAUDE_FILE, &dir);
    assert!(!v.is_sound());
    assert!(v.issues.is_empty(), "{:?}", v.issues);
    let why = std::fs::read_to_string(&dir).unwrap_err();
    assert_eq!(
        v.by_hand,
        [format!(
            "config unreadable: {} ({why}); fix it by hand",
            crate::display_path(&dir)
        )],
        "a connect reads it the same way"
    );
}

#[cfg(unix)]
#[test]
fn a_disconnect_fails_where_it_cannot_look_for_the_hooks() {
    let tmp = tempfile::TempDir::new().unwrap();
    let file = tmp.path().join("file");
    std::fs::write(&file, "").unwrap();
    let err = uninstall_target(&target::KIMI, Some(file.join("config.toml"))).unwrap_err();
    assert!(err.to_string().starts_with("config unreadable: "), "{err}");
}

// CODEWHALE embeds an ABSOLUTE shim path, so a shim file present with no exec bits
// reaches the not-executable arm rather than the missing-shim one.
#[cfg(unix)]
#[test]
fn verify_target_flags_a_non_executable_shim() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let shim = tmp.path().join("hook");
    std::fs::write(&shim, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o644)).unwrap();

    install_target_from(&target::CODEWHALE, Some(cfg.clone()), Some(shim)).unwrap();
    let v = verify_installed(&target::CODEWHALE, &cfg);
    assert!(!v.is_sound());
    assert!(
        v.issues
            .iter()
            .any(|i| i.contains("shim binary not executable")),
        "{:?}",
        v.issues
    );
}

// INVARIANT (#387): a config can verify clean while the plugin FILES the runtime
// actually loads are missing or clobbered — the silent-dead class doctor exists
// to catch. Loops EVERY target with files `beside` its config and deletes each
// one, so a new code-shipping path in `install_target` with
// no matching check in `verify_target` fails here.
#[test]
fn verify_target_hard_flags_a_missing_beside_file_for_every_beside_target() {
    let oc_home = tempfile::TempDir::new().unwrap();
    let dsh_home = tempfile::TempDir::new().unwrap();
    temp_env::with_vars(
        [
            ("OPENCLAW_STATE_DIR", Some(oc_home.path())),
            ("DSH_HOME", Some(dsh_home.path())),
        ],
        || {
            let exe = std::env::current_exe().unwrap();
            let mut covered = 0;
            for &t in target::TARGETS {
                let Some(make) = beside_of(t) else {
                    continue;
                };
                let tmp = tempfile::TempDir::new().unwrap();
                let cfg = tmp.path().join("config");
                install_target_from(t, Some(cfg.clone()), Some(exe.clone())).unwrap();
                let fresh = verify_installed(t, &cfg);
                assert!(
                    fresh.is_sound() && fresh.notes.is_empty(),
                    "{}: a fresh install must verify clean — got {fresh:?}",
                    t.name
                );
                for (p, _) in make(exe.to_str().unwrap()).unwrap() {
                    let _ = std::fs::remove_file(&p).or_else(|_| std::fs::remove_dir_all(&p));
                }
                let v = verify_installed(t, &cfg);
                // Form-agnostic on purpose: the INVARIANT is a hard issue naming the
                // artifacts, not a fixed sentence.
                assert!(
                    !v.is_sound()
                        && v.issues
                            .iter()
                            .any(|i| i.contains("artifact") && i.contains("missing")),
                    "{}: a missing code artifact must be a HARD verify issue (the silent-dead \
             invariant) — got {:?}",
                    t.name,
                    v.issues
                );
                covered += 1;
            }
            assert!(
                covered >= 1,
                "expected at least one target with files `beside` its config (OpenClaw, dsh) — did the registry change?"
            );
        },
    );
}

#[cfg(unix)]
#[test]
fn verify_target_calls_an_unreadable_beside_file_neither_missing_nor_different() {
    // Each fails for root too, as a mode never does.
    let unreadable: [fn(&std::path::Path); 2] = [
        // This one fails its stat as well.
        |p| std::os::unix::fs::symlink(p, p).unwrap(),
        |p| std::fs::write(p, b"\xff").unwrap(),
    ];
    with_owned_homes(|| {
        let exe = std::env::current_exe().unwrap();
        for &t in target::TARGETS {
            let Some(make) = beside_of(t) else {
                continue;
            };
            let tmp = tempfile::TempDir::new().unwrap();
            let cfg = tmp.path().join("config");
            let connect = || install_target_from(t, Some(cfg.clone()), Some(exe.clone()));
            for (p, _) in make(exe.to_str().unwrap()).unwrap() {
                let named = crate::display_path(&p);
                for make_unreadable in unreadable {
                    connect().unwrap();
                    std::fs::remove_file(&p).unwrap();
                    make_unreadable(&p);
                    let v = verify_installed(t, &cfg);
                    assert!(v.issues.is_empty(), "{}: {:?}", t.name, v.issues);
                    let unread = format!("config unreadable: {named} (");
                    assert!(
                        v.by_hand.iter().any(|b| b.starts_with(&unread)),
                        "{}: {v:?}",
                        t.name
                    );
                    let refused = format!("{:#}", connect().unwrap_err());
                    assert!(refused.contains(&named), "{}: {refused}", t.name);
                    std::fs::remove_file(&p).unwrap();
                }
            }
        }
    });
}

#[test]
fn verify_target_notes_an_unread_shim_only_when_no_command_names_one() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    let exe = std::env::current_exe().unwrap();
    install_target_from(&target::CODEWHALE, Some(cfg.clone()), Some(exe)).unwrap();
    let noted = |cfg: &std::path::Path| {
        verify_installed(&target::CODEWHALE, cfg)
            .notes
            .iter()
            .any(|n| n.contains("could not read the shim path"))
    };
    assert!(!noted(&cfg));
    let mut doc: toml_edit::DocumentMut = std::fs::read_to_string(&cfg).unwrap().parse().unwrap();
    for entry in doc["hooks"]["hooks"]
        .as_array_of_tables_mut()
        .unwrap()
        .iter_mut()
    {
        entry["command"] = toml_edit::value(" ");
    }
    std::fs::write(&cfg, doc.to_string()).unwrap();
    assert!(noted(&cfg));
}

/// EVERY owned file, not just the one that bakes a shim path, and any byte of it — a
/// comment included: an OpenClaw upgrader whose manifest or `package.json` predated the
/// upgrade once got existence-only checking and a green doctor.
#[test]
fn verify_target_flags_any_byte_drift_in_every_owned_file() {
    with_owned_homes(|| {
        with_fake_hosts(|_| {
            let mut covered = 0;
            for &t in target::TARGETS {
                let Some(files) = t.primary.owned_files() else {
                    continue;
                };
                let tmp = tempfile::TempDir::new().unwrap();
                let cfg = plugin_hooks_path(tmp.path());
                let paths: Vec<PathBuf> = files
                    .render(&cfg, io::HOOK_BIN)
                    .unwrap()
                    .into_iter()
                    .map(|(p, _)| p)
                    .collect();
                for p in paths {
                    install_target_from(
                        t,
                        Some(cfg.clone()),
                        Some(PathBuf::from("/fake/pixtuoid-hook")),
                    )
                    .unwrap();
                    let body = std::fs::read_to_string(&p).unwrap();
                    std::fs::write(&p, drift_edit(&p, &body)).unwrap();
                    let v = verify_installed(t, &cfg);
                    let drifted = format!(
                        "{} differs from the plugin this pixtuoid ships",
                        crate::display_path(&p)
                    );
                    assert!(
                        v.issues.contains(&drifted),
                        "{}: a drifted {} must be a HARD verify issue — got {:?}",
                        t.name,
                        p.display(),
                        v.issues
                    );
                    std::fs::write(&p, &body).unwrap();
                    covered += 1;
                }
            }
            assert!(
                covered > 0,
                "no target owns a file — did the registry change?"
            );
        })
    });
}

/// The collapse itself, which the sweep above deliberately cannot see: it accepts
/// BOTH forms, so nothing there pins the shortening.
#[test]
fn same_dir_artifact_misses_collapse_to_one_short_line_scattered_ones_do_not() {
    let dir = std::path::Path::new("/o/plugins/pixtuoid");

    assert!(missing_artifact_issue(&[]).is_empty());

    let one = missing_artifact_issue(&[dir.join("index.js")]);
    assert_eq!(one.len(), 1);
    assert!(
        one[0].starts_with("plugin artifact missing:") && one[0].contains("index.js"),
        "a lone miss names its own path — got {one:?}"
    );

    let same: Vec<PathBuf> = ["index.js", "package.json", "pixtuoid-hook"]
        .iter()
        .map(|n| dir.join(n))
        .collect();
    let collapsed = missing_artifact_issue(&same);
    assert_eq!(collapsed.len(), 1, "same-dir misses are ONE fact");
    let line = &collapsed[0];
    assert!(
        line.starts_with("3 plugin artifacts missing from ")
            && line.contains("/o/plugins/pixtuoid"),
        "the collapsed line counts them and names the dir ONCE — got {line}"
    );
    for n in ["index.js", "package.json", "pixtuoid-hook"] {
        assert!(line.contains(n), "{n} must still be named — got {line}");
    }
    let dir_str = dir.to_string_lossy().into_owned();
    assert_eq!(
        line.matches(&dir_str).count(),
        1,
        "the shared dir appears exactly once — got {line}"
    );
    let per_path: Vec<String> = same
        .iter()
        .map(|p| format!("plugin artifact missing: {}", p.display()))
        .collect();
    assert_eq!(
        per_path.iter().filter(|i| i.contains(&dir_str)).count(),
        same.len(),
        "the form being replaced repeats it per path (that is the cost)"
    );
    assert!(
        line.chars().count() < per_path.iter().map(|i| i.chars().count()).sum::<usize>(),
        "and the one line is shorter than the {} it replaces — got {} chars",
        same.len(),
        line.chars().count()
    );

    let scattered = vec![dir.join("index.js"), PathBuf::from("/elsewhere/hook")];
    let scattered_issues = missing_artifact_issue(&scattered);
    assert_eq!(
        scattered_issues.len(),
        2,
        "scattered misses stay one line each"
    );
    assert!(
        scattered_issues
            .iter()
            .all(|i| i.starts_with("plugin artifact missing:")),
        "got {scattered_issues:?}"
    );
}

/// The empty rule `has_hooks` reads: a target that claimed `changed` for an empty
/// config would read a missing or emptied one as INSTALLED.
#[test]
fn no_targets_uninstall_merge_claims_a_change_on_an_empty_config() {
    for t in crate::install::target::TARGETS {
        for empty in ["", "   \n"] {
            let changed = t.primary.uninstall(empty).map(|o| o.changed);
            assert!(
                matches!(changed, Ok(false)),
                "{}: an empty config ({empty:?}) bears no hooks to remove — got {changed:?}",
                t.name
            );
        }
    }
}

// The silent-dead class the EXISTENCE stat above is blind to: every artifact is
// present and the plugin loads, but the shim path BAKED INTO the entry module
// points at a binary that moved. The plugin swallows spawn errors by design, so
// the mascot never appears while doctor reports the source healthy.
#[test]
fn verify_target_hard_flags_a_moved_baked_shim_for_every_beside_target() {
    let oc_home = tempfile::TempDir::new().unwrap();
    let dsh_home = tempfile::TempDir::new().unwrap();
    temp_env::with_vars(
        [
            ("OPENCLAW_STATE_DIR", Some(oc_home.path())),
            ("DSH_HOME", Some(dsh_home.path())),
        ],
        || {
            let mut covered = 0;
            for &t in target::TARGETS {
                if beside_of(t).is_none() {
                    continue;
                }
                let shim_dir = tempfile::TempDir::new().unwrap();
                let shim = shim_dir.path().join("pixtuoid-hook");
                std::fs::copy(std::env::current_exe().unwrap(), &shim).unwrap();
                let tmp = tempfile::TempDir::new().unwrap();
                let cfg = tmp.path().join("config");
                install_target_from(t, Some(cfg.clone()), Some(shim.clone())).unwrap();
                assert!(
                    verify_installed(t, &cfg).is_sound(),
                    "{}: a fresh install with a real shim must verify sound",
                    t.name
                );
                std::fs::remove_file(&shim).unwrap();
                let v = verify_installed(t, &cfg);
                assert!(
                    !v.is_sound() && v.issues.iter().any(|i| i.contains("shim binary missing")),
                    "{}: a moved baked shim must be a HARD verify issue — got {:?} / notes {:?}",
                    t.name,
                    v.issues,
                    v.notes
                );
                covered += 1;
            }
            assert!(
                covered >= 1,
                "expected at least one target with files `beside` its config (OpenClaw, dsh) — did the registry change?"
            );
        },
    );
}

#[test]
fn reinstall_heals_a_deleted_beside_file_even_on_a_config_no_op() {
    let oc_home = tempfile::TempDir::new().unwrap();
    let dsh_home = tempfile::TempDir::new().unwrap();
    temp_env::with_vars(
        [
            ("OPENCLAW_STATE_DIR", Some(oc_home.path())),
            ("DSH_HOME", Some(dsh_home.path())),
        ],
        || {
            let exe = std::env::current_exe().unwrap();
            let mut covered = 0;
            for &t in target::TARGETS {
                let Some(make) = beside_of(t) else {
                    continue;
                };
                let tmp = tempfile::TempDir::new().unwrap();
                let cfg = tmp.path().join("config");
                install_target_from(t, Some(cfg.clone()), Some(exe.clone())).unwrap();

                let (victim, want) = make(exe.to_str().unwrap())
                    .unwrap()
                    .into_iter()
                    .next()
                    .unwrap();
                std::fs::remove_file(&victim).unwrap();
                assert!(
                    !victim.exists(),
                    "{}: precondition — artifact deleted",
                    t.name
                );

                let r = install_target_from(t, Some(cfg.clone()), Some(exe.clone())).unwrap();
                assert!(
                    matches!(r.outcome, InstallOutcome::AlreadyUpToDate),
                    "{}: config already current — the heal must fire despite the no-op",
                    t.name
                );
                // `write_beside` is not gated on the primary's `changed`; gating it would
                // leave a deleted file gone on a no-op re-install.
                assert!(
                    victim.exists(),
                    "{}: a no-op re-install must re-create the deleted plugin file",
                    t.name
                );
                assert_eq!(
                    std::fs::read_to_string(&victim).unwrap(),
                    want,
                    "{}: the healed artifact must carry the correct baked content",
                    t.name
                );

                std::fs::write(&victim, format!("{want}\n")).unwrap();
                install_target_from(t, Some(cfg.clone()), Some(exe.clone())).unwrap();
                assert_eq!(
                    std::fs::read_to_string(&victim).unwrap(),
                    want,
                    "{}: a re-install must refresh a drifted plugin file",
                    t.name
                );
                let stamp = write_stamp(&victim);
                install_target_from(t, Some(cfg), Some(exe.clone())).unwrap();
                assert_eq!(
                    write_stamp(&victim),
                    stamp,
                    "{}: a re-install must not rewrite an identical plugin file",
                    t.name
                );
                covered += 1;
            }
            assert!(
                covered >= 1,
                "expected at least one target with files `beside` its config (OpenClaw, dsh) — did the registry change?"
            );
        },
    );
}

#[test]
fn verify_target_flags_a_missing_event() {
    let exe = std::env::current_exe().unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("settings.json");
    install_target_from(&CLAUDE_FILE, Some(cfg.clone()), Some(exe)).unwrap();
    let mut v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
    v["hooks"]["SessionStart"] = serde_json::json!([]);
    v["hooks"].as_object_mut().unwrap().remove("SessionEnd");
    std::fs::write(&cfg, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    let res = verify_installed(&CLAUDE_FILE, &cfg);
    assert!(!res.is_sound());
    assert!(
        res.issues.iter().any(
            |i| i.contains("missing hook entries") && i.ends_with(": SessionStart, SessionEnd")
        ),
        "{:?}",
        res.issues
    );
}

// After a DISCONNECT the doctor/health logic must NOT spuriously flag "broken".
// The protection is the `installed_primary` gate `diagnose` applies.
#[test]
fn a_disconnected_source_is_gated_out_of_the_broken_check() {
    let exe = std::env::current_exe().unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("settings.json");
    install_target_from(&CLAUDE_FILE, Some(cfg.clone()), Some(exe)).unwrap();
    uninstall_target(&CLAUDE_FILE, Some(cfg.clone())).unwrap();
    assert!(
        installed_primary(&CLAUDE_FILE, Some(cfg)).is_none(),
        "an uninstalled config must give verify no primary"
    );
}

#[test]
fn verify_target_flags_codewhale_disabled() {
    // CodeWhale gates ALL hooks on [hooks].enabled, so false-with-entries is a
    // silent-dead the sentinel/event-set checks would miss.
    let exe = std::env::current_exe().unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.toml");
    install_target_from(&target::CODEWHALE, Some(cfg.clone()), Some(exe)).unwrap();
    let content = std::fs::read_to_string(&cfg)
        .unwrap()
        .replace("enabled = true", "enabled = false");
    std::fs::write(&cfg, content).unwrap();
    let v = verify_installed(&target::CODEWHALE, &cfg);
    assert!(!v.is_sound());
    assert_eq!(v.repair(), crate::install::verify::Repair::ByHand);
    assert_eq!(
        v.by_hand,
        [
            "[hooks].enabled = false — CodeWhale gates ALL hooks on it, so none fire; set it to \
          true by hand"
        ]
    );
}

#[test]
fn json_value_equality_ignores_key_order_under_preserve_order() {
    // `preserve_order` swaps serde_json's `Map` to IndexMap so a merge re-emits the
    // user's key order. `Value: PartialEq` must therefore stay order-INDEPENDENT:
    // every Config target's `changed` flag is a semantic diff, so order-SENSITIVE equality
    // would report `changed` for a mere re-order — rewriting the file and
    // flipping `has_hooks` on every single connect.
    let a: serde_json::Value = serde_json::from_str(r#"{"b":1,"a":{"y":2,"x":3}}"#).unwrap();
    let b: serde_json::Value = serde_json::from_str(r#"{"a":{"x":3,"y":2},"b":1}"#).unwrap();
    assert_eq!(a, b, "object equality must not depend on key order");
    assert_eq!(
        serde_json::to_string(&a).unwrap(),
        r#"{"b":1,"a":{"y":2,"x":3}}"#,
        "the user's key order must survive the round-trip"
    );
    assert_ne!(
        serde_json::json!([1, 2]),
        serde_json::json!([2, 1]),
        "array order is data and must still compare unequal"
    );
}

#[test]
fn a_config_we_cannot_parse_but_never_wrote_is_not_reported_as_installed() {
    // The JSON5 trap: OpenClaw's config is legal JSON5, so a user's comment makes
    // our strict merge Err — and a conservative `unwrap_or(true)` then claims hooks
    // are INSTALLED for someone who never connected, whom doctor then tells to
    // reconnect (an unsatisfiable remedy the merge refuses by design). The honest
    // fallback asks whether the document mentions us at all.
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("openclaw.json");

    // Valid JSON5, strict-JSON-rejected, and NOT ours.
    std::fs::write(
        &cfg,
        "{\n  // my gateway notes\n  \"gateway\": { \"port\": 18789 },\n}\n",
    )
    .unwrap();
    assert!(
        !has_hooks(&target::OPENCLAW, Some(cfg.clone())),
        "a config we cannot parse and never wrote must not count as installed"
    );

    std::fs::write(
        &cfg,
        "{\n  // mine\n  \"plugins\": { \"entries\": { \"pixtuoid\": { \"enabled\": true } } },\n}\n",
    )
    .unwrap();
    assert!(
        has_hooks(&target::OPENCLAW, Some(cfg.clone())),
        "an unparseable config that names us still bears hooks"
    );

    let dir_cfg = tmp.path().join("as-a-dir.json");
    std::fs::create_dir(&dir_cfg).unwrap();
    assert!(
        has_hooks(&target::OPENCLAW, Some(dir_cfg)),
        "an unreadable config keeps the conservative default"
    );
}

#[test]
fn every_target_that_writes_a_config_names_us_in_it() {
    // The invariant `has_hooks`'s unparseable-config fallback rests on: a config we
    // wrote mentions us, so a substring probe answers "is this ours?" when the parse
    // fails. The fixture shim must therefore be named `pixtuoid-hook`, as in prod.
    let oc_home = tempfile::TempDir::new().unwrap();
    let dsh_home = tempfile::TempDir::new().unwrap();
    temp_env::with_vars(
        [
            ("OPENCLAW_STATE_DIR", Some(oc_home.path())),
            ("DSH_HOME", Some(dsh_home.path())),
        ],
        || {
            let tmpdir = tempfile::TempDir::new().unwrap();
            let hook = tmpdir.path().join("pixtuoid-hook");
            std::fs::write(&hook, b"#!/bin/sh\n").unwrap();
            with_fake_hosts(|_| {
                for t in crate::install::TARGETS {
                    let tmp = tempfile::TempDir::new().unwrap();
                    let cfg = plugin_hooks_path(tmp.path());
                    install_target_from(t, Some(cfg.clone()), Some(hook.clone()))
                        .unwrap_or_else(|e| panic!("{}: install failed: {e:#}", t.name));
                    let content = std::fs::read_to_string(&cfg)
                        .unwrap_or_else(|e| panic!("{}: config unreadable: {e}", t.name));
                    assert!(
                        super::config_mentions_us(&content),
                        "{}: a config we wrote must satisfy the PRODUCTION fallback predicate",
                        t.name
                    );
                    assert!(
                        has_hooks(t, Some(cfg)),
                        "{}: has_hooks must see the install it just wrote",
                        t.name
                    );
                }
            });
        },
    );
}

/// An owned primary is ours by its path, so a torn one (a hand edit that broke it)
/// stays connected until a disconnect replaces it, and verify reports one its format
/// can't read. A code plugin's torn half keeps its line-1 sentinel, so it holds hooks.
#[test]
fn a_torn_owned_primary_reads_installed_until_a_disconnect_replaces_it() {
    with_fake_hosts(|_| {
        let mut unread = 0;
        for t in crate::install::TARGETS {
            let Primary::Owned {
                render,
                holds_hooks,
                ..
            } = t.primary
            else {
                continue;
            };
            let whole = render(io::HOOK_BIN).unwrap();
            let half = whole.lines().count() / 2;
            let torn: String = whole
                .lines()
                .take(half)
                .map(|l| l.to_owned() + "\n")
                .collect();
            let tmp = tempfile::TempDir::new().unwrap();
            let cfg = plugin_hooks_path(tmp.path());
            std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
            std::fs::write(&cfg, &torn).unwrap();
            assert!(has_hooks(t, Some(cfg.clone())), "{}: {torn}", t.name);
            if holds_hooks(&torn).is_err() {
                unread += 1;
                let parse = (t.primary.verify())(&torn);
                assert!(
                    !parse.issues.is_empty(),
                    "{}: a primary its format can't read must be a HARD verify issue — got {:?}",
                    t.name,
                    parse.issues
                );
            }
            uninstall_target(t, Some(cfg.clone()))
                .unwrap_or_else(|e| panic!("{}: disconnect failed: {e:#}", t.name));
            assert!(!has_hooks(t, Some(cfg)), "{}", t.name);
        }
        assert!(unread > 0, "no owned primary's format can fail to read it");
    });
}

/// The fallback's ONE marker-carrier that is not the shim path: kimi ships no
/// `_pixtuoid` sentinel, so where the embedded path happens not to name us its only
/// trace is the UPPERCASE `PIXTUOID_SOURCE=kimi` — which is why `config_mentions_us`
/// folds case. Unix-only by construction: Windows writes no env prefix, so there
/// a marker-less path leaves no trace and the probe answers "not ours" (safe — it
/// under-reports on a CORRUPT config rather than inventing "install broken").
#[cfg(unix)]
#[test]
fn kimis_uppercase_env_marker_alone_satisfies_the_fallback_probe() {
    let tmp = tempfile::TempDir::new().unwrap();
    // A shim path that deliberately does NOT contain our name, so the env prefix is
    // the only carrier left; without the case fold this reds.
    let hook = tmp.path().join("HOOK-shim");
    std::fs::write(&hook, b"#!/bin/sh\n").unwrap();
    let cfg = tmp.path().join("kimi-cfg");
    install_target_from(&target::KIMI, Some(cfg.clone()), Some(hook)).expect("kimi install");
    let content = std::fs::read_to_string(&cfg).expect("config readable");
    assert!(
        content.contains("PIXTUOID_SOURCE=kimi"),
        "kimi's only marker here is the env prefix: {content}"
    );
    assert!(
        !content.contains(PLUGIN_MENTION),
        "fixture must not leak the lowercase form, or it cannot pin the fold"
    );
    assert!(
        super::config_mentions_us(&content),
        "the fallback must recognise the UPPERCASE marker"
    );
}

/// A fake of every plugin host's CLI first on PATH, each with a temp home, so no test
/// reaches the developer's own. Each logs `<cli> <args>` to `calls.log` beside it and
/// keeps its state where the real CLI does.
pub(crate) fn with_fake_hosts<R>(f: impl FnOnce(&std::path::Path) -> R) -> R {
    with_fake_hosts_failing(None, f)
}

/// [`with_fake_hosts`], whose fakes exit 1 on the exact call `fail` (`<cli> <args>`).
fn with_fake_hosts_failing<R>(fail: Option<&str>, f: impl FnOnce(&std::path::Path) -> R) -> R {
    let dir = tempfile::TempDir::new().unwrap();
    let path = fake_on_path(dir.path(), FAKE_HOSTS);
    let claude = dir.path().join("claude-config");
    let codex = dir.path().join("codex-home");
    let reasonix = dir.path().join("reasonix-home");
    let hermes = dir.path().join("hermes-home");
    let agy = dir.path().join("agy-home");
    for home in [&claude, &codex, &reasonix, &hermes, &agy] {
        std::fs::create_dir_all(home).unwrap();
    }
    temp_env::with_vars(
        [
            ("PATH", Some(path.as_os_str())),
            ("CLAUDE_CONFIG_DIR", Some(claude.as_os_str())),
            ("CODEX_HOME", Some(codex.as_os_str())),
            ("REASONIX_HOME", Some(reasonix.as_os_str())),
            ("HERMES_HOME", Some(hermes.as_os_str())),
            ("HOME", Some(agy.as_os_str())),
            ("USERPROFILE", Some(agy.as_os_str())),
            ("FAKE_HOST_FAIL", fail.map(std::ffi::OsStr::new)),
        ],
        || f(dir.path()),
    )
}

/// Each of `fakes` (its command, then its sh and cmd scripts) as a CLI in
/// `dir`, and PATH with `dir` first.
pub(crate) fn fake_on_path(
    dir: &std::path::Path,
    fakes: &[(&str, &str, &str)],
) -> std::ffi::OsString {
    for (cli, _unix, _windows) in fakes {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let bin = dir.join(cli);
            std::fs::write(&bin, _unix).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        #[cfg(windows)]
        std::fs::write(dir.join(format!("{cli}.cmd")), _windows).unwrap();
    }
    std::env::join_paths(
        std::iter::once(dir.to_path_buf()).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )),
    )
    .unwrap()
}

/// The deadline a run of a [`leave_running`] fake gets: room for its Windows
/// line's PowerShell start, which can stall for seconds, and half the helper's
/// life, so a run that waits the helper out fails.
pub(crate) const LEAVE_RUNNING_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// The sh and cmd lines that leave a helper running past the fake's own exit,
/// holding none of its pipes. On Windows, `ping` joins the fake's Job Object,
/// as a process a member creates does
/// (<https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects#managing-processes-in-jobs>);
/// `Start-Process` hands it no pipe, or every Windows run of its callers would
/// fail.
pub(crate) fn leave_running() -> (String, String) {
    let secs = (2 * LEAVE_RUNNING_DEADLINE).as_secs();
    (
        format!("sleep {secs} >/dev/null 2>&1 &"),
        format!(
            "powershell -NoProfile -Command \"Start-Process -WindowStyle Hidden ping \
             -ArgumentList '-n','{}','127.0.0.1'\"",
            secs + 1
        ),
    )
}

/// Every config a target's merge refuses is a by-hand repair, the merge's own
/// refusal naming the fix, whatever the install's other issues.
#[test]
fn a_config_its_merge_refuses_is_repaired_by_hand() {
    let shim = std::env::current_exe().unwrap();
    with_owned_homes(|| {
        temp_env::with_var(io::HOOK_OVERRIDE_ENV, Some(&shim), || {
            let by_toml = "a connect fails: not valid TOML \u{2014} refusing to overwrite; fix it \
                           by hand";
            for (t, content, refusal, parsed) in [
                (&target::KIMI, "not = = toml # pixtuoid", by_toml, true),
                (&target::JCODE, "not = = toml # pixtuoid", by_toml, true),
                (&target::CODEWHALE, "not = = toml # pixtuoid", by_toml, true),
                (
                    &target::DSH,
                    "pixtuoid: a mapping\n",
                    "a connect fails: cordis.patch.yml's top level is not a patch list \
                     \u{2014} refusing to overwrite; fix it by hand",
                    false,
                ),
                (
                    &target::DSH,
                    "- insert:\n    id: pixtuoid\n    name: /old/pixtuoid-dsh.mjs\n",
                    "a connect fails: cordis.patch.yml has an `insert:` that is not a list \
                     \u{2014} dsh's patch apply spreads it into an array push, so neither dsh \
                     nor pixtuoid can read the entries there; fix the row by hand first",
                    false,
                ),
            ] {
                let v = verdict(t, content);
                let [line] = &v.by_hand[..] else {
                    panic!("{}: {v:?}", t.name)
                };
                let rest =
                    (line.strip_prefix(refusal)).unwrap_or_else(|| panic!("{}: {line}", t.name));
                // A parse refusal goes on with its parser's first line, which
                // says where.
                assert_eq!(rest.is_empty(), !parsed, "{}: {line}", t.name);
                assert_eq!(
                    rest.starts_with(": ") && rest.contains("at line 1"),
                    parsed,
                    "{}: {line}",
                    t.name
                );
                let Primary::Config { merge_install, .. } = t.primary else {
                    panic!("{}: a config primary", t.name)
                };
                let refused = merge_install(content, "/unused").unwrap_err();
                assert_eq!(*line, format!("a connect fails: {refused:#}"), "{}", t.name);
                assert_eq!(v.repair(), verify::Repair::ByHand, "{}", t.name);
            }
            // The refusal replaces the defects the content showed, which are its
            // symptoms; what this layer finds beside the content stays.
            let kimi = verdict(&target::KIMI, "not = = toml # pixtuoid");
            assert_eq!(kimi.summary(), kimi.by_hand[0]);
            let dsh = verdict(&target::DSH, "pixtuoid: a mapping\n");
            assert_eq!(
                dsh.summary(),
                format!(
                    "plugin artifact missing: {}; a connect fails: cordis.patch.yml's top level \
                     is not a patch list \u{2014} refusing to overwrite; fix it by hand",
                    crate::display_path(&dsh::plugin_path().unwrap())
                )
            );
        })
    });
}

/// No edit of another CLI's config quotes what it can't parse: the faulty line can
/// hold an API key, and a connect or disconnect prints the error.
#[test]
fn a_config_no_edit_can_parse_is_never_quoted() {
    const KEYS: [&str; 2] = ["made-up-key", "99999999999999999999"];
    let broken = [
        "[a]\nkey = \"old\"\nkey = \"made-up-key\"\n",
        "key = made-up-key\n",
        "key = \"made-up-key\n",
        // Past `u64`, where the reason `toml` gives quotes the value.
        "key = 99999999999999999999\n",
        "{\"key\": \"made-up-key\" \"b\": 1}",
        "{\"key\": made-up-key}",
        "{\"key\": \"made-up-key",
        "key: \"made-up-key\n",
        "key: 'made-up-key' b\n",
        "key: @made-up-key\n",
    ];
    let quotes = |text: &str| KEYS.iter().any(|key| text.contains(key));
    assert!(broken.iter().all(|doc| quotes(doc)));
    let check = |name: &str, edit: &dyn Fn(&str) -> anyhow::Result<MergeOutcome>| {
        let refusals: Vec<String> = broken
            .iter()
            .filter_map(|doc| edit(doc).err())
            .map(|e| format!("{e:?}"))
            .collect();
        assert!(!refusals.is_empty(), "{name}: every document parsed");
        for said in refusals {
            assert!(!quotes(&said), "{name}: {said}");
        }
    };
    with_owned_homes(|| {
        for t in crate::install::TARGETS {
            if let Primary::Config { merge_install, .. } = t.primary {
                check(t.name, &|doc| merge_install(doc, "/unused"));
                check(t.name, &|doc| t.primary.uninstall(doc));
            }
            if let Some(config) = t.host().and_then(|host| host.shim_hooks.as_ref()) {
                check(t.name, &|doc| (config.strip)(doc));
            }
        }
    });
}

/// A home override's control characters stay out of what a failure says.
#[cfg(unix)]
#[test]
fn an_error_naming_a_path_strips_it() {
    use std::os::unix::ffi::OsStrExt;
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("\u{1b}[31mhome");
    std::fs::create_dir(&home).unwrap();
    let not_utf8 = tmp
        .path()
        .join(std::ffi::OsStr::from_bytes(b"\x1b[31mhome\xff"));
    let path = fake_on_path(&home, &[("fake-cli", "#!/no/such/interpreter\n", "")]);
    let vars = [
        ("CLAUDE_CONFIG_DIR", home.as_os_str()),
        ("CODEX_HOME", home.as_os_str()),
        ("REASONIX_HOME", home.as_os_str()),
        ("OPENCLAW_STATE_DIR", not_utf8.as_os_str()),
        ("HOME", tmp.path().as_os_str()),
        ("PATH", path.as_os_str()),
    ];
    let errors = temp_env::with_vars(vars.map(|(var, at)| (var, Some(at))), || {
        let registered = |t: &Target| (t.host().unwrap().is_registered)(&home.join("config"));
        for config in [cc_settings(), codex_config(), reasonix_packages()] {
            std::fs::write(config, "{ broken").unwrap();
        }
        let kimi = home.join("kimi.toml");
        std::fs::write(&kimi, "not = = toml").unwrap();
        for dir in ["unopened.lock", "held.tmp", "dir"] {
            std::fs::create_dir(home.join(dir)).unwrap();
        }
        let held = io::lock_config(&home.join("held")).unwrap();
        let dir = io::lock_config(&home.join("dir")).unwrap();
        let fake = io::HostCli {
            command: "fake-cli",
        };
        let exe = std::env::current_exe().unwrap();
        [
            (
                "is relative",
                refuse_relative("\u{1b}[31mhome".as_ref()).unwrap_err(),
            ),
            ("reading", io::read_config(&home).unwrap_err()),
            (
                "creating",
                io::lock_config(&kimi.join("config")).unwrap_err(),
            ),
            (
                "opening",
                io::lock_config(&home.join("unopened")).unwrap_err(),
            ),
            (
                "another pixtuoid is changing",
                io::lock_config(held.target()).unwrap_err(),
            ),
            ("writing", held.write_atomic("").unwrap_err()),
            ("replacing", dir.write_atomic("").unwrap_err()),
            ("removing", dir.restore(None).unwrap_err()),
            ("running", fake.run(&[]).unwrap_err()),
            ("parsing", registered(&CLAUDE).unwrap_err()),
            ("parsing", registered(&CODEX).unwrap_err()),
            ("parsing", registered(&REASONIX).unwrap_err()),
            (
                "is not <root>/<plugin>/",
                host_plugin::layout("\u{1b}[31mhome".as_ref(), &["file"]).unwrap_err(),
            ),
            (
                "removing",
                host_plugin::remove_if_ours(&home.join("gone"), &kimi, |_| true).unwrap_err(),
            ),
            (
                "non-UTF-8",
                openclaw::merge_install("", "/unused").unwrap_err(),
            ),
            (
                "processing",
                install_target_from(&target::KIMI, Some(kimi.clone()), Some(exe)).unwrap_err(),
            ),
        ]
    });
    for (site, e) in errors {
        let said = format!("{e:#}");
        assert!(
            said.contains(site) && said.contains("[31mhome") && !said.contains('\u{1b}'),
            "{site}: {said:?}"
        );
    }
}

/// [`verify_installed`] over `content` written to a fresh config.
fn verdict(t: &'static Target, content: &str) -> verify::SchemaVerifyResult {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config");
    std::fs::write(&cfg, content).unwrap();
    verify_installed(t, &cfg)
}

/// Every check a connect makes before it locks the config, failing, is a by-hand
/// repair naming what the connect fails on.
#[test]
fn a_connect_failing_before_it_writes_is_a_by_hand_repair() {
    with_fake_hosts(|_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let ghost = tmp.path().join(io::HOOK_BIN);
        let hooks = plugin_hooks_path(tmp.path());
        install_target_from(&CLAUDE, Some(hooks.clone()), Some(ghost.clone())).unwrap();
        let empty = tempfile::TempDir::new().unwrap();
        let by_hand = |t: &'static Target, cfg: &std::path::Path, path, hook: Option<&PathBuf>| {
            temp_env::with_vars(
                [
                    ("PATH", path),
                    (io::HOOK_OVERRIDE_ENV, hook.map(|p| p.as_os_str())),
                ],
                || {
                    let v = verify_installed(t, cfg);
                    assert_eq!(v.repair(), verify::Repair::ByHand, "{v:?}");
                    v.by_hand
                },
            )
        };
        let path = std::env::var_os("PATH");
        assert_eq!(
            by_hand(
                &CLAUDE,
                &hooks,
                Some(empty.path().as_os_str()),
                Some(&ghost)
            ),
            [
                "a connect fails: `claude` is not on PATH; pixtuoid installs its hooks as a \
                 plugin through it \u{2014} put it on PATH"
            ],
            "the host's CLI off PATH"
        );
        std::fs::write(cc_settings(), "{ not json").unwrap();
        let strip = by_hand(&CLAUDE, &hooks, path.as_deref(), Some(&ghost));
        let refusal = format!(
            "a connect fails: {}: not valid JSON \u{2014} refusing to overwrite; fix it by hand: ",
            crate::display_path(&cc_settings())
        );
        assert!(
            matches!(&strip[..], [line] if line.strip_prefix(&refusal).is_some_and(|at| at.contains("at line 1"))),
            "the host CLI's own config, which the strip refuses: {strip:?}"
        );
        let kimi = tmp.path().join("config.toml");
        let command = kimi::hook_command(&ghost, true).unwrap();
        std::fs::write(&kimi, kimi::merge_install("", &command).unwrap().content).unwrap();
        let (got, why) = temp_env::with_vars(
            [
                ("PATH", Some(empty.path().as_os_str())),
                (io::HOOK_OVERRIDE_ENV, None),
            ],
            || {
                (
                    by_hand(&target::KIMI, &kimi, Some(empty.path().as_os_str()), None),
                    io::default_hook_binary().unwrap_err(),
                )
            },
        );
        assert_eq!(got, [format!("a connect fails: {why}")], "no shim to bake");
    });
}

/// A relative home a connect refuses at its primary's host or its beside files is
/// a by-hand repair too.
#[cfg(unix)]
#[test]
fn a_relative_home_a_connect_refuses_is_a_by_hand_repair() {
    with_fake_hosts(|_| {
        let into = tempfile::TempDir::new().unwrap();
        let rel = relative_into(into.path());
        let tmp = tempfile::TempDir::new().unwrap();
        let shim = std::env::current_exe().unwrap();
        let config = tmp.path().join("openclaw.json");
        temp_env::with_vars(
            [
                ("OPENCLAW_STATE_DIR", Some(rel.join("claw"))),
                ("OPENCLAW_CONFIG_PATH", Some(config.clone())),
                (io::HOOK_OVERRIDE_ENV, Some(shim.clone())),
            ],
            || {
                std::fs::write(&config, openclaw::merge_install("{}", "").unwrap().content)
                    .unwrap();
                let first = beside_of(&OPENCLAW).unwrap()(io::HOOK_BIN)
                    .unwrap()
                    .remove(0)
                    .0;
                let v = verify_installed(&OPENCLAW, &config);
                assert_eq!(
                    v.by_hand,
                    [format!(
                        "a connect fails: {}",
                        refuse_relative(&first).unwrap_err()
                    )],
                    "a beside file under a relative state dir"
                );
                assert_eq!(v.repair(), verify::Repair::ByHand);
            },
        );
        let hooks = plugin_hooks_path(tmp.path());
        std::fs::create_dir_all(hooks.parent().unwrap()).unwrap();
        let command = claude::hook_command(&shim, true).unwrap();
        std::fs::write(&hooks, claude::render_hooks(&command).unwrap()).unwrap();
        temp_env::with_vars(
            [
                ("CLAUDE_CONFIG_DIR", Some(rel.join("claude"))),
                (io::HOOK_OVERRIDE_ENV, Some(shim.clone())),
            ],
            || {
                let home = (CLAUDE.host().unwrap().home)().unwrap();
                let v = verify_installed(&CLAUDE, &hooks);
                assert_eq!(
                    v.by_hand,
                    [format!(
                        "a connect fails: {}",
                        refuse_relative(&home).unwrap_err()
                    )],
                    "a host whose home is relative"
                );
                assert_eq!(v.repair(), verify::Repair::ByHand);
            },
        );
    });
}

/// Each fake: its command, then its sh and cmd scripts.
const FAKE_HOSTS: &[(&str, &str, &str)] = &[
    ("claude", FAKE_CLAUDE_SH, FAKE_CLAUDE_CMD),
    ("codex", FAKE_CODEX_SH, FAKE_CODEX_CMD),
    ("reasonix", FAKE_REASONIX_SH, FAKE_REASONIX_CMD),
    ("hermes", FAKE_HERMES_SH, FAKE_HERMES_CMD),
    ("agy", FAKE_AGY_SH, FAKE_AGY_CMD),
];

const FAKE_AGY_SH: &str = r#"#!/bin/sh
d=$(dirname "$0")
echo "agy $*" >> "$d/calls.log"
[ "agy $*" = "${FAKE_HOST_FAIL-}" ] && exit 1
case "$*" in
"plugin enable pixtuoid") echo '[{"name":"pixtuoid","enabled":true}]' > "$d/agy-plugins" ;;
"plugin uninstall pixtuoid") rm -rf "$d/agy-plugins" "$HOME/.gemini/config/plugins/pixtuoid" ;;
"plugin list --json") cat "$d/agy-plugins" 2>/dev/null || echo '[]' ;;
esac
exit 0
"#;

const FAKE_AGY_CMD: &str = "@echo off\r
set \"d=%~dp0\"\r
>>\"%d%calls.log\" echo agy %~1 %~2 %~3\r
if defined FAKE_HOST_FAIL if \"agy %*\"==\"%FAKE_HOST_FAIL%\" exit /b 1\r
if \"%1 %2 %3\"==\"plugin enable pixtuoid\" (>\"%d%agy-plugins\" echo [{\"name\":\"pixtuoid\",\"enabled\":true}]& exit /b 0)\r
if \"%1 %2 %3\"==\"plugin uninstall pixtuoid\" (del \"%d%agy-plugins\" 2>nul& rmdir /s /q \"%USERPROFILE%\\.gemini\\config\\plugins\\pixtuoid\"& exit /b 0)\r
if \"%1 %2 %3\"==\"plugin list --json\" (if exist \"%d%agy-plugins\" (type \"%d%agy-plugins\") else (echo []))\r
exit /b 0\r
";

const FAKE_CLAUDE_SH: &str = r#"#!/bin/sh
d=$(dirname "$0")
echo "claude $*" >> "$d/calls.log"
[ "claude $*" = "${FAKE_HOST_FAIL-}" ] && exit 1
case "$*" in
"plugin marketplace add "*) echo '[{"name":"pixtuoid"}]' > "$d/marketplaces.json" ;;
"plugin install pixtuoid@pixtuoid") [ -f "$CLAUDE_CONFIG_DIR/settings.json" ] || echo '{"enabledPlugins":{"pixtuoid@pixtuoid":true}}' > "$CLAUDE_CONFIG_DIR/settings.json" ;;
"plugin marketplace remove pixtuoid") echo '[]' > "$d/marketplaces.json" ;;
"plugin marketplace list --json") cat "$d/marketplaces.json" 2>/dev/null || echo '[]' ;;
esac
"#;

const FAKE_CLAUDE_CMD: &str = "@echo off\r
set \"d=%~dp0\"\r
>>\"%d%calls.log\" echo claude %~1 %~2 %~3 %~4\r
if defined FAKE_HOST_FAIL if \"claude %*\"==\"%FAKE_HOST_FAIL%\" exit /b 1\r
if \"%1 %2 %3\"==\"plugin marketplace add\" (>\"%d%marketplaces.json\" echo [{\"name\":\"pixtuoid\"}]& exit /b 0)\r
if \"%1 %2\"==\"plugin install\" (if not exist \"%CLAUDE_CONFIG_DIR%\\settings.json\" (>\"%CLAUDE_CONFIG_DIR%\\settings.json\" echo {\"enabledPlugins\":{\"pixtuoid@pixtuoid\":true}})& exit /b 0)\r
if \"%1 %2 %3\"==\"plugin marketplace remove\" (>\"%d%marketplaces.json\" echo []& exit /b 0)\r
if \"%1 %2 %3\"==\"plugin marketplace list\" (if exist \"%d%marketplaces.json\" (type \"%d%marketplaces.json\") else (echo []))& exit /b 0\r
exit /b 0\r
";

/// Codex records both registrations in its config.toml, which [`codex_config`] reads.
const FAKE_CODEX_SH: &str = r#"#!/bin/sh
d=$(dirname "$0")
c="$CODEX_HOME/config.toml"
cache="$CODEX_HOME/plugins/cache/pixtuoid/pixtuoid/local"
echo "codex $*" >> "$d/calls.log"
[ "codex $*" = "${FAKE_HOST_FAIL-}" ] && exit 1
case "$*" in
"plugin marketplace add "*) echo "$4" > "$d/codex-root"; grep -qxF '[marketplaces.pixtuoid]' "$c" 2>/dev/null || printf "[marketplaces.pixtuoid]\nsource_type = 'local'\nsource = '%s'\n" "$4" >> "$c" ;;
"plugin add pixtuoid@pixtuoid") rm -rf "$cache"; mkdir -p "$cache"; for p in "$(cat "$d/codex-root")"/*/; do cp -R "$p". "$cache"; done; grep -qxF "[plugins.'pixtuoid@pixtuoid']" "$c" 2>/dev/null || printf "[plugins.'pixtuoid@pixtuoid']\nenabled = true\n" >> "$c" ;;
"plugin remove pixtuoid@pixtuoid") rm -rf "$cache"; grep -vxF -e "[plugins.'pixtuoid@pixtuoid']" -e 'enabled = true' "$c" > "$c.tmp"; mv "$c.tmp" "$c" ;;
"plugin marketplace remove pixtuoid") grep -v -e '^\[marketplaces\.pixtuoid\]$' -e '^source_type = ' -e '^source = ' "$c" > "$c.tmp"; mv "$c.tmp" "$c" ;;
esac
"#;

/// `findstr /b`, never `/x`: `merge::strip_shim_toml`'s rewrite (through
/// `end_lines_like`) leaves LF-only lines, which `/x` never matches, as it anchors at
/// a CR (<https://ss64.com/nt/findstr.html>).
const FAKE_CODEX_CMD: &str = "@echo off\r
set \"d=%~dp0\"\r
set \"c=%CODEX_HOME%\\config.toml\"\r
set \"cache=%CODEX_HOME%\\plugins\\cache\\pixtuoid\\pixtuoid\\local\"\r
set \"root=\"\r
if exist \"%d%codex-root\" set /p root=<\"%d%codex-root\"\r
>>\"%d%calls.log\" echo codex %~1 %~2 %~3 %~4\r
if defined FAKE_HOST_FAIL if \"codex %*\"==\"%FAKE_HOST_FAIL%\" exit /b 1\r
if \"%1 %2 %3\"==\"plugin marketplace add\" (>\"%d%codex-root\" echo %~4)\r
if \"%1 %2 %3\"==\"plugin marketplace add\" ((findstr /l /b /c:\"[marketplaces.pixtuoid]\" \"%c%\" >nul 2>&1 || (>>\"%c%\" echo [marketplaces.pixtuoid]& >>\"%c%\" echo source_type = 'local'& >>\"%c%\" echo source = '%~4'))& exit /b 0)\r
if \"%1 %2 %3\"==\"plugin marketplace remove\" ((findstr /l /v /b /c:\"[marketplaces.pixtuoid]\" /c:\"source_type = \" /c:\"source = \" \"%c%\" >\"%c%.tmp\"& move /y \"%c%.tmp\" \"%c%\" >nul)& exit /b 0)\r
if \"%1 %2\"==\"plugin add\" if not defined root exit /b 1\r
if \"%1 %2\"==\"plugin add\" (if exist \"%cache%\" rmdir /s /q \"%cache%\")\r
if \"%1 %2\"==\"plugin add\" (for /d %%p in (\"%root%\\*\") do xcopy /e /i /y /q \"%%p\" \"%cache%\" >nul)\r
if \"%1 %2\"==\"plugin add\" ((findstr /l /b /c:\"[plugins.'pixtuoid@pixtuoid']\" \"%c%\" >nul 2>&1 || (>>\"%c%\" echo [plugins.'pixtuoid@pixtuoid']& >>\"%c%\" echo enabled = true))& exit /b 0)\r
if \"%1 %2\"==\"plugin remove\" (if exist \"%cache%\" rmdir /s /q \"%cache%\")\r
if \"%1 %2\"==\"plugin remove\" ((findstr /l /v /b /c:\"[plugins.'pixtuoid@pixtuoid']\" /c:\"enabled = true\" \"%c%\" >\"%c%.tmp\"& move /y \"%c%.tmp\" \"%c%\" >nul)& exit /b 0)\r
exit /b 0\r
";

/// Reasonix records an install in its plugin-packages.json, which
/// [`reasonix_packages`] reads. It fails on its first two args alone, since an
/// install's path arg is quoted differently by each OS's spawn.
const FAKE_REASONIX_SH: &str = r#"#!/bin/sh
d=$(dirname "$0")
s="$REASONIX_HOME/plugin-packages.json"
echo "reasonix $*" >> "$d/calls.log"
[ "reasonix $1 $2" = "${FAKE_HOST_FAIL-}" ] && exit 1
case "$*" in
"plugin install "*" --link --replace --yes") echo '{"version":1,"plugins":[{"name":"pixtuoid","root":"'"$3"'","enabled":true}]}' > "$s" ;;
"plugin remove pixtuoid --yes") echo '{"version":1,"plugins":[]}' > "$s" ;;
esac
"#;

const FAKE_REASONIX_CMD: &str = "@echo off\r
set \"d=%~dp0\"\r
set \"s=%REASONIX_HOME%\\plugin-packages.json\"\r
set \"root=%~3\"\r
>>\"%d%calls.log\" echo reasonix %~1 %~2 %~3 %~4 %~5 %~6\r
if defined FAKE_HOST_FAIL if \"reasonix %1 %2\"==\"%FAKE_HOST_FAIL%\" exit /b 1\r
if \"%1 %2\"==\"plugin install\" (>\"%s%\" echo {\"version\":1,\"plugins\":[{\"name\":\"pixtuoid\",\"root\":\"%root:\\=\\\\%\",\"enabled\":true}]}& exit /b 0)\r
if \"%1 %2\"==\"plugin remove\" (>\"%s%\" echo {\"version\":1,\"plugins\":[]}& exit /b 0)\r
exit /b 0\r
";

/// Hermes records an enabled plugin in its config.yaml, which [`hermes_config`]
/// reads; disable and remove both drop it, and remove deletes the plugin's dir.
/// Its first `FAKE_HERMES_RACES` enables, and as many disables, lose to another
/// selection writer, each leaving a numbered file in `races/<action>/`.
const FAKE_HERMES_SH: &str = r#"#!/bin/sh
d=$(dirname "$0")
c="$HERMES_HOME/config.yaml"
echo "hermes $*" >> "$d/calls.log"
[ "hermes $*" = "${FAKE_HOST_FAIL-}" ] && exit 1
if [ -n "${FAKE_HERMES_RACES-}" ] && [ ! -e "$d/races/$2/$FAKE_HERMES_RACES" ]; then
  case "$*" in "plugins enable pixtuoid"|"plugins disable pixtuoid")
    mkdir -p "$d/races/$2"; i=1; while [ -e "$d/races/$2/$i" ]; do i=$((i + 1)); done; : > "$d/races/$2/$i"
    echo 'hermes_cli.plugins_admission.SelectionRaced: Plugin configuration changed since this selection was read; retry.' >&2
    exit 1 ;;
  esac
fi
case "$*" in
"plugins enable pixtuoid") grep -qxF '  - pixtuoid' "$c" 2>/dev/null || printf '\nplugins:\n  enabled:\n  - pixtuoid\n' >> "$c" ;;
"plugins disable pixtuoid"|"plugins remove pixtuoid") [ -f "$c" ] && grep -vxF -e 'plugins:' -e '  enabled:' -e '  - pixtuoid' "$c" > "$c.tmp"; [ -f "$c.tmp" ] && mv "$c.tmp" "$c" ;;
esac
[ "$*" = "plugins remove pixtuoid" ] && rm -rf "$HERMES_HOME/plugins/pixtuoid"
exit 0
"#;

const FAKE_HERMES_CMD: &str = "@echo off\r
set \"d=%~dp0\"\r
set \"c=%HERMES_HOME%\\config.yaml\"\r
>>\"%d%calls.log\" echo hermes %~1 %~2 %~3\r
if defined FAKE_HOST_FAIL if \"hermes %*\"==\"%FAKE_HOST_FAIL%\" exit /b 1\r
if defined FAKE_HERMES_RACES if not exist \"%d%races\\%2\\%FAKE_HERMES_RACES%\" if \"%1 %2\"==\"plugins enable\" goto race\r
if defined FAKE_HERMES_RACES if not exist \"%d%races\\%2\\%FAKE_HERMES_RACES%\" if \"%1 %2\"==\"plugins disable\" goto race\r
if \"%1 %2\"==\"plugins enable\" ((findstr /l /x /c:\"  - pixtuoid\" \"%c%\" >nul 2>&1 || (>>\"%c%\" echo.& >>\"%c%\" echo plugins:& >>\"%c%\" echo   enabled:& >>\"%c%\" echo   - pixtuoid))& exit /b 0)\r
if \"%1 %2\"==\"plugins disable\" goto drop\r
if \"%1 %2\"==\"plugins remove\" if exist \"%HERMES_HOME%\\plugins\\pixtuoid\" rmdir /s /q \"%HERMES_HOME%\\plugins\\pixtuoid\"\r
if \"%1 %2\"==\"plugins remove\" goto drop\r
exit /b 0\r
:drop\r
if not exist \"%c%\" exit /b 0\r
findstr /l /v /x /c:\"plugins:\" /c:\"  enabled:\" /c:\"  - pixtuoid\" \"%c%\" >\"%c%.tmp\"\r
move /y \"%c%.tmp\" \"%c%\" >nul\r
exit /b 0\r
:race\r
if not exist \"%d%races\\%2\" mkdir \"%d%races\\%2\"\r
set \"i=1\"\r
:next\r
if exist \"%d%races\\%2\\%i%\" (set /a i+=1& goto next)\r
type nul >\"%d%races\\%2\\%i%\"\r
>&2 echo hermes_cli.plugins_admission.SelectionRaced: Plugin configuration changed since this selection was read; retry.\r
exit /b 1\r
";

/// The config.yaml Hermes reads, under the fake's `HERMES_HOME`.
fn hermes_config() -> PathBuf {
    PathBuf::from(std::env::var_os("HERMES_HOME").expect("inside with_fake_hosts"))
        .join("config.yaml")
}

/// The plugin-packages.json Reasonix keeps, under the fake's `REASONIX_HOME`.
fn reasonix_packages() -> PathBuf {
    PathBuf::from(std::env::var_os("REASONIX_HOME").expect("inside with_fake_hosts"))
        .join("plugin-packages.json")
}

/// The config.toml Codex reads, under the fake's `CODEX_HOME`.
fn codex_config() -> PathBuf {
    PathBuf::from(std::env::var_os("CODEX_HOME").expect("inside with_fake_hosts"))
        .join("config.toml")
}

/// The settings.json Claude Code reads, under the fake's `CLAUDE_CONFIG_DIR`.
fn cc_settings() -> PathBuf {
    PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").expect("inside with_fake_hosts"))
        .join("settings.json")
}

/// A hooks file `<marketplace>/<plugin>/hooks/hooks.json` deep inside `tmp`, so a
/// host target's manifests land in the test's own dir.
fn plugin_hooks_path(tmp: &std::path::Path) -> PathBuf {
    tmp.join("marketplace")
        .join("plugin")
        .join("hooks")
        .join("hooks.json")
}

#[test]
fn claude_install_registers_the_plugin() {
    with_fake_hosts(|fake| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        // An executable that exists, so verify has only the plugin to judge.
        let hook = Some(std::env::current_exe().unwrap());
        let r = install_target_from(&CLAUDE, Some(hooks.clone()), hook.clone()).unwrap();
        assert!(matches!(r.outcome, InstallOutcome::Installed));

        let root = tmp.path().join("marketplace");
        assert!(root.join(".claude-plugin/marketplace.json").is_file());
        assert!(root.join("plugin/.claude-plugin/plugin.json").is_file());
        let calls = std::fs::read_to_string(fake.join("calls.log")).unwrap();
        assert!(
            calls.contains(&format!("plugin marketplace add {}", root.display()))
                && calls.contains("plugin install pixtuoid@pixtuoid"),
            "calls: {calls}"
        );
        assert!(has_hooks(&CLAUDE, Some(hooks.clone())));
        // What `claude plugin install` records at user scope.
        std::fs::write(
            cc_settings(),
            r#"{"theme":"dark","enabledPlugins":{"pixtuoid@pixtuoid":true}}"#,
        )
        .unwrap();
        let v = verify_installed(&CLAUDE, &hooks);
        assert!(v.is_sound(), "{:?}", v.issues);

        // A re-install with nothing to change still re-registers, which heals a
        // plugin the user removed in Claude Code.
        let r2 = install_target_from(&CLAUDE, Some(hooks), hook).unwrap();
        assert!(matches!(r2.outcome, InstallOutcome::AlreadyUpToDate));
        let calls = std::fs::read_to_string(fake.join("calls.log")).unwrap();
        assert_eq!(
            calls.matches("plugin install pixtuoid@pixtuoid").count(),
            2,
            "calls: {calls}"
        );
    });
}

#[test]
fn claude_verify_flags_an_unregistered_plugin_and_a_moved_one() {
    with_fake_hosts(|_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        install_target_from(
            &CLAUDE,
            Some(hooks.clone()),
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap();
        let off = format!(
            "this pixtuoid's plugin is not installed and enabled in {}",
            CLAUDE.display_name()
        );
        let added_from = |root: &std::path::Path| {
            serde_json::json!({
                "enabledPlugins": { "pixtuoid@pixtuoid": true },
                "extraKnownMarketplaces": {
                    "pixtuoid": { "source": { "source": "directory", "path": root } }
                },
            })
        };
        for (settings, flagged) in [
            (serde_json::json!({}), true),
            (
                serde_json::json!({ "enabledPlugins": { "pixtuoid@pixtuoid": false } }),
                true,
            ),
            (added_from(&tmp.path().join("old-home/marketplace")), true),
            (added_from(&tmp.path().join("marketplace")), false),
        ] {
            std::fs::write(cc_settings(), settings.to_string()).unwrap();
            let v = verify_installed(&CLAUDE, &hooks);
            assert_eq!(
                v.issues.contains(&off),
                flagged,
                "{settings}: {:?}",
                v.issues
            );
        }
    });
}

#[test]
fn claude_uninstall_removes_the_marketplace_only_when_listed() {
    with_fake_hosts(|fake| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        install_target_from(
            &CLAUDE,
            Some(hooks.clone()),
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap();
        let u = uninstall_target(&CLAUDE, Some(hooks.clone())).unwrap();
        assert!(matches!(u.outcome, UninstallOutcome::Removed));
        let calls = std::fs::read_to_string(fake.join("calls.log")).unwrap();
        assert_eq!(
            calls.matches("plugin marketplace remove pixtuoid").count(),
            1
        );
        assert!(
            !tmp.path().join("marketplace").exists(),
            "the files register wrote go with the plugin"
        );

        // Nothing registered now: a second uninstall lists and stops.
        let u2 = uninstall_target(&CLAUDE, Some(hooks)).unwrap();
        assert!(matches!(u2.outcome, UninstallOutcome::NothingToRemove));
        let calls = std::fs::read_to_string(fake.join("calls.log")).unwrap();
        assert_eq!(
            calls.matches("plugin marketplace remove pixtuoid").count(),
            1,
            "calls: {calls}"
        );
    });
}

#[test]
fn a_disconnect_that_deregisters_a_stranded_plugin_reports_a_removal() {
    with_fake_hosts(|_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        install_target_from(
            &CLAUDE,
            Some(hooks.clone()),
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap();
        // An earlier disconnect already emptied every hooks file but left the
        // plugin registered (no `claude` then).
        uninstall_target(&CLAUDE_FILE, Some(hooks.clone())).unwrap();
        let u = uninstall_target(&CLAUDE, Some(hooks)).unwrap();
        assert!(matches!(u.outcome, UninstallOutcome::Removed));
        assert!(u.plugin_left_registered.is_none());
    });
}

#[test]
fn a_custom_config_never_deletes_a_marketplace_that_is_not_ours() {
    with_fake_hosts(|_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        let manifest = tmp
            .path()
            .join("marketplace/.claude-plugin/marketplace.json");
        std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        std::fs::write(&manifest, r#"{"name":"someone-else"}"#).unwrap();
        uninstall_target(&CLAUDE, Some(hooks)).unwrap();
        assert!(manifest.exists());
    });
}

#[test]
fn claude_uninstall_without_claude_on_path_flags_only_a_registered_plugin() {
    let empty = tempfile::TempDir::new().unwrap();
    let config = empty.path().join("claude-config");
    std::fs::create_dir_all(&config).unwrap();
    temp_env::with_vars(
        [
            ("PATH", Some(empty.path().as_os_str())),
            ("CLAUDE_CONFIG_DIR", Some(config.as_os_str())),
        ],
        || {
            let tmp = tempfile::TempDir::new().unwrap();
            let hooks = plugin_hooks_path(tmp.path());
            let settings = config.join("settings.json");
            // No settings.json reads as never registered.
            assert!(
                uninstall_target(&CLAUDE, Some(hooks.clone()))
                    .unwrap()
                    .plugin_left_registered
                    .is_none()
            );
            std::fs::write(&settings, "{}").unwrap();
            assert!(
                uninstall_target(&CLAUDE, Some(hooks.clone()))
                    .unwrap()
                    .plugin_left_registered
                    .is_none()
            );
            std::fs::write(
                &settings,
                r#"{"enabledPlugins":{"pixtuoid@pixtuoid":true}}"#,
            )
            .unwrap();
            assert!(
                uninstall_target(&CLAUDE, Some(hooks.clone()))
                    .unwrap()
                    .plugin_left_registered
                    .is_some()
            );
            // Disabled in Claude Code is still installed: its marketplace stays.
            std::fs::write(
                &settings,
                r#"{"enabledPlugins":{"pixtuoid@pixtuoid":false}}"#,
            )
            .unwrap();
            assert!(
                uninstall_target(&CLAUDE, Some(hooks))
                    .unwrap()
                    .plugin_left_registered
                    .is_some()
            );
        },
    );
}

#[test]
fn claude_install_fails_when_registering_fails_and_leaves_no_hooks() {
    with_fake_hosts_failing(Some("claude plugin install pixtuoid@pixtuoid"), |_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
        assert!(install_target_from(&CLAUDE, Some(hooks.clone()), hook).is_err());
        assert!(
            !has_hooks(&CLAUDE, Some(hooks)),
            "a failed connect must not read as connected"
        );
    });
}

#[test]
fn a_failed_registration_restores_the_hooks_it_found() {
    let tmp = tempfile::TempDir::new().unwrap();
    let hooks = plugin_hooks_path(tmp.path());
    let old = Some(PathBuf::from("/fake/old/pixtuoid-hook"));
    with_fake_hosts(|_| install_target_from(&CLAUDE, Some(hooks.clone()), old.clone()).unwrap());
    let before = std::fs::read_to_string(&hooks).unwrap();
    with_fake_hosts_failing(Some("claude plugin install pixtuoid@pixtuoid"), |_| {
        assert!(install_target_from(&CLAUDE, Some(hooks.clone()), old).is_err());
        assert_eq!(
            std::fs::read_to_string(&hooks).unwrap(),
            before,
            "a re-registration that wrote nothing takes nothing back"
        );
        let new = Some(PathBuf::from("/fake/new/pixtuoid-hook"));
        assert!(install_target_from(&CLAUDE, Some(hooks.clone()), new).is_err());
        assert_eq!(
            std::fs::read_to_string(&hooks).unwrap(),
            before,
            "an update that failed to register leaves the hooks it found"
        );
    });
}

#[test]
fn claude_uninstall_leaves_no_live_hooks_when_deregistering_fails() {
    with_fake_hosts_failing(Some("claude plugin marketplace list --json"), |_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
        install_target_from(&CLAUDE, Some(hooks.clone()), hook).unwrap();
        assert!(uninstall_target(&CLAUDE, Some(hooks.clone())).is_err());
        assert!(!has_hooks(&CLAUDE, Some(hooks)), "the plugin is left inert");
    });
}

/// A user's own Codex hook beside one an older pixtuoid merged into config.toml.
const CODEX_USER_HOOK: &str =
    "[[hooks.Stop]]\n[[hooks.Stop.hooks]]\ntype = \"command\"\ncommand = \"notify-send done\"\n";
const CODEX_LEGACY_HOOK: &str = "[[hooks.PreToolUse]]\n[[hooks.PreToolUse.hooks]]\ntype = \"command\"\ncommand = \"PIXTUOID_SOURCE=codex '/old/pixtuoid-hook'\"\ntimeout = 5\nstatusMessage = \"pixtuoid visualizer\"\n_pixtuoid = true\n";

#[test]
fn codex_connect_registers_the_plugin_and_strips_the_hooks_an_older_pixtuoid_merged() {
    with_fake_hosts(|fake| {
        std::fs::write(
            codex_config(),
            format!("{CODEX_USER_HOOK}{CODEX_LEGACY_HOOK}"),
        )
        .unwrap();
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        let hook = Some(std::env::current_exe().unwrap());
        let r = install_target_from(&CODEX, Some(hooks.clone()), hook.clone()).unwrap();
        assert!(matches!(r.outcome, InstallOutcome::Installed));

        let root = tmp.path().join("marketplace");
        let calls = std::fs::read_to_string(fake.join("calls.log")).unwrap();
        assert!(
            calls.contains(&format!("codex plugin marketplace add {}", root.display()))
                && calls.contains("codex plugin add pixtuoid@pixtuoid"),
            "calls: {calls}"
        );
        let marketplace: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(root.join(".agents/plugins/marketplace.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            marketplace["plugins"][0]["source"],
            serde_json::json!({ "source": "local", "path": "./plugin" })
        );
        let config = std::fs::read_to_string(codex_config()).unwrap();
        assert!(
            config.starts_with(CODEX_USER_HOOK) && !config.contains(SENTINEL_KEY),
            "the user's hook stays byte for byte and ours goes: {config}"
        );
        assert!(has_hooks(&CODEX, Some(hooks.clone())));
        let v = verify_installed(&CODEX, &hooks);
        assert!(v.is_sound(), "{:?}", v.issues);

        // Nothing it writes carries the release, so no upgrade alone changes what
        // Codex copied and runs.
        for f in [root.join("plugin/.codex-plugin/plugin.json"), hooks.clone()] {
            let body = std::fs::read_to_string(&f).unwrap();
            assert!(
                !body.contains(env!("CARGO_PKG_VERSION")),
                "{}: {body}",
                f.display()
            );
        }

        let r2 = install_target_from(&CODEX, Some(hooks), hook).unwrap();
        assert!(matches!(r2.outcome, InstallOutcome::AlreadyUpToDate));
    });
}

#[test]
fn codex_verify_flags_a_disabled_plugin() {
    with_fake_hosts(|_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        install_target_from(
            &CODEX,
            Some(hooks.clone()),
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap();
        let config = std::fs::read_to_string(codex_config()).unwrap();
        std::fs::write(
            codex_config(),
            config.replace("enabled = true", "enabled = false"),
        )
        .unwrap();
        let v = verify_installed(&CODEX, &hooks);
        let off = format!(
            "this pixtuoid's plugin is not installed and enabled in {}",
            CODEX.display_name()
        );
        assert!(v.issues.contains(&off), "{:?}", v.issues);
    });
}

/// Codex runs its cached copy, so a copy that differs from the owned hooks file is
/// what doctor names and what a re-copy fixes.
#[test]
fn codex_doctor_names_a_stale_copy_until_it_is_re_copied() {
    with_fake_hosts(|_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        let hook = Some(std::env::current_exe().unwrap());
        install_target_from(&CODEX, Some(hooks.clone()), hook).unwrap();
        let copy = CODEX
            .host()
            .and_then(target::HostRegistration::copy)
            .unwrap();
        assert!(!(copy.stale)(&hooks).unwrap(), "connect copies the plugin");

        let cached =
            codex_config().with_file_name("plugins/cache/pixtuoid/pixtuoid/local/hooks/hooks.json");
        std::fs::write(&cached, "{}\n").unwrap();
        assert!((copy.stale)(&hooks).unwrap());
        let v = verify_installed(&CODEX, &hooks);
        let older = format!("{} runs an older copy of the plugin", CODEX.display_name());
        assert!(v.issues.contains(&older), "{:?}", v.issues);

        (copy.recopy)().unwrap();
        assert!(!(copy.stale)(&hooks).unwrap());
        assert!(verify_installed(&CODEX, &hooks).is_sound());
    });
}

/// A launch re-copies nothing from a primary that gives back no shim, so doctor
/// promises no re-copy of a torn one: its parse issue is the whole verdict.
#[test]
fn codex_doctor_names_no_stale_copy_of_a_torn_primary() {
    with_fake_hosts(|_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        let hook = Some(std::env::current_exe().unwrap());
        install_target_from(&CODEX, Some(hooks.clone()), hook).unwrap();
        let whole = std::fs::read_to_string(&hooks).unwrap();
        let half = whole.lines().count() / 2;
        let torn: String = whole
            .lines()
            .take(half)
            .map(|l| l.to_owned() + "\n")
            .collect();
        std::fs::write(&hooks, torn).unwrap();
        let v = verify_installed(&CODEX, &hooks);
        assert!(
            v.issues.len() == 1 && v.issues[0].contains("parses as JSON"),
            "{:?}",
            v.issues
        );
    });
}

/// Codex refuses to re-add a marketplace name from another source, so a connect
/// after pixtuoid's config dir moved removes the old one first, and only then.
#[test]
fn codex_connect_re_adds_a_marketplace_codex_records_from_a_moved_root() {
    with_fake_hosts(|fake| {
        let old = tempfile::TempDir::new().unwrap();
        std::fs::write(
            codex_config(),
            format!(
                "[marketplaces.pixtuoid]\nsource_type = 'local'\nsource = '{}'\n",
                old.path().display()
            ),
        )
        .unwrap();
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
        install_target_from(&CODEX, Some(hooks.clone()), hook.clone()).unwrap();
        let removes = || {
            std::fs::read_to_string(fake.join("calls.log"))
                .unwrap()
                .matches("codex plugin marketplace remove pixtuoid")
                .count()
        };
        assert_eq!(removes(), 1);
        install_target_from(&CODEX, Some(hooks), hook).unwrap();
        assert_eq!(removes(), 1, "the same root is re-added in place");
    });
}

/// A host CLI off PATH fails a connect before it touches any file, so the hooks an
/// older pixtuoid merged keep firing and no plugin root is left that no disconnect removes.
#[test]
fn a_connect_without_the_host_cli_leaves_the_legacy_hooks() {
    with_fake_hosts(|fake| {
        std::fs::write(codex_config(), CODEX_LEGACY_HOOK).unwrap();
        std::fs::remove_file(fake.join(if cfg!(windows) { "codex.cmd" } else { "codex" })).unwrap();
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
        let err = temp_env::with_var("PATH", Some(fake), || {
            install_target_from(&CODEX, Some(hooks.clone()), hook).unwrap_err()
        });
        assert!(format!("{err:#}").contains("not on PATH"), "{err:#}");
        assert_eq!(
            std::fs::read_to_string(codex_config()).unwrap(),
            CODEX_LEGACY_HOOK
        );
        assert!(!has_hooks(&CODEX, Some(hooks)));
        assert!(!tmp.path().join("marketplace").exists());
    });
}

/// Each host reads its own state file: absent is not registered, and one it cannot
/// parse is an error rather than a guess, which never quotes the file.
#[test]
fn a_host_state_file_absent_reads_unregistered_and_unparsable_errs() {
    with_fake_hosts(|_| {
        for (t, state, unparsable) in [
            (&CODEX, codex_config(), "key = = \"made-up-key\" [[["),
            (&REASONIX, reasonix_packages(), "{\"key\": made-up-key"),
            (&HERMES, hermes_config(), "plugins: [made-up-key\n"),
        ] {
            let is_registered = || (t.host().unwrap().is_registered)(std::path::Path::new(""));
            assert!(!is_registered().unwrap(), "{}: absent", t.name);
            std::fs::write(&state, unparsable).unwrap();
            let said = format!("{:?}", is_registered().unwrap_err());
            assert!(!said.contains("made-up-key"), "{}: {said}", t.name);
        }
        std::fs::write(
            reasonix_packages(),
            r#"{"version":1,"plugins":[{"name":"other","enabled":true}]}"#,
        )
        .unwrap();
        assert!(!(REASONIX.host().unwrap().is_registered)(std::path::Path::new("")).unwrap());
    });
}

#[test]
fn codex_disconnect_removes_the_plugin_and_its_marketplace_through_codex() {
    with_fake_hosts(|fake| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        install_target_from(
            &CODEX,
            Some(hooks.clone()),
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap();
        let u = uninstall_target(&CODEX, Some(hooks.clone())).unwrap();
        assert!(matches!(u.outcome, UninstallOutcome::Removed));
        assert!(!tmp.path().join("marketplace").exists());
        let removes = |calls: &str| {
            (
                calls
                    .matches("codex plugin remove pixtuoid@pixtuoid")
                    .count(),
                calls
                    .matches("codex plugin marketplace remove pixtuoid")
                    .count(),
            )
        };
        let calls = std::fs::read_to_string(fake.join("calls.log")).unwrap();
        assert_eq!(removes(&calls), (1, 1), "calls: {calls}");

        // Nothing registered now: a second disconnect starts no CLI.
        let u2 = uninstall_target(&CODEX, Some(hooks)).unwrap();
        assert!(matches!(u2.outcome, UninstallOutcome::NothingToRemove));
        let calls = std::fs::read_to_string(fake.join("calls.log")).unwrap();
        assert_eq!(removes(&calls), (1, 1), "calls: {calls}");
    });
}

#[test]
fn codex_disconnect_strips_the_hooks_an_older_pixtuoid_merged_without_a_plugin() {
    with_fake_hosts(|fake| {
        std::fs::write(codex_config(), CODEX_LEGACY_HOOK).unwrap();
        let tmp = tempfile::TempDir::new().unwrap();
        let u = uninstall_target(&CODEX, Some(plugin_hooks_path(tmp.path()))).unwrap();
        assert!(matches!(u.outcome, UninstallOutcome::Removed));
        assert!(
            !std::fs::read_to_string(codex_config())
                .unwrap()
                .contains(SENTINEL_KEY)
        );
        assert!(
            !fake.join("calls.log").exists(),
            "no CLI for nothing registered"
        );
    });
}

#[test]
fn codex_disconnect_without_codex_on_path_leaves_a_registered_plugin() {
    with_fake_hosts(|fake| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        install_target_from(
            &CODEX,
            Some(hooks.clone()),
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap();
        std::fs::remove_file(fake.join(if cfg!(windows) { "codex.cmd" } else { "codex" })).unwrap();
        let u = temp_env::with_var("PATH", Some(fake), || {
            uninstall_target(&CODEX, Some(hooks.clone())).unwrap()
        });
        assert!(u.plugin_left_registered.is_some());
        assert!(
            tmp.path()
                .join("marketplace/.agents/plugins/marketplace.json")
                .exists(),
            "a marketplace Codex still lists keeps its manifest"
        );
    });
}

/// The shim strip runs once the plugin registered, so a registration that fails
/// keeps the hook an older release left firing rather than leave neither.
#[test]
fn codex_connect_fails_when_adding_the_plugin_fails_and_keeps_the_old_hook() {
    with_fake_hosts_failing(Some("codex plugin add pixtuoid@pixtuoid"), |_| {
        std::fs::write(codex_config(), CODEX_LEGACY_HOOK).unwrap();
        let tmp = tempfile::TempDir::new().unwrap();
        let hooks = plugin_hooks_path(tmp.path());
        let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
        assert!(install_target_from(&CODEX, Some(hooks.clone()), hook).is_err());
        assert!(!has_hooks(&CODEX, Some(hooks)));
        let config = std::fs::read_to_string(codex_config()).unwrap();
        assert!(config.starts_with(CODEX_LEGACY_HOOK), "{config}");
    });
}

/// The CLI-config strip needs no CLI, so it runs before a deregister that fails.
#[test]
fn a_failing_deregister_still_takes_the_shim_entries_out() {
    with_fake_hosts_failing(Some("reasonix plugin remove"), |_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let manifest = reasonix_manifest_path(tmp.path());
        let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
        install_target_from(&REASONIX, Some(manifest.clone()), hook).unwrap();
        let settings = (REASONIX.host().unwrap().shim_hooks.as_ref().unwrap().path)().unwrap();
        std::fs::write(
            &settings,
            r#"{"hooks": {"Stop": [{"command": "PIXTUOID_SOURCE=reasonix '/old/pixtuoid-hook'"}]}}"#,
        )
        .unwrap();
        assert!(uninstall_target(&REASONIX, Some(manifest)).is_err());
        let left = std::fs::read_to_string(&settings).unwrap();
        assert!(!left.contains("pixtuoid-hook"), "{left}");
    });
}

/// A reload whose `enable` fails after its `disable` ran leaves the plugin off, which
/// verify reports, and pending until the next reload or connect turns it back on; one
/// whose `disable` fails leaves nothing pending.
#[test]
fn a_half_done_hermes_reload_is_finished_by_the_next() {
    with_fake_hosts(|_| {
        let connect = || {
            install_target_from(&HERMES, None, Some(PathBuf::from("/fake/pixtuoid-hook"))).unwrap()
        };
        connect();
        let host = HERMES.host().unwrap();
        let target::Refresh::Reload(r) = &host.refresh else {
            panic!("hermes reloads");
        };
        let half_done = || {
            temp_env::with_var(
                "FAKE_HOST_FAIL",
                Some("hermes plugins enable pixtuoid"),
                || assert!((r.reload)().is_err()),
            );
        };
        let finished = |by: &str| {
            assert!((host.is_registered)(&hermes_plugin()).unwrap(), "{by}");
            assert!(!(r.pending)().unwrap(), "{by}");
        };
        temp_env::with_var(
            "FAKE_HOST_FAIL",
            Some("hermes plugins disable pixtuoid"),
            || assert!((r.reload)().is_err()),
        );
        assert!(!(r.pending)().unwrap(), "a reload that unloaded nothing");
        half_done();
        assert!(
            !(host.is_registered)(&hermes_plugin()).unwrap(),
            "the plugin is off"
        );
        assert!((r.pending)().unwrap());
        let v = verify_installed(&HERMES, &(HERMES.default_config_path)().unwrap());
        let off = format!(
            "this pixtuoid's plugin is not installed and enabled in {}",
            HERMES.display_name()
        );
        assert!(v.issues.contains(&off), "{:?}", v.issues);
        (r.reload)().unwrap();
        finished("a reload");
        half_done();
        connect();
        finished("a connect");
    });
}

/// A strip that changes nothing never takes the lock, whose `.lock` sidecar would
/// otherwise land beside a config of the CLI's own.
#[test]
fn a_strip_that_changes_nothing_takes_no_lock() {
    let tmp = tempfile::TempDir::new().unwrap();
    let at = tmp.path().join("settings.json");
    std::fs::write(
        &at,
        r#"{"hooks": {"Stop": [{"command": "notify-send done"}]}}"#,
    )
    .unwrap();
    assert!(!strip_managed(merge::strip_shim_json, &at).unwrap());
    assert!(!tmp.path().join("settings.json.lock").exists());
}

/// Codex's and Antigravity's own configs, each with content its strip can't parse.
fn unparsable_cli_configs(
    tmp: &std::path::Path,
) -> [(&'static Target, &'static str, Option<PathBuf>, &'static str); 2] {
    [
        (
            &CODEX,
            "codex",
            Some(plugin_hooks_path(tmp)),
            "{ not = = valid [[[",
        ),
        (&ANTIGRAVITY, "agy", None, "{ not json"),
    ]
}

/// `e` names `own` and, in its parser's words, where in it the parse failed.
fn refuses_naming_where(what: &str, own: &std::path::Path, e: anyhow::Error) {
    let e = format!("{e:#}");
    assert!(
        e.contains(&crate::display_path(own)) && e.contains("at line 1"),
        "{what}: {e}"
    );
}

/// A CLI config the strip can't parse fails the connect before the CLI registers
/// anything or pixtuoid writes a file, so no registration outlives the rolled-back
/// hooks.
#[test]
fn a_connect_over_an_unparsable_cli_config_errs_and_touches_nothing() {
    with_fake_hosts(|fake| {
        let tmp = tempfile::TempDir::new().unwrap();
        for (t, cli, primary, garbage) in unparsable_cli_configs(tmp.path()) {
            let own = (t.host().unwrap().shim_hooks.as_ref().unwrap().path)().unwrap();
            std::fs::create_dir_all(own.parent().unwrap()).unwrap();
            std::fs::write(&own, garbage).unwrap();
            let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
            refuses_naming_where(
                t.name,
                &own,
                install_target_from(t, primary.clone(), hook).unwrap_err(),
            );
            assert_eq!(
                std::fs::read_to_string(&own).unwrap(),
                garbage,
                "{}",
                t.name
            );
            let at = primary_path(t, primary).unwrap();
            assert!(
                !at.parent().unwrap().exists(),
                "{}: {}",
                t.name,
                at.display()
            );
            assert_eq!(calls_of(fake, cli), Vec::<String>::new(), "{}", t.name);
        }
    });
}

/// A disconnect over one fails before its first write, so the plugin stays both
/// registered and whole rather than registered with its hooks stripped.
#[test]
fn a_disconnect_over_an_unparsable_cli_config_errs_and_touches_nothing() {
    with_fake_hosts(|fake| {
        let tmp = tempfile::TempDir::new().unwrap();
        for (t, cli, primary, garbage) in unparsable_cli_configs(tmp.path()) {
            install_target_from(
                t,
                primary.clone(),
                Some(PathBuf::from("/fake/pixtuoid-hook")),
            )
            .unwrap();
            let own = (t.host().unwrap().shim_hooks.as_ref().unwrap().path)().unwrap();
            std::fs::create_dir_all(own.parent().unwrap()).unwrap();
            std::fs::write(&own, garbage).unwrap();
            let at = primary_path(t, primary.clone()).unwrap();
            let hooks = std::fs::read_to_string(&at).unwrap();
            let calls = calls_of(fake, cli);
            refuses_naming_where(t.name, &own, uninstall_target(t, primary).unwrap_err());
            assert_eq!(std::fs::read_to_string(&at).unwrap(), hooks, "{}", t.name);
            assert_eq!(
                std::fs::read_to_string(&own).unwrap(),
                garbage,
                "{}",
                t.name
            );
            assert_eq!(calls_of(fake, cli), calls, "{}", t.name);
        }
    });
}

/// Codex is detected from its own config.toml, never from the plugin pixtuoid
/// writes: an empty Codex home is not Codex, and a connect alone cannot detect it.
#[test]
fn codex_is_detected_from_its_own_config_only() {
    let codex_home = tempfile::TempDir::new().unwrap();
    let xdg = tempfile::TempDir::new().unwrap();
    temp_env::with_vars(
        [
            ("CODEX_HOME", Some(codex_home.path())),
            ("XDG_CONFIG_HOME", Some(xdg.path())),
        ],
        || {
            assert!(!(CODEX.presence_probe)());
            let ours = (CODEX.default_config_path)().unwrap();
            std::fs::create_dir_all(ours.parent().unwrap()).unwrap();
            std::fs::write(&ours, "{}").unwrap();
            assert!(
                !(CODEX.presence_probe)(),
                "the plugin pixtuoid writes says nothing"
            );
            std::fs::write(codex_home.path().join("config.toml"), "").unwrap();
            assert!((CODEX.presence_probe)());
        },
    );
}

/// `<root>/pixtuoid/reasonix-plugin.json` inside `tmp`.
fn reasonix_manifest_path(tmp: &std::path::Path) -> PathBuf {
    tmp.join("root")
        .join("pixtuoid")
        .join("reasonix-plugin.json")
}

#[test]
fn reasonix_connect_links_the_plugin() {
    with_fake_hosts(|fake| {
        let tmp = tempfile::TempDir::new().unwrap();
        let manifest = reasonix_manifest_path(tmp.path());
        let hook = Some(std::env::current_exe().unwrap());
        let r = install_target_from(&REASONIX, Some(manifest.clone()), hook.clone()).unwrap();
        assert!(matches!(r.outcome, InstallOutcome::Installed));

        let calls = std::fs::read_to_string(fake.join("calls.log")).unwrap();
        assert!(
            calls.contains(&format!(
                "reasonix plugin install {} --link --replace --yes",
                manifest.parent().unwrap().display()
            )),
            "calls: {calls}"
        );
        assert!(has_hooks(&REASONIX, Some(manifest.clone())));
        let v = verify_installed(&REASONIX, &manifest);
        assert!(v.is_sound(), "{:?}", v.issues);

        let r2 = install_target_from(&REASONIX, Some(manifest), hook).unwrap();
        assert!(matches!(r2.outcome, InstallOutcome::AlreadyUpToDate));
    });
}

#[test]
fn reasonix_verify_flags_a_disabled_plugin_and_a_moved_one() {
    with_fake_hosts(|_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let manifest = reasonix_manifest_path(tmp.path());
        install_target_from(
            &REASONIX,
            Some(manifest.clone()),
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap();
        let off = format!(
            "this pixtuoid's plugin is not installed and enabled in {}",
            REASONIX.display_name()
        );
        let state = std::fs::read_to_string(reasonix_packages()).unwrap();
        let state: serde_json::Value = serde_json::from_str(&state).unwrap();
        for (key, value) in [
            ("enabled", serde_json::json!(false)),
            (
                "root",
                serde_json::json!(tmp.path().join("old-home/pixtuoid")),
            ),
        ] {
            let mut state = state.clone();
            state["plugins"][0][key] = value;
            std::fs::write(reasonix_packages(), state.to_string()).unwrap();
            let v = verify_installed(&REASONIX, &manifest);
            assert!(v.issues.contains(&off), "{key}: {:?}", v.issues);
        }
    });
}

#[test]
fn reasonix_disconnect_removes_the_plugin_through_reasonix_and_deletes_its_dir() {
    with_fake_hosts(|fake| {
        let tmp = tempfile::TempDir::new().unwrap();
        let manifest = reasonix_manifest_path(tmp.path());
        install_target_from(
            &REASONIX,
            Some(manifest.clone()),
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap();
        let u = uninstall_target(&REASONIX, Some(manifest.clone())).unwrap();
        assert!(matches!(u.outcome, UninstallOutcome::Removed));
        assert!(!tmp.path().join("root").exists());
        let removes = || {
            std::fs::read_to_string(fake.join("calls.log"))
                .unwrap()
                .matches("reasonix plugin remove pixtuoid --yes")
                .count()
        };
        assert_eq!(removes(), 1);

        let u2 = uninstall_target(&REASONIX, Some(manifest)).unwrap();
        assert!(matches!(u2.outcome, UninstallOutcome::NothingToRemove));
        assert_eq!(removes(), 1, "nothing registered starts no CLI");
    });
}

#[test]
fn reasonix_disconnect_without_reasonix_on_path_leaves_a_registered_plugin_loadable() {
    with_fake_hosts(|fake| {
        let tmp = tempfile::TempDir::new().unwrap();
        let manifest = reasonix_manifest_path(tmp.path());
        install_target_from(
            &REASONIX,
            Some(manifest.clone()),
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap();
        std::fs::remove_file(fake.join(if cfg!(windows) {
            "reasonix.cmd"
        } else {
            "reasonix"
        }))
        .unwrap();
        let u = temp_env::with_var("PATH", Some(fake), || {
            uninstall_target(&REASONIX, Some(manifest.clone())).unwrap()
        });
        assert!(u.plugin_left_registered.is_some());
        let left =
            crate::install::reasonix::verify_schema(&std::fs::read_to_string(&manifest).unwrap());
        assert_eq!(
            left.shim,
            verify::ShimRef::Unknown,
            "the linked manifest stays, with no hooks"
        );
    });
}

#[test]
fn reasonix_connect_fails_when_linking_fails_and_leaves_no_hooks() {
    with_fake_hosts_failing(Some("reasonix plugin install"), |_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let manifest = reasonix_manifest_path(tmp.path());
        let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
        assert!(install_target_from(&REASONIX, Some(manifest.clone()), hook).is_err());
        assert!(!has_hooks(&REASONIX, Some(manifest)));
    });
}

#[test]
fn antigravity_connect_writes_and_enables_its_plugin() {
    with_fake_hosts(|fake| {
        let hook = Some(std::env::current_exe().unwrap());
        let r = install_target_from(&ANTIGRAVITY, None, hook).unwrap();
        assert!(matches!(r.outcome, InstallOutcome::Installed));

        assert_eq!(calls_of(fake, "agy"), ["agy plugin enable pixtuoid"]);
        let primary = (ANTIGRAVITY.default_config_path)().unwrap();
        assert!(primary.with_file_name("plugin.json").exists());
        assert!(has_hooks(&ANTIGRAVITY, None));
        let v = verify_installed(&ANTIGRAVITY, &(ANTIGRAVITY.default_config_path)().unwrap());
        assert!(v.is_sound(), "{:?}", v.issues);
    });
}

#[test]
fn a_disconnect_that_cannot_reach_its_cli_names_that_cli() {
    with_fake_hosts(|fake| {
        temp_env::with_var("XDG_CONFIG_HOME", Some(fake), || {
            for t in target::TARGETS {
                let Some(command) = t.host().map(|h| h.cli.command) else {
                    continue;
                };
                let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
                install_target_from(t, None, hook).unwrap();
                let ext = if cfg!(windows) { ".cmd" } else { "" };
                std::fs::remove_file(fake.join(format!("{command}{ext}"))).unwrap();
                let report =
                    temp_env::with_var("PATH", Some(fake), || uninstall_target(t, None).unwrap());
                let left = report.plugin_left_registered.map(|cli| cli.command);
                assert_eq!(left, Some(command));
            }
        });
    });
}

/// `dir` spelled relative to this process's cwd, so a write a refusal lets
/// through still lands in `dir`. A cwd on another drive than `dir` would take
/// the `..` climb elsewhere, hence Unix only.
#[cfg(unix)]
fn relative_into(dir: &std::path::Path) -> PathBuf {
    let cwd = std::env::current_dir().unwrap();
    let climb = cwd
        .components()
        .skip(1)
        .map(|_| std::path::Component::ParentDir);
    climb
        .chain(dir.components().skip(1))
        .map(|c| c.as_os_str().to_owned())
        .collect()
}

#[cfg(unix)]
fn refused_as_relative<T>(what: &str, r: Result<T>) {
    match r {
        Ok(_) => panic!("{what}: a relative path was written"),
        Err(e) => assert!(format!("{e:#}").contains("is relative"), "{what}: {e:#}"),
    }
}

/// Every write entry point of every target refuses a relative primary.
#[cfg(unix)]
#[test]
fn no_target_writes_a_relative_primary() {
    with_fake_hosts(|_| {
        let into = tempfile::TempDir::new().unwrap();
        let rel = relative_into(into.path()).join("primary");
        let hook = || Some(PathBuf::from("/fake/pixtuoid-hook"));
        for &t in target::TARGETS {
            let some = || Some(rel.clone());
            refused_as_relative(t.name, install_target_from(t, some(), hook()));
            refused_as_relative(t.name, uninstall_target(t, some()));
            if t.primary.owned_files().is_some() {
                refused_as_relative(t.name, converge(t, some()));
            }
        }
        assert_eq!(std::fs::read_dir(into.path()).unwrap().count(), 0);
        // The heal runs at every launch, so only a stub it would rewrite refuses.
        for &t in target::TARGETS {
            let Primary::Owned {
                retired: Some(was), ..
            } = t.primary
            else {
                continue;
            };
            assert!(
                !heal_retired_stub(t, Some(rel.clone())).unwrap(),
                "{}",
                t.name
            );
            std::fs::write(into.path().join("primary"), was).unwrap();
            refused_as_relative(t.name, heal_retired_stub(t, Some(rel.clone())));
            assert_eq!(
                std::fs::read_to_string(into.path().join("primary")).unwrap(),
                was
            );
        }
    });
}

/// A relative home override refuses the write it would misplace, whichever of a
/// target's files it moves: grok's primary, a host's own home its commands write
/// (Codex's counts only when it names an existing dir), OpenClaw's plugin dir
/// beside an absolute config. A disconnect refuses before its first write, too.
#[cfg(unix)]
#[test]
fn a_relative_home_override_refuses_every_file_it_moves() {
    with_fake_hosts(|fake| {
        let into = tempfile::TempDir::new().unwrap();
        let rel = relative_into(into.path());
        std::fs::create_dir(into.path().join("codex")).unwrap();
        let primary = tempfile::TempDir::new().unwrap();
        let config = primary.path().join("openclaw.json");
        let hook = || Some(PathBuf::from("/fake/pixtuoid-hook"));
        for (t, vars, at) in [
            (
                &target::GROK,
                vec![("GROK_HOME", Some(rel.join("grok")))],
                None,
            ),
            (
                &CODEX,
                vec![("CODEX_HOME", Some(rel.join("codex")))],
                Some(plugin_hooks_path(primary.path())),
            ),
            (
                &CLAUDE,
                vec![("CLAUDE_CONFIG_DIR", Some(rel.join("claude")))],
                Some(plugin_hooks_path(primary.path())),
            ),
            (
                &REASONIX,
                vec![("REASONIX_HOME", Some(rel.join("rx")))],
                Some(reasonix_manifest_path(primary.path())),
            ),
            (
                &OPENCLAW,
                vec![
                    ("OPENCLAW_STATE_DIR", Some(rel.join("claw"))),
                    ("OPENCLAW_CONFIG_PATH", Some(config.clone())),
                ],
                None,
            ),
        ] {
            temp_env::with_vars(vars, || {
                refused_as_relative(t.name, install_target_from(t, at.clone(), hook()));
                if t.host().is_some() {
                    refused_as_relative(t.name, uninstall_target(t, at));
                }
            });
        }
        assert_eq!(
            std::fs::read_dir(into.path()).unwrap().count(),
            1,
            "only the codex dir the test made"
        );
        for at in [
            config,
            plugin_hooks_path(primary.path()),
            reasonix_manifest_path(primary.path()),
        ] {
            assert!(!at.exists(), "{}", at.display());
        }
        assert!(!fake.join("calls.log").exists(), "no host command ran");
    });
}

/// A connect and a disconnect each remove every entry whose command runs the shim
/// from a host's own hook config, in the shape the release that wrote it used,
/// Claude Code's without the sentinel its own writer drops; a second connect
/// changes nothing, and the user's hook beside it stays.
#[test]
fn connect_and_disconnect_take_every_shim_entry_out_of_the_clis_own_config() {
    with_fake_hosts(|_| {
        let tmp = tempfile::TempDir::new().unwrap();
        let hook = || Some(PathBuf::from("/fake/pixtuoid-hook"));
        let own = |t: &Target| (t.host().unwrap().shim_hooks.as_ref().unwrap().path)().unwrap();
        // Seeds the file, connects twice, then seeds it again and disconnects, checking
        // the file after each against `kept`.
        let round_trip = |t: &Target, primary: Option<PathBuf>, seed: &str, kept: &dyn Fn(&str)| {
            let at = own(t);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(&at, seed).unwrap();
            install_target_from(t, primary.clone(), hook()).unwrap();
            let once = std::fs::read_to_string(&at).unwrap();
            kept(&once);
            install_target_from(t, primary.clone(), hook()).unwrap();
            // Blank lines aside: the fake hermes's reload leaves one per round.
            let lines = |c: &str| {
                c.lines()
                    .filter(|l| !l.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let twice = std::fs::read_to_string(&at).unwrap();
            assert_eq!(lines(&twice), lines(&once), "{}", t.name);
            std::fs::write(&at, seed).unwrap();
            uninstall_target(t, primary).unwrap();
            kept(&std::fs::read_to_string(&at).unwrap());
        };
        let user = serde_json::json!({ "command": "notify-send done" });
        let cc_group = |h| serde_json::json!({ "matcher": ".*", "hooks": [h] });
        for (t, primary, before, after) in [
            (
                &CLAUDE,
                Some(plugin_hooks_path(tmp.path())),
                serde_json::json!({ "hooks": { "Stop": [cc_group(user.clone()), cc_group(serde_json::json!({ "type": "command", "command": "PIXTUOID_SOURCE=claude-code 'pixtuoid-hook'" }))] } }),
                serde_json::json!({ "hooks": { "Stop": [cc_group(user.clone())] } }),
            ),
            (
                &REASONIX,
                Some(reasonix_manifest_path(tmp.path())),
                serde_json::json!({ "hooks": { "Stop": [user.clone(), { SENTINEL_KEY: true, "command": "PIXTUOID_SOURCE=reasonix '/old/pixtuoid-hook'" }] } }),
                serde_json::json!({ "hooks": { "Stop": [user.clone()] } }),
            ),
            (
                &ANTIGRAVITY,
                None,
                serde_json::json!({ "lint": { "Stop": [user.clone()] }, "pixtuoid": { "Stop": [cc_group(serde_json::json!({ "command": "PIXTUOID_SOURCE=antigravity '/old/pixtuoid-hook' --hook-event Stop" }))] } }),
                serde_json::json!({ "lint": { "Stop": [user.clone()] } }),
            ),
        ] {
            round_trip(t, primary, &before.to_string(), &|content| {
                let left: serde_json::Value = serde_json::from_str(content).unwrap();
                for (k, v) in after.as_object().unwrap() {
                    assert_eq!(&left[k], v, "{}", t.name);
                }
                assert!(!content.contains("pixtuoid-hook"), "{}: {content}", t.name);
            });
        }

        let ours =
            "    - command: \"'/old/pixtuoid-hook' --source hermes\"\n      _pixtuoid: true\n";
        let user_yaml =
            "model: gpt\nhooks:\n  pre_tool_call:\n    - command: my-guard.sh   # kept\n";
        round_trip(&HERMES, None, &format!("{user_yaml}{ours}"), &|content| {
            assert!(
                content.starts_with(user_yaml) && !content.contains("pixtuoid-hook"),
                "{content}"
            );
        });

        let seed = format!("{CODEX_USER_HOOK}{CODEX_LEGACY_HOOK}");
        round_trip(
            &CODEX,
            Some(plugin_hooks_path(tmp.path())),
            &seed,
            &|content| {
                assert!(
                    content.starts_with(CODEX_USER_HOOK) && !content.contains("pixtuoid-hook"),
                    "{content}"
                );
            },
        );
    });
}

#[test]
fn antigravity_disconnect_removes_the_plugin_through_agy() {
    with_fake_hosts(|fake| {
        install_target_from(
            &ANTIGRAVITY,
            None,
            Some(PathBuf::from("/fake/pixtuoid-hook")),
        )
        .unwrap();
        std::fs::remove_file(fake.join("calls.log")).unwrap();
        let u = uninstall_target(&ANTIGRAVITY, None).unwrap();
        assert!(matches!(u.outcome, UninstallOutcome::Removed));
        assert_eq!(calls_of(fake, "agy"), ["agy plugin uninstall pixtuoid"]);
        assert!(!(ANTIGRAVITY.default_config_path)().unwrap().exists());
    });
}

#[test]
fn antigravity_reports_what_agy_lists() {
    with_fake_hosts(|fake| {
        let config = (ANTIGRAVITY.default_config_path)().unwrap();
        let is_registered = || (ANTIGRAVITY.host().unwrap().is_registered)(&config);
        assert!(!is_registered().unwrap(), "never connected");
        let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
        install_target_from(&ANTIGRAVITY, None, hook).unwrap();
        assert!(is_registered().unwrap(), "connected");
        let listing = fake.join("agy-plugins");
        for other in [
            r#"[{"name":"pixtuoid","enabled":false}]"#,
            r#"[{"name":"other","enabled":true}]"#,
        ] {
            std::fs::write(&listing, other).unwrap();
            assert!(!is_registered().unwrap(), "{other}");
        }
        std::fs::write(&listing, "not json").unwrap();
        assert!(is_registered().is_err());
        uninstall_target(&ANTIGRAVITY, None).unwrap();
        assert!(!is_registered().unwrap(), "disconnected");
    });
}

/// A launch asks before it draws, so a hung `agy` holds the office no longer
/// than `io::SHORT_RUN_LIMIT`.
#[cfg(unix)]
#[test]
fn antigravity_gives_up_on_an_agy_that_never_answers() {
    with_fake_hosts(|fake| {
        std::fs::write(fake.join("agy"), "#!/bin/sh\nexec sleep 600\n").unwrap();
        let e = (ANTIGRAVITY.host().unwrap().is_registered)(fake).unwrap_err();
        let limit = format!("did not finish within {:?}", io::SHORT_RUN_LIMIT);
        assert!(format!("{e:#}").contains(&limit), "{e:#}");
    });
}

#[test]
fn antigravity_reconnect_rebinds_a_moved_shim() {
    with_fake_hosts(|_| {
        for shim in ["/old/pixtuoid-hook", "/new/pixtuoid-hook"] {
            install_target_from(&ANTIGRAVITY, None, Some(PathBuf::from(shim))).unwrap();
        }
        let hooks = std::fs::read_to_string((ANTIGRAVITY.default_config_path)().unwrap());
        let hooks = hooks.unwrap();
        assert!(
            hooks.contains("/new/pixtuoid-hook") && !hooks.contains("/old/"),
            "{hooks}"
        );
    });
}

#[test]
fn antigravity_connect_fails_when_enabling_fails_and_leaves_no_plugin() {
    with_fake_hosts_failing(Some("agy plugin enable pixtuoid"), |_| {
        let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
        let e = install_target_from(&ANTIGRAVITY, None, hook).unwrap_err();
        assert!(!format!("{e:#}").contains("stays in place"), "{e:#}");
        assert!(!has_hooks(&ANTIGRAVITY, None));
        let primary = (ANTIGRAVITY.default_config_path)().unwrap();
        assert!(!primary.parent().unwrap().exists());
    });
}

#[test]
fn antigravity_reconnect_keeps_a_plugin_it_found_when_enabling_fails() {
    with_fake_hosts_failing(Some("agy plugin enable pixtuoid"), |_| {
        let manifest = (ANTIGRAVITY.default_config_path)()
            .unwrap()
            .with_file_name("plugin.json");
        std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        std::fs::write(&manifest, r#"{"name":"pixtuoid"}"#).unwrap();
        let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
        install_target_from(&ANTIGRAVITY, None, hook).unwrap_err();
        assert!(manifest.exists());
    });
}

/// The plugin where hermes discovers it, under the fake's `HERMES_HOME`: the path
/// a production connect takes.
fn hermes_plugin() -> PathBuf {
    (HERMES.default_config_path)().expect("inside with_fake_hosts")
}

/// What `cli`'s fake was called with.
fn calls_of(fake: &std::path::Path, cli: &str) -> Vec<String> {
    let prefix = format!("{cli} ");
    std::fs::read_to_string(fake.join("calls.log"))
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with(&prefix))
        .map(str::to_owned)
        .collect()
}

#[test]
fn hermes_connect_enables_the_plugin() {
    with_fake_hosts(|fake| {
        let hook = Some(std::env::current_exe().unwrap());
        let r = install_target_from(&HERMES, None, hook).unwrap();
        assert!(matches!(r.outcome, InstallOutcome::Installed));

        assert_eq!(calls_of(fake, "hermes"), ["hermes plugins enable pixtuoid"]);
        let manifest =
            std::fs::read_to_string(hermes_plugin().with_file_name("plugin.yaml")).unwrap();
        assert!(manifest.starts_with("name: pixtuoid\n"), "{manifest}");
        assert!(has_hooks(&HERMES, None));
        let v = verify_installed(&HERMES, &(HERMES.default_config_path)().unwrap());
        assert!(v.is_sound(), "{:?}", v.issues);
    });
}

#[test]
fn hermes_reconnect_reloads_the_plugin_into_a_running_gateway() {
    with_fake_hosts(|fake| {
        let hook = || Some(PathBuf::from("/fake/pixtuoid-hook"));
        install_target_from(&HERMES, None, hook()).unwrap();
        std::fs::remove_file(fake.join("calls.log")).unwrap();
        let r = install_target_from(&HERMES, None, hook()).unwrap();
        assert!(matches!(r.outcome, InstallOutcome::AlreadyUpToDate));
        assert_eq!(
            calls_of(fake, "hermes"),
            [
                "hermes plugins disable pixtuoid",
                "hermes plugins enable pixtuoid"
            ]
        );
        assert!((HERMES.host().unwrap().is_registered)(&hermes_plugin()).unwrap());
    });
}

/// `remove` leaves a running gateway firing the plugin; `disable` unloads it.
#[test]
fn hermes_disconnect_disables_the_plugin_before_removing_it() {
    with_fake_hosts(|fake| {
        install_target_from(&HERMES, None, Some(PathBuf::from("/fake/pixtuoid-hook"))).unwrap();
        std::fs::remove_file(fake.join("calls.log")).unwrap();
        let u = uninstall_target(&HERMES, None).unwrap();
        assert!(matches!(u.outcome, UninstallOutcome::Removed));
        assert!(!hermes_plugin().parent().unwrap().exists());
        assert!(!(HERMES.host().unwrap().is_registered)(&hermes_plugin()).unwrap());
        assert_eq!(
            calls_of(fake, "hermes"),
            [
                "hermes plugins disable pixtuoid",
                "hermes plugins remove pixtuoid"
            ]
        );

        let u2 = uninstall_target(&HERMES, None).unwrap();
        assert!(matches!(u2.outcome, UninstallOutcome::NothingToRemove));
        assert_eq!(
            calls_of(fake, "hermes").len(),
            2,
            "nothing registered starts no CLI"
        );
    });
}

#[test]
fn hermes_disconnect_without_hermes_on_path_leaves_a_registered_plugin_inert() {
    with_fake_hosts(|fake| {
        install_target_from(&HERMES, None, Some(PathBuf::from("/fake/pixtuoid-hook"))).unwrap();
        std::fs::remove_file(fake.join(if cfg!(windows) {
            "hermes.cmd"
        } else {
            "hermes"
        }))
        .unwrap();
        let u = temp_env::with_var("PATH", Some(fake), || {
            uninstall_target(&HERMES, None).unwrap()
        });
        assert!(u.plugin_left_registered.is_some());
        assert_eq!(
            std::fs::read_to_string(hermes_plugin()).unwrap(),
            crate::install::hermes::REMOVED_STUB,
            "the enabled plugin stays loadable and forwards nothing"
        );
    });
}

#[test]
fn hermes_connect_fails_when_enabling_fails_and_leaves_the_plugin_dir_as_it_found_it() {
    for prior in [None, Some(crate::install::hermes::REMOVED_STUB)] {
        with_fake_hosts_failing(Some("hermes plugins enable pixtuoid"), |fake| {
            let plugin = hermes_plugin();
            if let Some(prior) = prior {
                std::fs::create_dir_all(plugin.parent().unwrap()).unwrap();
                std::fs::write(&plugin, prior).unwrap();
            }
            let hook = Some(PathBuf::from("/fake/pixtuoid-hook"));
            let e = install_target_from(&HERMES, None, hook).unwrap_err();
            assert_eq!(
                calls_of(fake, "hermes"),
                ["hermes plugins enable pixtuoid"],
                "only a lost race is proposed again"
            );
            assert!(!format!("{e:#}").contains("stays in place"), "{e:#}");
            assert!(!has_hooks(&HERMES, None));
            assert!(!plugin.with_file_name("plugin.yaml").exists());
            assert_eq!(std::fs::read_to_string(&plugin).ok().as_deref(), prior);
            if prior.is_none() {
                assert!(!plugin.parent().unwrap().exists());
            }
        });
    }
}

/// Each name makes `hermes_home` return `HermesHomeUnresolved::NoProfile`, so a connect writes
/// nothing and a disconnect removes nothing.
#[test]
fn a_chosen_hermes_profile_that_does_not_exist_is_refused_before_any_write() {
    for chosen in ["coder", "../other"] {
        with_fake_hosts(|fake| {
            let hook = || Some(PathBuf::from("/fake/pixtuoid-hook"));
            let home = fake.join("hermes-home");
            let (profiles, other) = (home.join("profiles"), home.join("other"));
            std::fs::create_dir(&profiles).unwrap();
            std::fs::create_dir(&other).unwrap();
            let others_plugin = temp_env::with_var("HERMES_HOME", Some(&other), || {
                install_target_from(&HERMES, None, hook()).unwrap();
                hermes_plugin()
            });
            std::fs::remove_file(fake.join("calls.log")).unwrap();

            std::fs::write(home.join("active_profile"), chosen).unwrap();
            for refused in [
                install_target_from(&HERMES, None, hook()).map(drop),
                uninstall_target(&HERMES, None).map(drop),
            ] {
                let e = format!("{:#}", refused.unwrap_err());
                assert!(e.contains(chosen), "{e}");
            }
            assert_eq!(std::fs::read_dir(&profiles).unwrap().count(), 0);
            assert!(has_hooks(&HERMES, Some(others_plugin)));
            assert!(calls_of(fake, "hermes").is_empty());
            assert!((HERMES.presence_probe)(), "Hermes itself is there");
        });
    }
}

/// An enable or disable that lost to another selection writer published nothing,
/// so it is proposed again up to `SELECTION_ATTEMPTS`; past it the race is the error.
#[test]
fn a_hermes_selection_write_that_lost_a_race_is_proposed_again() {
    let attempts = crate::install::hermes::SELECTION_ATTEMPTS;
    let races = |n: u32, f: &dyn Fn()| {
        temp_env::with_var("FAKE_HERMES_RACES", Some(n.to_string()), f);
    };
    let each = |action: &str| vec![format!("hermes plugins {action} pixtuoid"); attempts as usize];
    let hook = || Some(PathBuf::from("/fake/pixtuoid-hook"));
    with_fake_hosts(|fake| {
        let host = HERMES.host().unwrap();
        let target::Refresh::Reload(r) = &host.refresh else {
            panic!("hermes reloads");
        };
        let calls = || {
            let calls = calls_of(fake, "hermes");
            std::fs::remove_file(fake.join("calls.log")).unwrap();
            std::fs::remove_dir_all(fake.join("races")).unwrap();
            calls
        };
        races(attempts - 1, &|| {
            install_target_from(&HERMES, None, hook()).unwrap();
        });
        assert!((host.is_registered)(&hermes_plugin()).unwrap());
        assert_eq!(calls(), each("enable"), "a connect");
        races(attempts - 1, &|| {
            install_target_from(&HERMES, None, hook()).unwrap();
        });
        assert!((host.is_registered)(&hermes_plugin()).unwrap());
        assert!(!(r.pending)().unwrap());
        assert_eq!(
            calls(),
            [each("disable"), each("enable")].concat(),
            "a reconnect's reload"
        );
        races(attempts - 1, &|| {
            uninstall_target(&HERMES, None).unwrap();
        });
        let mut disconnect = each("disable");
        disconnect.push("hermes plugins remove pixtuoid".to_owned());
        assert_eq!(calls(), disconnect, "a disconnect");
    });
    with_fake_hosts(|fake| {
        races(attempts, &|| {
            let e = install_target_from(&HERMES, None, hook()).unwrap_err();
            assert!(format!("{e:#}").contains("SelectionRaced"), "{e:#}");
        });
        assert_eq!(calls_of(fake, "hermes"), each("enable"));
    });
}

fn rewritten_paths(done: &Converged) -> Vec<PathBuf> {
    done.rewritten.iter().map(|(p, _)| p.clone()).collect()
}

/// Redirects every CLI state resolver an owned file renders under (OpenClaw's plugin
/// dir, dsh's plugin file) at temp dirs for `f`, so no test writes a real plugin.
fn with_owned_homes<R>(f: impl FnOnce() -> R) -> R {
    let oc_home = tempfile::TempDir::new().unwrap();
    let dsh_home = tempfile::TempDir::new().unwrap();
    temp_env::with_vars(
        [
            ("OPENCLAW_STATE_DIR", Some(oc_home.path())),
            ("DSH_HOME", Some(dsh_home.path())),
        ],
        f,
    )
}

/// `owned_state` and `converge` re-render with the shim an install baked, read back out
/// of the FIRST owned file — so that read must round-trip every hook shape a target
/// writes: an explicit path, a PATH-resolved bare name, a path with a space.
#[test]
fn every_owned_set_re_renders_byte_identical_from_the_shim_its_first_file_bakes() {
    with_owned_homes(|| {
        let shims = [
            abs_fixture("/opt/a dir/pixtuoid-hook", r"C:\a dir\pixtuoid-hook.exe"),
            abs_fixture("/opt/bin/pixtuoid-hook", r"C:\bin\pixtuoid-hook.exe"),
        ];
        let primary = std::env::temp_dir().join("primary");
        let mut covered = 0;
        for t in target::TARGETS {
            let Some(files) = t.primary.owned_files() else {
                continue;
            };
            for shim in &shims {
                for explicit in [true, false] {
                    let hook = (t.hook_command)(shim, explicit)
                        .unwrap_or_else(|e| panic!("{}: {e:#}", t.name));
                    let rendered = files.render(&primary, &hook).unwrap();
                    let back = files.installed_shim(&rendered[0].1);
                    let rehooked = rehook(t.hook_command, &back)
                        .unwrap()
                        .expect("a rendered file gives back its shim");
                    assert_eq!(
                        files.render(&primary, &rehooked).unwrap(),
                        rendered,
                        "{} ({shim:?}, explicit: {explicit})",
                        t.name
                    );
                }
            }
            covered += 1;
        }
        assert!(
            covered > 0,
            "no target owns a file — did the registry change?"
        );
    });
}

/// The verdict is EXACT: any byte an installed file holds that this binary's render
/// with the same shim does not — a comment, a trailing newline — reads `Differs`.
#[test]
fn owned_state_is_current_after_install_and_differs_after_any_byte_edit() {
    with_owned_homes(|| {
        with_fake_hosts(|_| {
            for t in target::TARGETS {
                let Some(files) = t.primary.owned_files() else {
                    continue;
                };
                let tmp = tempfile::TempDir::new().unwrap();
                let cfg = plugin_hooks_path(tmp.path());
                install_target_from(
                    t,
                    Some(cfg.clone()),
                    Some(PathBuf::from("/fake/pixtuoid-hook")),
                )
                .unwrap();
                let state =
                    owned_state(files, t.hook_command, &cfg, std::convert::identity).unwrap();
                assert!(
                    matches!(state, OwnedState::Current),
                    "{}: {state:?}",
                    t.name
                );

                let entry = files.render(&cfg, io::HOOK_BIN).unwrap().remove(0).0;
                let body = io::read_config(&entry).unwrap();
                std::fs::write(&entry, drift_edit(&entry, &body)).unwrap();
                match owned_state(files, t.hook_command, &cfg, std::convert::identity).unwrap() {
                    OwnedState::Differs(d) => assert_eq!(
                        d.iter().map(|(p, _)| p).collect::<Vec<_>>(),
                        [&entry],
                        "{}",
                        t.name
                    ),
                    other => panic!("{}: a one-byte edit read {other:?}", t.name),
                }

                std::fs::write(&entry, "").unwrap();
                let state =
                    owned_state(files, t.hook_command, &cfg, std::convert::identity).unwrap();
                assert!(
                    matches!(state, OwnedState::Unknown),
                    "{}: {state:?}",
                    t.name
                );
            }
        })
    });
}

/// A drift edit to an owned file: a whole-line comment wherever the format has one,
/// a trailing newline in JSON, which has none.
fn drift_edit(p: &std::path::Path, body: &str) -> String {
    if p.extension().is_some_and(|e| e == "json") {
        format!("{body}\n")
    } else {
        format!("// a comment no release shipped\n{body}")
    }
}

/// `(inode, mtime)` on Unix, `mtime` elsewhere: what a rewrite always changes.
fn write_stamp(p: &std::path::Path) -> (u64, std::time::SystemTime) {
    let m = std::fs::metadata(p).unwrap();
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&m);
    #[cfg(not(unix))]
    let ino = 0;
    (ino, m.modified().unwrap())
}

/// Convergence rewrites only what differs, with the shim the install baked, and
/// never touches the config a target merges into: a current install keeps its
/// inode and mtime, a stale file comes back exactly as connect wrote it however
/// `PIXTUOID_HOOK` is set now, and the user's own config edit survives byte for byte.
#[test]
fn converge_rewrites_only_stale_owned_files_with_the_installed_shim() {
    with_owned_homes(|| {
        with_fake_hosts(|fake| {
            let host_calls = || std::fs::read_to_string(fake.join("calls.log")).unwrap_or_default();
            for t in target::TARGETS {
                let Some(files) = t.primary.owned_files() else {
                    continue;
                };
                let tmp = tempfile::TempDir::new().unwrap();
                let cfg = plugin_hooks_path(tmp.path());
                let shim = std::env::current_exe().unwrap();
                install_target_from(t, Some(cfg.clone()), Some(shim)).unwrap();
                let calls = host_calls();
                let entry = files.render(&cfg, io::HOOK_BIN).unwrap().remove(0).0;
                let installed = io::read_config(&entry).unwrap();

                let stamp = write_stamp(&entry);
                assert!(
                    converge(t, Some(cfg.clone()))
                        .unwrap()
                        .unwrap()
                        .rewritten
                        .is_empty(),
                    "{}",
                    t.name
                );
                assert_eq!(
                    write_stamp(&entry),
                    stamp,
                    "{}: a current file was rewritten",
                    t.name
                );

                std::fs::write(&entry, format!("{installed}\n")).unwrap();
                let user_config = matches!(t.primary, Primary::Config { .. }).then(|| {
                    let edited = format!("{}\n", io::read_config(&cfg).unwrap());
                    std::fs::write(&cfg, &edited).unwrap();
                    edited
                });
                let other = abs_fixture("/opt/two/pixtuoid-hook", r"C:\two\pixtuoid-hook.exe");
                let rewritten = temp_env::with_var(io::HOOK_OVERRIDE_ENV, Some(&other), || {
                    converge(t, Some(cfg.clone())).unwrap().unwrap().rewritten
                });
                assert_eq!(
                    rewritten,
                    [(entry.clone(), format!("{installed}\n"))],
                    "{}: it keeps what it replaced",
                    t.name
                );
                assert_eq!(io::read_config(&entry).unwrap(), installed, "{}", t.name);
                assert_eq!(
                    host_calls(),
                    calls,
                    "{}: converge ran the host's CLI",
                    t.name
                );
                if let Some(edited) = user_config {
                    assert_eq!(
                        io::read_config(&cfg).unwrap(),
                        edited,
                        "{}: config touched",
                        t.name
                    );
                }
            }
        })
    });
}

/// Runs `f` with the folder of a shim a connect locates.
fn with_a_shim_on_path<R>(f: impl FnOnce(&std::path::Path) -> R) -> R {
    let bin = tempfile::TempDir::new().unwrap();
    let shim = bin.path().join(io::hook_sibling_name());
    std::fs::write(&shim, "").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let env = [
        ("PATH", Some(fake_on_path(bin.path(), &[]))),
        (io::HOOK_OVERRIDE_ENV, None),
    ];
    temp_env::with_vars(env, || f(bin.path()))
}

#[cfg(unix)]
#[test]
fn a_relative_path_entry_never_finds_the_bare_shim() {
    with_a_shim_on_path(|bin| {
        let found = |path: &[&std::path::Path]| {
            let env = [
                ("PATH", std::env::join_paths(path).unwrap()),
                ("HOME", bin.parent().unwrap().into()),
            ];
            temp_env::with_vars(env.map(|(k, v)| (k, Some(v))), io::hook_on_path)
        };
        let from_home = std::path::Path::new("~").join(bin.file_name().unwrap());
        for entry in [relative_into(bin), from_home] {
            assert_eq!(found(&[&entry]), None, "{entry:?}");
            assert_eq!(found(&[&entry, bin]), Some(bin.join(io::HOOK_BIN)));
        }
    });
}

#[test]
fn converge_bakes_the_located_shim_once_the_installed_one_is_gone() {
    with_owned_homes(|| {
        with_fake_hosts(|_| {
            with_a_shim_on_path(|bin| {
                let here = located_shim().unwrap();
                assert_eq!(here.parent(), Some(bin));
                let gone = bin.join("gone").join(io::hook_sibling_name());
                for t in target::TARGETS {
                    let Some(files) = t.primary.owned_files() else {
                        continue;
                    };
                    let tmp = tempfile::TempDir::new().unwrap();
                    let cfg = plugin_hooks_path(tmp.path());
                    install_target_from(t, Some(cfg.clone()), Some(gone.clone())).unwrap();
                    converge(t, Some(cfg.clone())).unwrap();
                    let entry = files.render(&cfg, io::HOOK_BIN).unwrap().remove(0).0;
                    assert_eq!(
                        files.installed_shim(&io::read_config(&entry).unwrap()),
                        verify::ShimRef::Absolute(here.clone()),
                        "{}",
                        t.name
                    );
                }
            })
        })
    });
}

/// A connect bakes an override that names no file yet, even one no file can
/// have; a launch re-points it at the located shim.
#[test]
fn converge_re_points_a_path_no_file_can_have() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = plugin_hooks_path(tmp.path());
    let too_long = format!("/{}", "x".repeat(300));
    let bad_name = abs_fixture(&too_long, r"C:\Jane|Doe\pixtuoid-hook.exe");
    let a_file = tmp.path().join("pixtuoid");
    std::fs::write(&a_file, "").unwrap();
    let files = CLAUDE_FILE.primary.owned_files().unwrap();
    let baked = || match files.installed_shim(&io::read_config(&cfg).unwrap()) {
        verify::ShimRef::Absolute(p) => p,
        other => panic!("{other:?}"),
    };
    with_a_shim_on_path(|_| {
        for chosen in [bad_name, a_file.join(io::hook_sibling_name())] {
            install_target_from(&CLAUDE_FILE, Some(cfg.clone()), Some(chosen)).unwrap();
            let installed = baked();
            converge(&CLAUDE_FILE, Some(cfg.clone())).unwrap();
            assert_eq!(baked(), located_shim().unwrap(), "{installed:?}");
        }
    });
}

/// With nothing at the installed path and nothing a connect would find, a launch has no
/// shim to bake: it leaves a stale file as it is, not renewed with a dead path.
#[test]
fn converge_writes_nothing_when_no_shim_is_there_to_bake() {
    with_owned_homes(|| {
        with_fake_hosts(|_| {
            let empty = tempfile::TempDir::new().unwrap();
            let gone = empty.path().join(io::hook_sibling_name());
            for t in target::TARGETS {
                let Some(files) = t.primary.owned_files() else {
                    continue;
                };
                let tmp = tempfile::TempDir::new().unwrap();
                let cfg = plugin_hooks_path(tmp.path());
                install_target_from(t, Some(cfg.clone()), Some(gone.clone())).unwrap();
                let entry = files.render(&cfg, io::HOOK_BIN).unwrap().remove(0).0;
                let stale = drift_edit(&entry, &io::read_config(&entry).unwrap());
                std::fs::write(&entry, &stale).unwrap();
                // The override a connect obeys, naming nothing either.
                for chosen in [None, Some(empty.path().join("chosen").into_os_string())] {
                    let env = [
                        ("PATH", Some(empty.path().as_os_str().to_owned())),
                        (io::HOOK_OVERRIDE_ENV, chosen),
                    ];
                    temp_env::with_vars(env, || {
                        let done = converge(t, Some(cfg.clone())).unwrap();
                        assert!(done.is_none(), "{}: {done:?}", t.name);
                    });
                    assert_eq!(io::read_config(&entry).unwrap(), stale, "{}", t.name);
                }
            }
        })
    });
}

/// A path that can't be read may hold the shim, so nothing re-points it.
#[cfg(unix)]
#[test]
fn converge_keeps_an_installed_shim_it_only_cannot_read() {
    with_a_shim_on_path(|bin| {
        // A symlink to itself fails every stat of it, root's too.
        let unreadable = bin.join("loop");
        std::os::unix::fs::symlink(&unreadable, &unreadable).unwrap();
        assert!(unreadable.try_exists().is_err());
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = plugin_hooks_path(tmp.path());
        let logged = crate::test_capture::capture(|| {
            install_target_from(&CLAUDE_FILE, Some(cfg.clone()), Some(unreadable)).unwrap();
        });
        assert!(!logged.contains("does not exist yet"), "{logged}");
        let installed = io::read_config(&cfg).unwrap();
        std::fs::write(&cfg, drift_edit(&cfg, &installed)).unwrap();
        converge(&CLAUDE_FILE, Some(cfg.clone())).unwrap();
        assert_eq!(io::read_config(&cfg).unwrap(), installed);
        let v = verify_installed(&CLAUDE_FILE, &cfg);
        let [issue] = &v.issues[..] else {
            panic!("{:?}", v.issues)
        };
        assert!(issue.starts_with("shim binary unreadable: "), "{issue}");
    });
}

/// A gone shim is one fact, though the files a launch would write name another one, and
/// a file that differs otherwise is a second.
#[test]
fn verify_target_reports_a_gone_shim_as_missing_not_as_drift() {
    with_owned_homes(|| {
        with_fake_hosts(|_| {
            with_a_shim_on_path(|bin| {
                let gone = bin.join("gone").join(io::hook_sibling_name());
                let missing = format!("shim binary missing: {}", crate::display_path(&gone));
                for t in target::TARGETS {
                    let Some(files) = t.primary.owned_files() else {
                        continue;
                    };
                    let tmp = tempfile::TempDir::new().unwrap();
                    let cfg = plugin_hooks_path(tmp.path());
                    install_target_from(t, Some(cfg.clone()), Some(gone.clone())).unwrap();
                    let of_the_files = || -> Vec<String> {
                        let issues = verify_installed(t, &cfg).issues.into_iter();
                        issues
                            .filter(|i| i.contains("shim") || i.contains("differs from the plugin"))
                            .collect()
                    };
                    assert_eq!(of_the_files(), [missing.as_str()], "{}", t.name);
                    let entry = files.render(&cfg, io::HOOK_BIN).unwrap().remove(0).0;
                    let edited = drift_edit(&entry, &io::read_config(&entry).unwrap());
                    std::fs::write(&entry, edited).unwrap();
                    let differs = format!(
                        "{} differs from the plugin this pixtuoid ships",
                        crate::display_path(&entry)
                    );
                    assert_eq!(of_the_files(), [missing.clone(), differs], "{}", t.name);
                }
            })
        })
    });
}

/// A user who disabled the plugin through OpenClaw's own CLI keeps it disabled:
/// convergence writes the plugin dir, never openclaw.json.
#[test]
fn converge_never_re_enables_an_openclaw_plugin_the_user_disabled() {
    with_owned_homes(|| {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("openclaw.json");
        install_target_from(
            &OPENCLAW,
            Some(cfg.clone()),
            Some(std::env::current_exe().unwrap()),
        )
        .unwrap();
        let disabled = io::read_config(&cfg)
            .unwrap()
            .replace("\"enabled\": true", "\"enabled\": false");
        std::fs::write(&cfg, &disabled).unwrap();
        let files = OPENCLAW.primary.owned_files().unwrap();
        let entry = files.render(&cfg, io::HOOK_BIN).unwrap().remove(0).0;
        std::fs::write(
            &entry,
            format!(
                "// an older plugin\nconst HOOK_PATH = {};\n",
                serde_json::json!(std::env::current_exe().unwrap())
            ),
        )
        .unwrap();

        assert_eq!(
            rewritten_paths(&converge(&OPENCLAW, Some(cfg.clone())).unwrap().unwrap()),
            [entry]
        );
        assert_eq!(io::read_config(&cfg).unwrap(), disabled);
    });
}

/// A file another pixtuoid holds the lock on is left alone and reported, while the
/// target's other files still converge: OpenClaw's `index.js` refreshed with its
/// `package.json` locked must still reach the launch's restart notice.
#[test]
fn converge_skips_a_locked_file_and_still_reports_the_rest() {
    with_owned_homes(|| {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("openclaw.json");
        install_target_from(
            &OPENCLAW,
            Some(cfg.clone()),
            Some(std::env::current_exe().unwrap()),
        )
        .unwrap();
        let files = (OPENCLAW.primary.owned_files().unwrap())
            .render(&cfg, io::HOOK_BIN)
            .unwrap();
        let (entry, locked) = (files[0].0.clone(), files[2].0.clone());
        for p in [&entry, &locked] {
            let body = io::read_config(p).unwrap();
            std::fs::write(p, format!("{body}\n")).unwrap();
        }
        let stale = io::read_config(&locked).unwrap();

        let _held = io::lock_config(&locked).unwrap();
        let done = converge(&OPENCLAW, Some(cfg.clone())).unwrap().unwrap();
        assert_eq!(rewritten_paths(&done), [entry]);
        assert_eq!(
            done.failed.iter().map(|(p, _)| p).collect::<Vec<_>>(),
            [&locked]
        );
        assert_eq!(io::read_config(&locked).unwrap(), stale);
    });
}

/// A convergence refuses a relative plugin dir as a connect does, though the
/// primary it re-renders from is absolute.
#[cfg(unix)]
#[test]
fn converge_refuses_a_relative_plugin_dir() {
    with_owned_homes(|| {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("openclaw.json");
        install_target_from(
            &OPENCLAW,
            Some(cfg.clone()),
            Some(std::env::current_exe().unwrap()),
        )
        .unwrap();
        let entry = (OPENCLAW.primary.owned_files().unwrap())
            .render(&cfg, io::HOOK_BIN)
            .unwrap()[0]
            .0
            .clone();
        let stale = format!("{}\n", io::read_config(&entry).unwrap());
        std::fs::write(&entry, &stale).unwrap();
        let state = PathBuf::from(std::env::var_os("OPENCLAW_STATE_DIR").unwrap());

        temp_env::with_var("OPENCLAW_STATE_DIR", Some(relative_into(&state)), || {
            let done = converge(&OPENCLAW, Some(cfg.clone())).unwrap().unwrap();
            assert!(done.rewritten.is_empty());
            let [(_, e)] = &done.failed[..] else {
                panic!("{:?}", done.failed)
            };
            assert!(format!("{e:#}").contains("is relative"), "{e:#}");
        });
        assert_eq!(io::read_config(&entry).unwrap(), stale);
    });
}

/// An older pixtuoid's hooks.json, two registrations short, is rewritten whole by a
/// re-install: the owned primary is compared with this binary's render, not merged.
#[test]
fn reinstall_adds_newly_registered_events_to_an_older_claude_hooks_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("hooks.json");
    let hook = || Some(PathBuf::from("/fake/pixtuoid-hook"));
    install_target_from(&CLAUDE_FILE, Some(cfg.clone()), hook()).unwrap();
    let mut older: serde_json::Value =
        serde_json::from_str(&io::read_config(&cfg).unwrap()).unwrap();
    for ev in ["SubagentStart", "PostModelSwitch"] {
        older["hooks"].as_object_mut().unwrap().remove(ev);
    }
    std::fs::write(&cfg, serde_json::to_string_pretty(&older).unwrap()).unwrap();

    let r = install_target_from(&CLAUDE_FILE, Some(cfg.clone()), hook()).unwrap();
    assert!(matches!(r.outcome, InstallOutcome::Installed));
    let v: serde_json::Value = serde_json::from_str(&io::read_config(&cfg).unwrap()).unwrap();
    for ev in crate::install::claude::EVENTS {
        assert!(
            v["hooks"][*ev][0]["hooks"][0]["command"].is_string(),
            "event {ev} must be installed after the upgrade re-run"
        );
    }
}

/// A moved shim is re-baked into every owned primary: its re-install compares the
/// file with this binary's render at the new path, never a sentinel.
#[test]
fn reinstall_re_bakes_a_moved_shim_into_every_owned_primary() {
    with_fake_hosts(|_| {
        let mut covered = 0;
        for &t in target::TARGETS {
            let Primary::Owned { render, .. } = t.primary else {
                continue;
            };
            let tmp = tempfile::TempDir::new().unwrap();
            let cfg = plugin_hooks_path(tmp.path());
            let moved = abs_fixture("/opt/b/pixtuoid-hook", r"C:\b\pixtuoid-hook.exe");
            let first = abs_fixture("/opt/a/pixtuoid-hook", r"C:\a\pixtuoid-hook.exe");
            install_target_from(t, Some(cfg.clone()), Some(first)).unwrap();
            let r = install_target_from(t, Some(cfg.clone()), Some(moved.clone())).unwrap();
            assert!(matches!(r.outcome, InstallOutcome::Installed), "{}", t.name);
            let want = render(&(t.hook_command)(&moved, true).unwrap()).unwrap();
            assert_eq!(io::read_config(&cfg).unwrap(), want, "{}", t.name);
            covered += 1;
        }
        assert!(
            covered > 0,
            "no target owns its primary — did the registry change?"
        );
    });
}

/// A disconnected owned primary holds a stub with no shim to read back, so a launch
/// that converges it anyway (a stale connected set) leaves the stub alone.
#[test]
fn converge_leaves_a_disconnected_owned_primary_alone() {
    with_fake_hosts(|_| {
        for &t in target::TARGETS {
            if !matches!(t.primary, Primary::Owned { .. }) {
                continue;
            }
            let tmp = tempfile::TempDir::new().unwrap();
            let cfg = plugin_hooks_path(tmp.path());
            install_target_from(
                t,
                Some(cfg.clone()),
                Some(PathBuf::from("/fake/pixtuoid-hook")),
            )
            .unwrap();
            uninstall_target(t, Some(cfg.clone())).unwrap();
            let stub = io::read_config(&cfg).unwrap();
            assert!(
                converge(t, Some(cfg.clone())).unwrap().is_none(),
                "{}",
                t.name
            );
            assert_eq!(io::read_config(&cfg).unwrap(), stub, "{}", t.name);
        }
    });
}

/// The file that bakes the shim is what convergence re-renders from: a sibling gone
/// missing is written back, but with the entry gone there is no shim to bake, so
/// nothing is written and the reconnect doctor names is the repair.
#[test]
fn converge_heals_a_missing_sibling_but_not_a_missing_entry() {
    with_owned_homes(|| {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("openclaw.json");
        install_target_from(
            &OPENCLAW,
            Some(cfg.clone()),
            Some(std::env::current_exe().unwrap()),
        )
        .unwrap();
        let files = (OPENCLAW.primary.owned_files().unwrap())
            .render(&cfg, io::HOOK_BIN)
            .unwrap();
        let (entry, sibling) = (&files[0].0, &files[1].0);

        std::fs::remove_file(sibling).unwrap();
        assert_eq!(
            rewritten_paths(&converge(&OPENCLAW, Some(cfg.clone())).unwrap().unwrap()),
            std::slice::from_ref(sibling)
        );
        assert!(sibling.exists());

        std::fs::remove_file(entry).unwrap();
        std::fs::write(sibling, "{}").unwrap();
        assert!(converge(&OPENCLAW, Some(cfg.clone())).unwrap().is_none());
        assert!(!entry.exists());
    });
}

/// A beside entry that no longer gives back a shim (truncated, hand-edited) is HARD:
/// a launch cannot re-render it, so only a reconnect brings the plugin back.
#[test]
fn verify_target_hard_flags_a_beside_entry_with_no_readable_shim() {
    with_owned_homes(|| {
        let mut covered = 0;
        for &t in target::TARGETS {
            let Some(render) = beside_of(t) else {
                continue;
            };
            let tmp = tempfile::TempDir::new().unwrap();
            let cfg = tmp.path().join("config");
            install_target_from(
                t,
                Some(cfg.clone()),
                Some(PathBuf::from("/fake/pixtuoid-hook")),
            )
            .unwrap();
            let entry = render(io::HOOK_BIN).unwrap().remove(0).0;
            std::fs::write(&entry, "").unwrap();
            let v = verify_installed(t, &cfg);
            let unread = format!(
                "could not read the baked shim path from {}",
                crate::display_path(&entry)
            );
            assert!(v.issues.contains(&unread), "{}: {:?}", t.name, v.issues);
            covered += 1;
        }
        assert!(
            covered > 0,
            "no target has beside files — did the registry change?"
        );
    });
}

/// A deleted sibling is a missing artifact, not drift: the launch writes it back,
/// so doctor must not also call it a file that "differs".
#[test]
fn verify_target_reports_a_deleted_sibling_as_missing_not_as_drift() {
    with_owned_homes(|| {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("openclaw.json");
        let shim = std::env::current_exe().unwrap();
        install_target_from(&OPENCLAW, Some(cfg.clone()), Some(shim)).unwrap();
        let sibling = OPENCLAW
            .primary
            .owned_files()
            .unwrap()
            .render(&cfg, io::HOOK_BIN)
            .unwrap()
            .remove(1)
            .0;
        std::fs::remove_file(&sibling).unwrap();
        let v = verify_installed(&OPENCLAW, &cfg);
        let name = sibling.file_name().unwrap().to_string_lossy();
        assert!(
            v.issues
                .iter()
                .any(|i| i.contains("plugin artifact missing") && i.contains(&*name)),
            "{:?}",
            v.issues
        );
        assert!(
            !v.issues
                .iter()
                .any(|i| i.contains("differs from the plugin")),
            "{:?}",
            v.issues
        );
    });
}
