#[test]
fn audio_resolve_clamps_and_defaults() {
    let cfg = AppConfig::default();
    let a = resolve_audio(&cfg);
    assert!(a.muted, "audio starts muted (strictly opt-in via m)");
    assert_eq!(a.volume, 100);

    let mut cfg = AppConfig {
        audio: Some(AudioConfigRaw {
            muted: Some(false),
            volume: Some(-0.5),
        }),
        ..Default::default()
    };
    let a = resolve_audio(&cfg);
    assert!(!a.muted);
    assert_eq!(a.volume, 0, "negative volume clamps up");
    cfg.audio = Some(AudioConfigRaw {
        muted: Some(false),
        volume: Some(1.5),
    });
    assert_eq!(resolve_audio(&cfg).volume, 100, "over-1 clamps down");
    cfg.audio = Some(AudioConfigRaw {
        muted: Some(false),
        volume: None,
    });
    assert_eq!(resolve_audio(&cfg).volume, 100);
    for percent in 0..=100u8 {
        cfg.audio = Some(AudioConfigRaw {
            muted: None,
            volume: Some(f32::from(percent) / 100.0),
        });
        assert_eq!(resolve_audio(&cfg).volume, percent, "as it was saved");
    }
}

#[test]
fn audio_table_round_trips_through_toml() {
    let toml = "[audio]\nmuted = false\nvolume = 0.4\n";
    let cfg: AppConfig = toml::from_str(toml).expect("parses");
    let a = resolve_audio(&cfg);
    assert!(!a.muted);
    assert_eq!(a.volume, 40);

    let toml = "[audio]\nenabled = true\n";
    let cfg: AppConfig = toml::from_str(toml).expect("unknown keys tolerated");
    assert!(
        resolve_audio(&cfg).muted,
        "a leftover enabled=true stays muted"
    );
}

#[test]
fn save_audio_muted_persists_and_preserves_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "# my config\ntheme = \"normal\"\n[audio]\nvolume = 0.4\n",
    )
    .unwrap();
    save_audio_muted(&path, false).unwrap();
    let s = std::fs::read_to_string(&path).unwrap();
    assert!(s.contains("muted = false"));
    assert!(s.contains("# my config"), "comments survive");
    assert!(s.contains("volume = 0.4"), "sibling keys survive");
    let cfg: AppConfig = toml::from_str(&s).unwrap();
    assert!(!resolve_audio(&cfg).muted);
    save_audio_muted(&path, true).unwrap();
    let cfg: AppConfig = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(resolve_audio(&cfg).muted);
}

/// Two of this process's writers that meet both land, the second after the
/// first: a painter's save and a Sources change's thread write the one file.
#[test]
fn two_writers_here_take_turns_rather_than_fail_on_the_lock() {
    const NOT_WAITING: std::time::Duration = std::time::Duration::from_millis(200);
    let dir = tempfile::tempdir().unwrap();
    let path = &dir.path().join("config.toml");
    let (held, holding) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let first = scope.spawn(move || {
            update_config(path, |doc| {
                let _ = held.send(());
                let _ = released.recv();
                doc["theme"] = toml_edit::value("normal");
            })
        });
        holding.recv().expect("the first writer holds the file");
        let (done, landed) = std::sync::mpsc::channel();
        let second = scope.spawn(move || {
            let saved = save_audio_muted(path, false);
            let _ = done.send(());
            saved
        });
        // The second waits its turn: it has not landed while the first holds.
        let waited = landed.recv_timeout(NOT_WAITING).is_err();
        let _ = release.send(());
        assert!(waited, "the second writer did not wait its turn");
        first
            .join()
            .expect("the first writer")
            .expect("the first save");
        second
            .join()
            .expect("the second writer")
            .expect("the second save");
    });
    let s = std::fs::read_to_string(path).unwrap();
    assert!(
        s.contains("theme = \"normal\"") && s.contains("muted = false"),
        "{s}"
    );
}

#[test]
fn save_audio_volume_persists_the_nudged_level() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[audio]\nmuted = false\n").unwrap();
    save_audio_volume(&path, 65).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("volume = 0.65\n"), "{text}");
    let cfg: AppConfig = toml::from_str(&text).unwrap();
    let a = resolve_audio(&cfg);
    assert_eq!(a.volume, 65);
    assert!(!a.muted, "the sibling muted key survives");
}

use super::*;
use pixtuoid_scene::look::LookKind;

#[test]
fn save_then_load_roundtrips_and_leaves_no_tmp_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    save_appearance(&p, "cyberpunk", None).expect("save");
    let cfg = load(&p, &mut Vec::new());
    assert_eq!(cfg.theme.as_deref(), Some("cyberpunk"));
    assert!(
        !p.with_extension("toml.tmp").exists(),
        "the tmp sidecar must be consumed by the atomic rename"
    );
}

/// The picker's look lands as the mode that keeps the file's asking, keyed
/// on what the file holds, never on a `--look` this run took: a run started
/// `--look classic` over no key commits Classic as `classic`, one started
/// `--look cutaway` over `classic` commits Cutaway as `auto`, and a commit
/// that changes no mode, a theme-only one above all, leaves the key alone.
#[test]
fn a_committed_look_keeps_the_files_asking_and_writes_only_a_change() {
    let cases: [(Option<&str>, LookKind, Option<&str>); 8] = [
        (None, LookKind::Classic, Some("classic")),
        (None, LookKind::Cutaway, None),
        (Some("auto"), LookKind::Cutaway, Some("auto")),
        (Some("classic"), LookKind::Cutaway, Some("auto")),
        (Some("classic"), LookKind::Classic, Some("classic")),
        (Some("cutaway"), LookKind::Cutaway, Some("cutaway")),
        (Some("cutaway"), LookKind::Classic, Some("classic")),
        (Some("bogus"), LookKind::Cutaway, Some("bogus")),
    ];
    for (held, picked, want) in cases {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("config.toml");
        let mut body = String::from("# kept\nmotion = \"calm\"\n");
        if let Some(held) = held {
            body.push_str(&format!("look = \"{held}\"\n"));
        }
        std::fs::write(&p, &body).unwrap();
        save_appearance(&p, "cyberpunk", Some(picked)).expect("save");
        let cfg = load(&p, &mut Vec::new());
        assert_eq!(cfg.look.as_deref(), want, "{held:?} picking {picked:?}");
        assert_eq!(cfg.theme.as_deref(), Some("cyberpunk"));
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.starts_with("# kept\n"), "{text}");
    }
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "look = \"cutaway\"\n").unwrap();
    save_appearance(&p, "dracula", None).expect("save");
    assert_eq!(
        load(&p, &mut Vec::new()).look.as_deref(),
        Some("cutaway"),
        "a picker that offered no look leaves the key alone"
    );
}

#[test]
fn load_missing_collects_no_warning() {
    let mut w = Vec::new();
    load(Path::new("/nonexistent/path/config.toml"), &mut w);
    assert!(w.is_empty(), "a missing config is normal, not a warning");
}

/// The injected bytes every config-warning egress test crafts: a live OSC
/// title-set (`ESC ] 0 ; … BEL`) plus a Trojan-Source RLO (CVE-2021-42574).
const HOSTILE_BYTES: [char; 3] = ['\u{1b}', '\u{7}', '\u{202e}'];

#[test]
fn config_warnings_are_control_char_stripped_on_both_sinks() {
    // `toml::de::Error`'s Display embeds the RAW offending source line, and BOTH of
    // a warning's sinks are real terminals: the Vec (`main`'s pre-altscreen
    // stderr notice, the `doctor` report) AND `tracing`, which writes to raw stderr in
    // every non-TUI mode.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(
        &p,
        "theme = \"normal\"\nbad\u{1b}]0;PWNED\u{7}\u{202e}key =\n",
    )
    .unwrap();
    let mut w = Vec::new();
    let logged = crate::test_capture::capture(|| {
        load(&p, &mut w);
    });
    assert_eq!(w.len(), 1);
    for sink in [&w[0], &logged] {
        assert!(
            !sink.contains(HOSTILE_BYTES),
            "a warning that interpolates config content must carry no ANSI/OSC or \
             Trojan-Source bidi bytes: {sink:?}"
        );
    }
    assert!(
        w[0].contains("malformed config") && w[0].contains("ALL settings reset"),
        "got: {w:?}"
    );
    assert!(
        logged.contains("malformed config") && logged.contains("ALL settings reset"),
        "the log must still carry the warning, not just drop it: {logged:?}"
    );
}

#[test]
fn a_parse_error_reads_as_one_line_ending_in_its_reason() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    let malformed = "max-desks = = 3\n";
    std::fs::write(&p, malformed).unwrap();
    let error = toml::from_str::<AppConfig>(malformed)
        .unwrap_err()
        .to_string();
    assert!(error.trim_end().contains('\n'), "{error:?}");
    let mut w = Vec::new();
    load(&p, &mut w);
    assert_eq!(
        w,
        [format!(
            "malformed config {} \u{2014} ALL settings reset to defaults: {}",
            p.display(),
            error.trim_end().replace('\n', " ")
        )]
    );
}

#[test]
fn every_config_resolver_warning_reaches_tracing_stripped() {
    let hostile: String = HOSTILE_BYTES.iter().collect();
    let cases: Vec<(&str, AppConfig)> = vec![
        (
            "unknown theme",
            AppConfig {
                theme: Some(format!("no{hostile}pe")),
                ..Default::default()
            },
        ),
        (
            "unknown pet `kind`",
            AppConfig {
                pets: Some(vec![PetEntry {
                    kind: Some(format!("no{hostile}pe")),
                    name: None,
                }]),
                ..Default::default()
            },
        ),
    ];
    for (fragment, cfg) in cases {
        let mut w = Vec::new();
        let logged = crate::test_capture::capture(|| {
            let _ = resolve_theme(&cfg, None, &mut w);
            let _ = resolve_pets(&cfg, &mut w);
        });
        assert!(!w.is_empty(), "{fragment}: expected a collected warning");
        for sink in w.iter().chain(std::iter::once(&logged)) {
            assert!(
                !sink.contains(HOSTILE_BYTES),
                "{fragment}: hostile bytes reached a terminal sink: {sink:?}"
            );
        }
        assert!(
            logged.contains(fragment),
            "{fragment}: the log must still carry the warning: {logged:?}"
        );
    }
}

#[test]
fn resolve_theme_collects_unknown_config_theme_warning() {
    let cfg = AppConfig {
        theme: Some("not-a-theme".into()),
        ..AppConfig::default()
    };
    let mut w = Vec::new();
    let theme = resolve_theme(&cfg, None, &mut w).unwrap();
    assert_eq!(theme.name, "normal", "falls back");
    assert_eq!(w.len(), 1);
    assert!(w[0].contains("unknown theme \"not-a-theme\""), "got: {w:?}");
}

#[test]
fn resolve_pets_collects_unknown_kind_warnings() {
    let cfg = AppConfig {
        pets: Some(vec![
            PetEntry {
                kind: Some("hamster".into()),
                name: None,
            },
            PetEntry {
                kind: None,
                name: Some("Rex".into()),
            },
        ]),
        ..AppConfig::default()
    };
    let mut w = Vec::new();
    let pets = resolve_pets(&cfg, &mut w);
    assert!(pets.is_empty());
    assert_eq!(
        w.len(),
        3,
        "one per skipped stanza + the all-unknown summary: {w:?}"
    );
    assert!(w[0].contains("hamster"), "got: {w:?}");
    assert!(w[1].contains("<missing>"), "got: {w:?}");
    assert!(w[2].contains("no pets will appear"), "got: {w:?}");
}

#[test]
fn config_path_xdg_home_and_relative_branches() {
    // A leading-slash path is not absolute on Windows (no drive prefix).
    let abs_xdg = if cfg!(windows) {
        "C:/xdg/base"
    } else {
        "/xdg/base"
    };

    // The generic home's own variable: Windows reads `USERPROFILE`, never `HOME`.
    let home_var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

    temp_env::with_vars(
        [
            ("XDG_CONFIG_HOME", Some(abs_xdg)),
            (home_var, Some("/home/u")),
        ],
        || {
            assert_eq!(
                config_path(),
                PathBuf::from(abs_xdg).join("pixtuoid").join("config.toml")
            );
        },
    );

    temp_env::with_var(home_var, Some("/home/u"), || {
        for invalid in ["", "   ", "rel/xdg"] {
            temp_env::with_var("XDG_CONFIG_HOME", Some(invalid), || {
                assert_eq!(
                    config_path(),
                    PathBuf::from("/home/u/.config/pixtuoid/config.toml"),
                    "invalid XDG_CONFIG_HOME {invalid:?} must fall to $HOME/.config"
                );
            });
        }

        temp_env::with_var_unset("XDG_CONFIG_HOME", || {
            assert_eq!(
                config_path(),
                PathBuf::from("/home/u/.config/pixtuoid/config.toml")
            );
        });
    });

    assert_eq!(
        config_path_under(None),
        PathBuf::from(".config/pixtuoid/config.toml")
    );
}

#[test]
fn load_unreadable_path_returns_defaults() {
    let dir = tempfile::tempdir().unwrap();
    // A directory is an existing, non-NotFound, unreadable "file".
    let mut warnings = Vec::new();
    let (cfg, degraded) = load_with_status(dir.path(), &mut warnings);
    assert!(cfg.theme.is_none());
    assert!(degraded);
    assert!(
        warnings.iter().any(|w| w.contains("cannot read config")),
        "{warnings:?}"
    );
}

#[test]
fn load_malformed_returns_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "not valid { toml }}}").unwrap();
    let cfg = load(&path, &mut Vec::new());
    assert!(cfg.theme.is_none());
}

#[test]
fn load_partial_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "theme = \"cyberpunk\"\n").unwrap();
    let cfg = load(&path, &mut Vec::new());
    assert_eq!(cfg.theme.as_deref(), Some("cyberpunk"));
}

#[test]
fn load_ignores_unknown_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "theme = \"normal\"\nfuture-key = 42\n").unwrap();
    let cfg = load(&path, &mut Vec::new());
    assert_eq!(cfg.theme.as_deref(), Some("normal"));
}

#[test]
fn resolve_cli_wins_over_config() {
    let cfg = AppConfig {
        theme: Some("normal".into()),
        ..AppConfig::default()
    };
    let theme = resolve_theme(&cfg, Some("dracula"), &mut Vec::new()).unwrap();
    assert_eq!(theme.name, "dracula");
}

#[test]
fn resolve_config_wins_over_default() {
    let cfg = AppConfig {
        theme: Some("gruvbox".into()),
        ..AppConfig::default()
    };
    let theme = resolve_theme(&cfg, None, &mut Vec::new()).unwrap();
    assert_eq!(theme.name, "gruvbox");
}

#[test]
fn resolve_all_none_uses_default() {
    let cfg = AppConfig::default();
    let theme = resolve_theme(&cfg, None, &mut Vec::new()).unwrap();
    assert_eq!(theme.name, "normal");
}

#[test]
fn resolve_invalid_cli_theme_hard_errors() {
    let cfg = AppConfig::default();
    let err = resolve_theme(&cfg, Some("definitely-not-a-theme"), &mut Vec::new()).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("unknown theme"), "got: {msg}");
    for t in pixtuoid_scene::theme::ALL_THEMES {
        assert!(
            msg.contains(t.name),
            "should list every valid theme, missing {:?} in: {msg}",
            t.name
        );
    }
}

#[test]
fn resolve_valid_cli_wins_even_when_config_theme_invalid() {
    let cfg = AppConfig {
        theme: Some("does-not-exist".into()),
        ..AppConfig::default()
    };
    let theme = resolve_theme(&cfg, Some("dracula"), &mut Vec::new()).unwrap();
    assert_eq!(theme.name, "dracula");
}

#[test]
fn resolve_invalid_cli_theme_errors_even_with_valid_config() {
    let cfg = AppConfig {
        theme: Some("gruvbox".into()),
        ..AppConfig::default()
    };
    assert!(resolve_theme(&cfg, Some("definitely-not-a-theme"), &mut Vec::new()).is_err());
}

#[test]
fn max_desks_config_set_no_cli() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "max-desks = 8\n").unwrap();
    let cfg = load(&path, &mut Vec::new());
    let mut w = Vec::new();
    let desk_cap = resolve_desk_cap(&cfg, None, &mut w);
    assert_eq!(desk_cap, Some(8));
    assert!(w.is_empty(), "a valid cap collects no warning: {w:?}");
}

#[test]
fn max_desks_cli_overrides_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "max-desks = 8\n").unwrap();
    let cfg = load(&path, &mut Vec::new());
    let desk_cap = resolve_desk_cap(&cfg, Some(4), &mut Vec::new());
    assert_eq!(desk_cap, Some(4));
}

/// The eager-`.or` regression: swapping `resolve_desk_cap`'s `.or` for
/// `.or_else(||` compiles clean and silently drops the `max-desks = 0` warning
/// on exactly this input — the CLI flag wins, so a lazy argument is never
/// evaluated. Asserting the RETURN alone cannot catch it; assert the warning.
#[test]
fn max_desks_zero_in_config_still_warns_when_the_cli_flag_wins() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "max-desks = 0\n").unwrap();
    let cfg = load(&path, &mut Vec::new());
    let mut w = Vec::new();
    let desk_cap = resolve_desk_cap(&cfg, Some(4), &mut w);
    assert_eq!(desk_cap, Some(4), "the CLI flag still wins");
    assert!(
        w.iter().any(|m| m.contains("max-desks = 0")),
        "the config-level 0 must still warn even though the CLI overrode it: {w:?}"
    );
}

#[test]
fn max_desks_no_config_file() {
    let cfg = load(Path::new("/nonexistent/path/config.toml"), &mut Vec::new());
    let desk_cap = resolve_desk_cap(&cfg, None, &mut Vec::new());
    assert_eq!(desk_cap, None);
}

#[test]
fn max_desks_zero_in_config_is_ignored_with_warning() {
    // 0 would zero every floor's capacity, so every agent would stay unseated
    // forever.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "max-desks = 0\n").unwrap();
    let cfg = load(&path, &mut Vec::new());
    assert_eq!(cfg.max_desks, Some(0), "the raw key still deserializes");
    let mut w = Vec::new();
    assert_eq!(resolve_max_desks(&cfg, &mut w), None, "0 resolves to unset");
    assert_eq!(w.len(), 1);
    assert!(
        w[0].contains("max-desks = 0"),
        "the warning names the bad key: {w:?}"
    );
}

#[test]
fn pets_absent_returns_all_with_default_names() {
    let cfg = AppConfig::default();
    let pets = resolve_pets(&cfg, &mut Vec::new());
    assert_eq!(pets.len(), pixtuoid_scene::pet::PetKind::ALL.len());
    for pet in &pets {
        assert_eq!(pet.name, pet.kind.default_name());
    }
}

#[test]
fn pets_empty_vec_returns_none() {
    let cfg = AppConfig {
        pets: Some(vec![]),
        ..AppConfig::default()
    };
    assert!(resolve_pets(&cfg, &mut Vec::new()).is_empty());
}

#[test]
fn pets_entry_absent_name_falls_back_to_default() {
    let cfg = AppConfig {
        pets: Some(vec![PetEntry {
            kind: Some("dog".into()),
            name: None,
        }]),
        ..AppConfig::default()
    };
    assert_eq!(resolve_pets(&cfg, &mut Vec::new())[0].name, "Office Dog");
}

#[test]
fn pets_entry_name_trimmed_empty_falls_back() {
    let cfg = AppConfig {
        pets: Some(vec![
            PetEntry {
                kind: Some("cat".into()),
                name: Some("  Mittens  ".into()),
            },
            PetEntry {
                kind: Some("dog".into()),
                name: Some("   ".into()),
            },
        ]),
        ..AppConfig::default()
    };
    let pets = resolve_pets(&cfg, &mut Vec::new());
    let name = |k| pets.iter().find(|p| p.kind == k).map(|p| p.name.as_str());
    assert_eq!(name(pixtuoid_scene::pet::PetKind::Cat), Some("Mittens"));
    assert_eq!(name(pixtuoid_scene::pet::PetKind::Dog), Some("Office Dog"));
}

#[test]
fn pets_loaded_from_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[[pets]]\nkind = \"dog\"\n").unwrap();
    let cfg = load(&path, &mut Vec::new());
    assert_eq!(
        cfg.pets,
        Some(vec![PetEntry {
            kind: Some("dog".into()),
            name: None
        }])
    );
}

#[test]
fn pets_full_toml_resolves_names() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[[pets]]\nkind = \"cat\"\nname = \"Luna\"\n\n[[pets]]\nkind = \"dog\"\n",
    )
    .unwrap();
    let cfg = load(&path, &mut Vec::new());
    let pets = resolve_pets(&cfg, &mut Vec::new());
    assert_eq!(pets.len(), 2);
    let name = |k| pets.iter().find(|p| p.kind == k).map(|p| p.name.as_str());
    assert_eq!(name(pixtuoid_scene::pet::PetKind::Cat), Some("Luna"));
    assert_eq!(name(pixtuoid_scene::pet::PetKind::Dog), Some("Office Dog"));
}

#[test]
fn pets_empty_vec_serializes_as_inline_empty_array() {
    let cfg = AppConfig {
        pets: Some(vec![]),
        ..AppConfig::default()
    };
    let s = toml::to_string_pretty(&cfg).unwrap();
    assert!(s.contains("pets = []"), "expected 'pets = []' in:\n{s}");
    let reloaded: AppConfig = toml::from_str(&s).unwrap();
    assert_eq!(reloaded.pets, Some(vec![]));
}

#[test]
fn pets_section_is_last_in_serialized_toml() {
    // A scalar emitted after the `[[pets]]` array-of-tables would be invalid TOML.
    let cfg = AppConfig {
        theme: Some("normal".into()),
        pets: Some(vec![PetEntry {
            kind: Some("cat".into()),
            name: None,
        }]),
        ..AppConfig::default()
    };
    let s = toml::to_string_pretty(&cfg).unwrap();
    let theme_pos = s.find("theme").expect("theme not in output");
    let pets_pos = s.find("[[pets]]").expect("[[pets]] not in output");
    assert!(theme_pos < pets_pos, "theme must precede [[pets]]:\n{s}");
}

#[test]
fn pets_missing_kind_is_non_fatal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "theme = \"cyberpunk\"\n[[pets]]\nname = \"Ghost\"\n\n[[pets]]\nkind = \"cat\"\n",
    )
    .unwrap();
    let cfg = load(&path, &mut Vec::new());
    assert_eq!(
        cfg.theme.as_deref(),
        Some("cyberpunk"),
        "theme must survive a kindless [[pets]] stanza (config not reset)"
    );
    let pets = resolve_pets(&cfg, &mut Vec::new());
    assert_eq!(
        pets.len(),
        1,
        "the kindless stanza is skipped, the cat kept"
    );
    assert_eq!(pets[0].kind, pixtuoid_scene::pet::PetKind::Cat);
}

#[test]
fn update_config_refuses_a_type_invalid_config() {
    // Valid TOML syntax but a type-invalid value: the typed `load` fails, so
    // persisting over it would make this save "succeed" while never taking effect.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    let original = "theme = \"normal\"\nmax-desks = \"oops\"\n";
    std::fs::write(&p, original).unwrap();
    let err = save_appearance(&p, "cyberpunk", None)
        .expect_err("a type-invalid config must not be persisted");
    assert!(
        format!("{err:#}").contains("invalid values"),
        "error must name the value failure: {err:#}"
    );
    assert_eq!(std::fs::read_to_string(&p).unwrap(), original);
}

#[test]
fn update_config_names_a_config_it_cannot_read_once() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::create_dir(&p).unwrap();
    let err = save_appearance(&p, "cyberpunk", None).expect_err("a dir is no readable config");
    let msg = format!("{err:#}");
    assert_eq!(msg.matches(&p.display().to_string()).count(), 1, "{msg}");
}

/// Windows bars a control character from a name.
#[cfg(unix)]
#[test]
fn a_refused_rewrite_strips_the_path_it_names() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("\u{1b}[31mconfig.toml");
    for broken in ["{ broken", "max-desks = \"oops\"\n"] {
        std::fs::write(&p, broken).unwrap();
        let said = format!("{:#}", save_audio_volume(&p, 50).unwrap_err());
        assert!(
            said.contains("[31mconfig.toml") && !said.contains('\u{1b}'),
            "{said:?}"
        );
    }
}

#[test]
fn update_config_keeps_a_crlf_config_crlf() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "# mine\r\ntheme = \"normal\"\r\n").unwrap();
    save_audio_volume(&p, 50).unwrap();
    let saved = std::fs::read_to_string(&p).unwrap();
    assert!(
        saved.starts_with("# mine\r\ntheme = \"normal\"\r\n")
            && saved.ends_with("\r\n")
            && !saved.replace("\r\n", "").contains('\n'),
        "{saved:?}"
    );
}

#[test]
fn update_config_refuses_to_overwrite_a_malformed_config() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    let original = "theme = [unclosed";
    std::fs::write(&p, original).unwrap();
    let err = save_appearance(&p, "cyberpunk", None)
        .expect_err("a malformed config must not be persisted over");
    let msg = format!("{err:#}");
    assert!(
        msg.contains(&p.display().to_string()) && msg.to_lowercase().contains("toml"),
        "error must name the file and the parse failure: {msg}"
    );
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        original,
        "the file content must be untouched — the user's typo is still fixable"
    );
}

#[test]
fn save_version_refuses_to_overwrite_a_malformed_config() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    let original = "theme = \"cyberpunk\"\nmax-desks = oops\n";
    std::fs::write(&p, original).unwrap();
    assert!(save_version(&p, "9.9.9").is_err());
    assert_eq!(std::fs::read_to_string(&p).unwrap(), original);
}

#[test]
fn save_preserves_comments_and_unknown_keys_byte_for_byte() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    let original = "# pixtuoid config — hand-tuned\ntheme = \"normal\" # or dracula\nfuture-key = 1 # written by a newer pixtuoid\n\n[[pets]]\nkind = \"cat\" # the office cat\n";
    std::fs::write(&p, original).unwrap();

    save_appearance(&p, "cyberpunk", None).unwrap();

    let after = std::fs::read_to_string(&p).unwrap();
    assert_eq!(
        after,
        original.replace("theme = \"normal\"", "theme = \"cyberpunk\""),
        "everything but the mutated key must survive byte-for-byte"
    );
}

#[test]
fn every_save_keeps_the_trailing_comment_of_the_value_it_replaces() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    let before = r#"theme = "normal" # a
look = "classic" # b
last-seen-version = "0.1.0" # c

[audio]
muted = true # d
volume = 0.5 # e

[sources]
copilot = false # f

[floating]
width = 500 # g
height = 400 # h
x = 1 # i
y = 2 # j
zoom = 1 # k
"#;
    std::fs::write(&p, before).unwrap();

    save_appearance(
        &p,
        "cyberpunk",
        Some(pixtuoid_scene::look::LookKind::Cutaway),
    )
    .unwrap();
    save_version(&p, "9.9.9").unwrap();
    save_audio_muted(&p, false).unwrap();
    save_audio_volume(&p, 25).unwrap();
    save_source_flag(&p, "copilot", true).unwrap();
    save_floating(
        &p,
        &FloatingSave {
            geometry: Some(FloatingGeometry {
                width: 640,
                height: 480,
                position: Some(DesktopSpot { x: 12, y: 34 }),
            }),
            zoom: Zoom::new(3),
        },
    )
    .unwrap();

    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        r#"theme = "cyberpunk" # a
look = "auto" # b
last-seen-version = "9.9.9" # c

[audio]
muted = false # d
volume = 0.25 # e

[sources]
copilot = true # f

[floating]
width = 640 # g
height = 480 # h
x = 12 # i
y = 34 # j
zoom = 3 # k
"#
    );
}

#[test]
fn save_version_inserts_new_key_before_pets_section() {
    // A new scalar landing after the `[[pets]]` array-of-tables would re-parent
    // into the pet.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    std::fs::write(&p, "theme = \"normal\"\n\n[[pets]]\nkind = \"cat\"\n").unwrap();

    save_version(&p, "9.9.9").unwrap();

    let after = std::fs::read_to_string(&p).unwrap();
    let ver_pos = after.find("last-seen-version").expect("key written");
    let pets_pos = after.find("[[pets]]").expect("pets kept");
    assert!(ver_pos < pets_pos, "scalar must precede [[pets]]:\n{after}");
    let cfg = load(&p, &mut Vec::new());
    assert_eq!(cfg.last_seen_version.as_deref(), Some("9.9.9"));
    assert_eq!(
        cfg.pets,
        Some(vec![PetEntry {
            kind: Some("cat".into()),
            name: None
        }])
    );
}

#[test]
fn sources_table_roundtrips_and_empty_is_omitted() {
    let cfg: AppConfig =
        toml::from_str("theme = \"normal\"\n[sources]\nclaude-code = false\ncodex = true\n")
            .unwrap();
    assert_eq!(cfg.sources.get("claude-code"), Some(&false));
    assert_eq!(cfg.sources.get("codex"), Some(&true));
    assert_eq!(cfg.sources.get("antigravity"), None);
    let c = AppConfig {
        theme: Some("normal".into()),
        ..Default::default()
    };
    assert!(!toml::to_string(&c).unwrap().contains("[sources]"));
}

#[test]
fn floating_config_defaults_and_explicit_roundtrip() {
    let cfg: AppConfig = toml::from_str("theme = \"normal\"\n").unwrap();
    let f = resolve_floating(&cfg);
    assert_eq!(
        (f.width, f.height),
        (FLOATING_DEFAULT_W, FLOATING_DEFAULT_H)
    );
    assert_eq!(f.position, None);
    assert!(!f.title_bar, "frameless unless asked");
    let cfg: AppConfig =
        toml::from_str("[floating]\nwidth = 480\nheight = 300\nx = 10\ny = 20\n").unwrap();
    let f = resolve_floating(&cfg);
    assert_eq!(
        (f.width, f.height, f.position),
        (480, 300, Some(DesktopSpot { x: 10, y: 20 }))
    );
    let cfg: AppConfig = toml::from_str("[floating]\nx = 10\n").unwrap();
    assert_eq!(
        resolve_floating(&cfg).position,
        None,
        "half a position places nothing"
    );
    assert!(
        !toml::to_string(&AppConfig::default())
            .unwrap()
            .contains("[floating]")
    );
}

#[test]
fn save_floating_roundtrips_geometry_and_preserves_other_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "theme = \"normal\"\n").unwrap();
    save_floating(
        &path,
        &FloatingSave {
            geometry: Some(FloatingGeometry {
                width: 480,
                height: 320,
                position: Some(DesktopSpot { x: 12, y: 34 }),
            }),
            zoom: Zoom::default(),
        },
    )
    .unwrap();
    let cfg = load(&path, &mut Vec::new());
    let f = resolve_floating(&cfg);
    assert_eq!(
        (f.width, f.height, f.position),
        (480, 320, Some(DesktopSpot { x: 12, y: 34 }))
    );
    assert_eq!(cfg.theme.as_deref(), Some("normal"));
}

#[test]
fn save_floating_clears_stale_position_when_os_cannot_report_it() {
    // A `None` position models an `outer_position()` Err — always the case on Wayland.
    // A new size plus a stale position would restore an offscreen window.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "theme = \"normal\"\n").unwrap();
    save_floating(
        &path,
        &FloatingSave {
            geometry: Some(FloatingGeometry {
                width: 480,
                height: 320,
                position: Some(DesktopSpot { x: 12, y: 34 }),
            }),
            zoom: Zoom::default(),
        },
    )
    .unwrap();
    save_floating(
        &path,
        &FloatingSave {
            geometry: Some(FloatingGeometry {
                width: 500,
                height: 360,
                position: None,
            }),
            zoom: Zoom::default(),
        },
    )
    .unwrap();
    let cfg = load(&path, &mut Vec::new());
    let f = resolve_floating(&cfg);
    assert_eq!((f.width, f.height), (500, 360));
    assert_eq!(f.position, None, "stale position keys were dropped");
    assert_eq!(cfg.theme.as_deref(), Some("normal"));
}

#[test]
fn floating_zoom_roundtrips_and_a_hand_edited_one_is_clamped() {
    let cfg: AppConfig = toml::from_str("theme = \"normal\"\n").unwrap();
    assert_eq!(resolve_floating(&cfg).zoom, Zoom::default());
    let cfg: AppConfig = toml::from_str("[floating]\nzoom = -2\n").unwrap();
    assert_eq!(resolve_floating(&cfg).zoom, Zoom::new(-2));
    let cfg: AppConfig = toml::from_str("[floating]\nzoom = 1000\nwidth = 600\n").unwrap();
    let f = resolve_floating(&cfg);
    assert_eq!(
        (f.zoom, f.width),
        (Zoom::new(i8::MAX), 600),
        "clamped, and the rest of the table still loads"
    );
    let cfg: AppConfig = toml::from_str("[floating]\nzoom = -1000\n").unwrap();
    assert_eq!(resolve_floating(&cfg).zoom, Zoom::new(i8::MIN));
}

#[test]
fn save_floating_writes_a_zoom_and_drops_a_reset_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "theme = \"normal\"\n").unwrap();
    save_floating(
        &path,
        &FloatingSave {
            geometry: Some(FloatingGeometry {
                width: 480,
                height: 320,
                position: Some(DesktopSpot { x: 1, y: 2 }),
            }),
            zoom: Zoom::new(3),
        },
    )
    .unwrap();
    assert_eq!(
        resolve_floating(&load(&path, &mut Vec::new())).zoom,
        Zoom::new(3)
    );
    save_floating(
        &path,
        &FloatingSave {
            geometry: Some(FloatingGeometry {
                width: 480,
                height: 320,
                position: Some(DesktopSpot { x: 1, y: 2 }),
            }),
            zoom: Zoom::default(),
        },
    )
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("zoom"), "no zoom is no key: {text}");
    assert_eq!(
        resolve_floating(&load(&path, &mut Vec::new())).zoom,
        Zoom::default()
    );
}

#[test]
fn save_floating_writes_a_size_and_drops_the_default_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let save = |width, height| {
        let save = FloatingSave {
            geometry: Some(FloatingGeometry {
                width,
                height,
                position: None,
            }),
            zoom: Zoom::default(),
        };
        save_floating(&path, &save).unwrap();
        let f = resolve_floating(&load(&path, &mut Vec::new()));
        assert_eq!((f.width, f.height), (width, height));
        std::fs::read_to_string(&path).unwrap()
    };
    let has_a_size = |text: &str| text.contains("width") || text.contains("height");
    let untouched = save(FLOATING_DEFAULT_W, FLOATING_DEFAULT_H);
    assert!(!has_a_size(&untouched), "{untouched}");
    // One side off the default is a size of its own, kept whole.
    let taller = save(FLOATING_DEFAULT_W, FLOATING_DEFAULT_H + 1);
    assert!(
        taller.contains("width") && taller.contains("height"),
        "{taller}"
    );
    let back = save(FLOATING_DEFAULT_W, FLOATING_DEFAULT_H);
    assert!(!has_a_size(&back), "{back}");
}

/// A release that still wrote `[floating] opacity` left it in the file: it
/// loads, reads no setting, and a geometry save keeps it.
#[test]
fn an_old_floating_opacity_key_loads_and_survives_a_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[floating]\nwidth = 500\nheight = 310\nopacity = 0.5\n",
    )
    .unwrap();
    let f = resolve_floating(&load(&path, &mut Vec::new()));
    assert_eq!((f.width, f.height), (500, 310));
    save_floating(
        &path,
        &FloatingSave {
            geometry: Some(FloatingGeometry {
                width: 520,
                height: 330,
                position: None,
            }),
            zoom: Zoom::default(),
        },
    )
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.contains("opacity = 0.5"), "{text}");
    assert!(text.contains("width = 520"), "{text}");
}

/// The user's key in a table pixtuoid rewrites: it loads, and the close-time
/// save keeps it.
#[test]
fn the_floating_title_bar_key_loads_and_survives_a_save() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[floating]\ntitle-bar = true\n").unwrap();
    assert!(resolve_floating(&load(&path, &mut Vec::new())).title_bar);
    save_floating(
        &path,
        &FloatingSave {
            geometry: Some(FloatingGeometry {
                width: 520,
                height: 330,
                position: Some(DesktopSpot { x: 1, y: 2 }),
            }),
            zoom: Zoom::new(1),
        },
    )
    .unwrap();
    let f = resolve_floating(&load(&path, &mut Vec::new()));
    assert_eq!((f.title_bar, f.width, f.height), (true, 520, 330));
}

/// A minimized window's quit: the last saved geometry stays, and the zoom
/// changed before minimizing is still written.
#[test]
fn save_floating_without_geometry_keeps_the_saved_geometry_and_writes_the_zoom() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        "[floating]\nwidth = 500\nheight = 310\nx = 12\ny = 34\n",
    )
    .unwrap();
    save_floating(
        &path,
        &FloatingSave {
            geometry: None,
            zoom: Zoom::new(2),
        },
    )
    .unwrap();
    let f = resolve_floating(&load(&path, &mut Vec::new()));
    assert_eq!(
        (f.width, f.height, f.position, f.zoom),
        (500, 310, Some(DesktopSpot { x: 12, y: 34 }), Zoom::new(2))
    );
}

#[test]
fn save_source_flag_changes_its_key_and_keeps_the_rest_of_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    let before = "# hand-tuned\ntheme = \"normal\"\nfuture-key = 1\n\n[sources]\nother = true # mine\n\n[[pets]]\nkind = \"cat\"\n";
    std::fs::write(&p, before).unwrap();

    save_source_flag(&p, "copilot", true).unwrap();
    assert_eq!(
        std::fs::read_to_string(&p).unwrap(),
        before.replace("# mine\n", "# mine\ncopilot = true\n")
    );

    save_source_flag(&p, "copilot", false).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), before);
}

#[test]
fn save_leaves_the_lock_file_in_place() {
    // Parity with io.rs::write_config_atomic, which deliberately never unlinks its
    // lock file — unlock-then-unlink lets two later writers both "hold" the lock on
    // different inodes.
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("config.toml");
    save_appearance(&p, "cyberpunk", None).unwrap();
    assert!(
        dir.path().join("config.toml.lock").exists(),
        "the lock file must stay in place"
    );
}

/// The degraded bit must come from `load` itself, not from reading the shared
/// warnings Vec back at the call site. That Vec is also written by every
/// `resolve_*` below it, so `!warnings.is_empty()` only meant "degraded" on the
/// one line directly after `load` — and a resolver reordered above that line
/// flipped a genuine first run into "previously configured", suppressing
/// onboarding permanently.
#[test]
fn load_status_is_not_contaminated_by_a_later_resolver_warning() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    // Parses fine, but `max-desks = 0` makes a LATER resolver warn.
    std::fs::write(&path, "max-desks = 0\n").unwrap();

    // PRE-POPULATED on purpose: the collector is shared, so a caller may have
    // warned before ever reaching `load`. `!warnings.is_empty()` would call
    // that a degraded load; only a DELTA over the call is correct.
    let mut w = vec!["an earlier, unrelated warning".to_string()];
    let (cfg, degraded) = load_with_status(&path, &mut w);
    assert!(
        !degraded,
        "a well-formed file is not a degraded load, whatever the Vec already held"
    );
    assert_eq!(w.len(), 1, "load itself warns nothing here: {w:?}");

    // The resolver now pushes into the SAME Vec. The captured bit must not move.
    let _ = resolve_desk_cap(&cfg, None, &mut w);
    assert!(!w.is_empty(), "precondition: max-desks = 0 warns");
    assert!(
        !degraded,
        "the degraded bit is captured AT load — a later resolver's warning \
         must not retroactively make the load look malformed"
    );
}

/// The other half: a genuinely malformed file must still report degraded.
#[test]
fn load_status_reports_degraded_for_a_malformed_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "this is not = = toml\n").unwrap();
    let (_cfg, degraded) = load_with_status(&path, &mut Vec::new());
    assert!(degraded, "a malformed file must report a degraded load");
}

/// A missing file returns defaults WITHOUT warning, so it stays a first run.
#[test]
fn load_status_is_clean_for_a_missing_file() {
    let (_cfg, degraded) =
        load_with_status(Path::new("/nonexistent/x/config.toml"), &mut Vec::new());
    assert!(!degraded, "a missing file is not a degraded load");
}

fn look_of(
    config: Option<&str>,
    cli: Option<crate::graphics::LookMode>,
    w: &mut Vec<String>,
) -> crate::graphics::LookMode {
    let cfg = AppConfig {
        look: config.map(String::from),
        ..AppConfig::default()
    };
    resolve_look(&cfg, cli, w)
}

#[test]
fn look_precedence_is_cli_then_config_then_auto() {
    use crate::graphics::LookMode;
    let resolve = |config, cli| look_of(config, cli, &mut Vec::new());
    assert_eq!(resolve(None, None), LookMode::Auto);
    assert_eq!(
        resolve(Some("classic"), None),
        LookMode::Named(LookKind::Classic)
    );
    assert_eq!(
        resolve(Some("cutaway"), None),
        LookMode::Named(LookKind::Cutaway)
    );
    assert_eq!(
        resolve(Some("classic"), Some(LookMode::Auto)),
        LookMode::Auto
    );
}

/// The key round-trips through the file under its documented name.
#[test]
fn look_parses_from_the_file() {
    let cfg: AppConfig = toml::from_str("look = \"classic\"\n").expect("parses");
    assert_eq!(
        resolve_look(&cfg, None, &mut Vec::new()),
        crate::graphics::LookMode::Named(LookKind::Classic)
    );
}

/// The key parses under its documented name; absent is `auto`, and a typo
/// warns and falls back rather than failing the whole load.
#[test]
fn motion_parses_from_the_file_and_a_typo_falls_back_to_auto() {
    let resolve = |toml_text: &str, w: &mut Vec<String>| {
        let cfg: AppConfig = toml::from_str(toml_text).expect("parses");
        resolve_motion(&cfg, w)
    };
    let mut w = Vec::new();
    assert_eq!(resolve("", &mut w), MotionMode::Auto);
    assert_eq!(resolve("motion = \"still\"\n", &mut w), MotionMode::Still);
    assert_eq!(resolve("motion = \"calm\"\n", &mut w), MotionMode::Calm);
    assert!(w.is_empty(), "{w:?}");
    assert_eq!(resolve("motion = \"stil\"\n", &mut w), MotionMode::Auto);
    assert!(
        w.len() == 1 && w[0].contains("unknown motion \"stil\""),
        "{w:?}"
    );
}

/// `auto` takes what the display affords; any other mode overrides it.
#[test]
fn a_motion_mode_overrides_only_what_auto_would_take() {
    use pixtuoid_scene::anim::Motion;
    for afforded in [Motion::Full, Motion::Calm] {
        assert_eq!(MotionMode::Auto.or(afforded), afforded);
        assert_eq!(MotionMode::Still.or(afforded), Motion::Still);
        assert_eq!(MotionMode::Full.or(afforded), Motion::Full);
        assert_eq!(MotionMode::Calm.or(afforded), Motion::Calm);
    }
}

/// A typo'd value warns and falls back to `auto` rather than failing the whole
/// load, and warns even when the flag wins — the warning is the only sign the
/// file is stale.
#[test]
fn an_unknown_look_value_warns_and_falls_back_to_auto() {
    use crate::graphics::LookMode;
    let mut w = Vec::new();
    assert_eq!(look_of(Some("clasic"), None, &mut w), LookMode::Auto);
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("unknown look \"clasic\""), "{w:?}");
    let mut w = Vec::new();
    assert_eq!(
        look_of(
            Some("clasic"),
            Some(LookMode::Named(LookKind::Classic)),
            &mut w
        ),
        LookMode::Named(LookKind::Classic)
    );
    assert_eq!(w.len(), 1, "{w:?}");
}

/// docs/CONFIGURATION.md states each setting's values, and what it is when the
/// file leaves it out, as text no build reaches, so each phrase is built from
/// its parser or resolver.
#[test]
fn the_docs_state_each_settings_values_and_default() {
    use clap::ValueEnum;
    let doc = crate::test_io::repo_prose("docs/CONFIGURATION.md");
    let unset = AppConfig::default();
    let mut w = Vec::new();
    let name =
        |v: Option<clap::builder::PossibleValue>| v.expect("a named value").get_name().to_owned();
    let volume = |v: Option<f32>| {
        let audio = resolve_audio(&AppConfig {
            audio: Some(AudioConfigRaw {
                muted: None,
                volume: v,
            }),
            ..Default::default()
        });
        f32::from(audio.volume) / 100.0
    };
    let audio = resolve_audio(&unset);
    let floating = resolve_floating(&unset);
    let pets: Vec<String> = resolve_pets(&unset, &mut w)
        .iter()
        .map(|p| format!("`{}`", p.name))
        .collect();
    for says in [
        format!(
            "| `theme` | `\"{}\"` |",
            resolve_theme(&unset, None, &mut w)
                .expect("the default theme")
                .name
        ),
        format!(
            "| `look` | `\"{}\"` |",
            name(resolve_look(&unset, None, &mut w).to_possible_value())
        ),
        format!(
            "| `motion` | `\"{}\"` |",
            name(resolve_motion(&unset, &mut w).to_possible_value())
        ),
        format!("(`muted = {}`)", audio.muted),
        format!(
            "`volume` runs from {:.1} to {:.1}, clamped, and defaults to {:.1}",
            volume(Some(f32::NEG_INFINITY)),
            volume(Some(f32::INFINITY)),
            volume(None)
        ),
        format!("{} when left out", pets.join(" or ")),
        format!(
            "At the default size, {}×{}, pixtuoid leaves",
            floating.width, floating.height
        ),
        format!(
            "`kind` is {}",
            pixtuoid_scene::pet::PetKind::ALL
                .iter()
                .map(|k| format!("`\"{}\"`", k.config_name()))
                .collect::<Vec<_>>()
                .join(" or ")
        ),
    ] {
        assert!(
            doc.contains(&says),
            "CONFIGURATION.md no longer says {says:?}"
        );
    }
    assert!(w.is_empty(), "{w:?}");
    let bullets = |heading: &str, values: Vec<String>| {
        let text = crate::test_io::doc_section(&doc, heading);
        assert_eq!(
            text.matches("- **`").count(),
            values.len(),
            "{heading} lists one bullet per value its parser takes: {values:?}"
        );
        for v in values {
            let says = format!("- **`{v}`**");
            assert!(text.contains(&says), "{heading} no longer says {says:?}");
        }
    };
    bullets(
        "The look",
        crate::graphics::LookMode::value_variants()
            .iter()
            .map(|v| name(v.to_possible_value()))
            .collect(),
    );
    bullets(
        "Motion",
        MotionMode::value_variants()
            .iter()
            .map(|v| name(v.to_possible_value()))
            .collect(),
    );
}
