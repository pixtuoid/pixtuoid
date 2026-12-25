//! Kimi Code CLI hook install target.
//!
//! Writes the GLOBAL Kimi config (`<KIMI_CODE_HOME>/config.toml`, default
//! `~/.kimi-code/config.toml`) — Kimi's documented hooks live in a top-level
//! `[[hooks]]` array of tables
//! (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.8.1/docs/en/customization/hooks.md?plain=1#L42>).
//!
//! Load-bearing details:
//! - **NO `_pixtuoid` sentinel.** Kimi's `[[hooks]]` allows EXACTLY four fields
//!   (`event`/`matcher`/`command`/`timeout`) and extra fields fail the config
//!   load (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.8.1/docs/en/customization/hooks.md?plain=1#L51>),
//!   so managed-entry detection keys on the **command** instead (see
//!   [`is_managed_command`]), whatever path the shim is at, so it still matches after
//!   that changes.
//! - **One command for all events.** Kimi's shim reads the event off stdin, so
//!   every `[[hooks]]` entry carries the identical command. `matcher` is OMITTED
//!   (match every tool).
//! - **Shell execution.** Kimi runs the `command` under a shell
//!   (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.11.0/packages/agent-core-v2/src/features/externalHooks/internal/runHook.ts#L53-L54>),
//!   so the OS forms are `hook_cmd::shell_hook_command`'s.

use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::install::hook_cmd::{SOURCE_ENV, SOURCE_FLAG};
use crate::install::target::MergeOutcome;
use crate::install::{io, merge};
use pixtuoid_core::source::kimi::SOURCE_NAME;

/// Each has a decoder arm (`every_registered_kimi_event_decodes`).
/// `PostToolUseFailure` ends a failed tool, and `StopFailure` and `Interrupt` a
/// failed or a cancelled turn.
pub(crate) const KIMI_EVENTS: &[&str] = &[
    "SessionStart",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "Stop",
    "StopFailure",
    "Interrupt",
    "SessionEnd",
];

/// Per-entry `timeout` (seconds). Kimi fails OPEN on a non-zero/timeout
/// (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.8.1/docs/en/customization/hooks.md?plain=1#L90-L91>),
/// so this only bounds a pathologically hung shim on the blocking-capable events
/// (`PreToolUse`/`Stop`, `#L106-L107`). Kimi's accepted range is 1–600
/// (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.8.1/docs/en/customization/hooks.md?plain=1#L49>).
const KIMI_HOOK_TIMEOUT_SECS: i64 = 5;

/// The data-root dir Kimi reads its `config.toml` from, its `resolveKimiHome`
/// and `resolveConfigPath`
/// (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.8.1/packages/agent-core-v2/src/app/bootstrap/bootstrap.ts#L168-L181>):
/// `$KIMI_CODE_HOME` verbatim, with no `~`-expand, else `<home>/.kimi-code`.
fn kimi_config_dir() -> Result<PathBuf> {
    resolve_config_dir(
        pixtuoid_core::platform::path_env("KIMI_CODE_HOME"),
        pixtuoid_core::platform::user_home_opt(),
    )
}

/// Pure core for [`kimi_config_dir`], with the env override and home injected so
/// each arm unit-tests without env/FS mutation.
fn resolve_config_dir(
    kimi_code_home_env: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Result<PathBuf> {
    // Kimi cannot start without a home, so no override places hooks it reads:
    // each session entry reads `os.homedir()` through `resolveKimiHome`'s default
    // argument, override set or not (`packages/agent-core-v2/src/app/bootstrap/bootstrap.ts#L168-L174`
    // @ 2.8.1; the shell also at `apps/kimi-code/src/cli/run-shell.ts#L102`), and
    // Node's throws there (v26.14.0 `lib/os.js:63-72`, `:81`).
    let home = home.ok_or_else(|| {
        io::home_unset(
            "the home Kimi Code needs",
            pixtuoid_core::platform::USER_HOME_VAR,
        )
    })?;
    Ok(kimi_code_home_env.unwrap_or_else(|| home.join(".kimi-code")))
}

pub(crate) fn default_config_path() -> Result<PathBuf> {
    Ok(kimi_config_dir()?.join("config.toml"))
}

/// Presence probe for auto-detection. Kimi may not create `config.toml` until the
/// user configures a provider, but it creates its data root on first run — probe
/// that dir, not the file we write.
pub(crate) fn detect_installed() -> bool {
    kimi_config_dir().is_ok_and(|d| d.exists())
}

/// Kimi runs the `command` under a shell (module doc), so the OS forms are
/// [`crate::install::hook_cmd::shell_hook_command`]'s. Err on non-UTF-8 (prevents
/// the to_string_lossy dead-hook).
pub(crate) fn hook_command(resolved: &Path, _explicit: bool) -> Result<String> {
    let p = merge::hook_path_str(resolved)?;
    crate::install::hook_cmd::shell_hook_command(p, SOURCE_NAME)
}

pub(crate) fn merge_install(content: &str, hook_cmd: &str) -> Result<MergeOutcome> {
    merge::toml_merge_outcome(content, |doc| {
        let hooks = merge::install_toml_tables(doc, "hooks")?;
        hooks.retain(|entry| !is_managed_entry(entry));
        for ev in KIMI_EVENTS {
            hooks.push(managed_entry(ev, hook_cmd));
        }
        Ok(())
    })
}

pub(crate) fn merge_uninstall(content: &str) -> Result<MergeOutcome> {
    merge::toml_merge_outcome(content, |doc| {
        if let Some(hooks) = doc.get_mut("hooks").and_then(merge::open_toml_tables) {
            hooks.retain(|entry| !is_managed_entry(entry));
            if hooks.is_empty() {
                doc.remove("hooks");
            }
        }
        Ok(())
    })
}

/// [`SOURCE_ENV`]`=`[`SOURCE_NAME`], the Unix `shell_hook_command` prefix.
fn env_marker() -> String {
    format!("{SOURCE_ENV}={SOURCE_NAME}")
}

/// [`SOURCE_FLAG`] then [`SOURCE_NAME`] (any `--source` form, the Windows one included).
fn flag_marker() -> String {
    format!("{SOURCE_FLAG}{SOURCE_NAME}")
}

/// A `[[hooks]]` entry is OURS when its `command` runs the shim and carries the kimi
/// source marker, in place of the `_pixtuoid` sentinel Kimi's config forbids (module
/// doc). The marker alone is not ours: CodeIsland's bridge takes the same flag
/// (<https://github.com/wxtsky/CodeIsland/blob/cf5b429ca715d9240ca5fea9839d375c991733fb/Sources/CodeIsland/ConfigInstaller.swift#L3245-L3248>).
/// Nor is the shim: a different pixtuoid source's entry runs it too. Both platform
/// forms are checked so a config synced across OSes still round-trips.
fn is_managed_command(command: &str) -> bool {
    use crate::install::hook_cmd::{invokes_shim, is_windows_hook_command};
    // The Windows form has no source stamp, so a shim that `PIXTUOID_HOOK` renames is
    // known only by its whole command. Another program's `<path> --source kimi` matches
    // too: the accepted residual.
    is_windows_hook_command(command, SOURCE_NAME)
        || (invokes_shim(command)
            && (command.contains(&env_marker()) || command.contains(&flag_marker())))
}

fn is_managed_entry(entry: &toml_edit::Table) -> bool {
    entry
        .get("command")
        .and_then(toml_edit::Item::as_str)
        .is_some_and(is_managed_command)
}

fn managed_entry(event: &str, hook_cmd: &str) -> toml_edit::Table {
    let mut entry = toml_edit::Table::new();
    entry["event"] = toml_edit::value(event);
    entry["command"] = toml_edit::value(hook_cmd);
    entry["timeout"] = toml_edit::value(KIMI_HOOK_TIMEOUT_SECS);
    entry
}

/// Install-schema verification: every `KIMI_EVENTS` event still has a managed
/// `[[hooks]]` entry (detected by [`is_managed_command`], not a sentinel), and the
/// shim path extracted for `install::verify_target` to stat.
pub(crate) fn verify_schema(content: &str) -> crate::install::verify::SchemaParse {
    use crate::install::verify::{SchemaParse, ShimRef, assemble, shell_shim_ref};
    let Ok(doc) = toml::from_str::<toml::Value>(content) else {
        return SchemaParse::broken("config.toml no longer parses as TOML");
    };
    let entries: Vec<&toml::Value> = doc
        .get("hooks")
        .and_then(|h| h.as_array())
        .map(|a| {
            a.iter()
                .filter(|e| {
                    e.get("command")
                        .and_then(|c| c.as_str())
                        .is_some_and(is_managed_command)
                })
                .collect()
        })
        .unwrap_or_default();
    // The shared `assemble` no-managed message names the `_pixtuoid` sentinel
    // Kimi can't carry, so word this one here.
    if entries.is_empty() {
        return SchemaParse::broken(format!(
            "no managed pixtuoid hook entries in [[hooks]] (none runs the shim with the \
             source marker `{}` / `{}` — the config was hand-edited or hooks were never \
             installed)",
            env_marker(),
            flag_marker().trim()
        ));
    }
    let mut missing = Vec::new();
    let mut shim = ShimRef::Unknown;
    for ev in KIMI_EVENTS {
        match entries
            .iter()
            .find(|e| e.get("event").and_then(|v| v.as_str()) == Some(ev))
        {
            Some(e) => {
                if shim == ShimRef::Unknown {
                    shim = e
                        .get("command")
                        .and_then(|c| c.as_str())
                        .map(shell_shim_ref)
                        .unwrap_or(ShimRef::Unknown);
                }
            }
            None => missing.push(*ev),
        }
    }
    assemble(&missing, true, shim, vec![])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> toml::Value {
        toml::from_str(s).unwrap()
    }

    const CMD: &str = "PIXTUOID_SOURCE=kimi '/opt/bin/pixtuoid-hook'";

    #[test]
    fn config_dir_honors_kimi_code_home_then_default() {
        assert_eq!(
            resolve_config_dir(Some("/custom/kimi".into()), Some("/home/u".into())).unwrap(),
            PathBuf::from("/custom/kimi")
        );
        assert_eq!(
            resolve_config_dir(None, Some("/home/u".into())).unwrap(),
            PathBuf::from("/home/u").join(".kimi-code")
        );
    }

    #[test]
    fn an_unresolved_home_names_exactly_what_this_platform_reads() {
        let read = [if cfg!(windows) { "USERPROFILE" } else { "HOME" }];
        assert_eq!(
            resolve_config_dir(Some("/custom/kimi".into()), None)
                .unwrap_err()
                .to_string(),
            io::home_unset("the home Kimi Code needs", &read.join("/")).to_string()
        );
        temp_env::with_var_unset("KIMI_CODE_HOME", || {
            io::assert_each_home_input_resolves_alone(&read, || kimi_config_dir().ok());
        });
    }

    #[test]
    fn default_config_path_honors_kimi_code_home_env() {
        let home = tempfile::tempdir().unwrap();
        let custom = home.path().join("custom");
        let pinned = [
            ("HOME", Some(home.path())),
            ("USERPROFILE", Some(home.path())),
        ];
        temp_env::with_vars(pinned, || {
            temp_env::with_var("KIMI_CODE_HOME", Some(&custom), || {
                assert_eq!(default_config_path().unwrap(), custom.join("config.toml"));
            });
            temp_env::with_var("KIMI_CODE_HOME", Some(""), || {
                assert_eq!(
                    default_config_path().unwrap(),
                    home.path().join(".kimi-code").join("config.toml"),
                    "a blank override reads as unset"
                );
            });
        });
    }

    #[test]
    fn detect_installed_probes_the_data_root_not_the_config_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("kimi");
        let vars = [
            ("HOME", Some(tmp.path())),
            ("USERPROFILE", Some(tmp.path())),
            ("KIMI_CODE_HOME", Some(root.as_path())),
        ];
        temp_env::with_vars(vars, || {
            assert!(
                !(crate::install::target::KIMI.presence_probe)(),
                "an absent data root must not detect"
            );

            std::fs::create_dir_all(&root).unwrap();
            assert!(
                (crate::install::target::KIMI.presence_probe)(),
                "an existing data root must detect even with no config.toml"
            );
        });
    }

    #[test]
    fn install_creates_one_entry_per_event_with_command_and_timeout() {
        let out = merge_install("", CMD).unwrap();
        assert!(out.changed);
        let v = parse(&out.content);
        let arr = v["hooks"].as_array().unwrap();
        assert_eq!(arr.len(), KIMI_EVENTS.len());
        for (entry, ev) in arr.iter().zip(KIMI_EVENTS) {
            assert_eq!(entry["event"].as_str().unwrap(), *ev);
            assert_eq!(entry["command"].as_str().unwrap(), CMD);
            assert_eq!(
                entry["timeout"].as_integer().unwrap(),
                KIMI_HOOK_TIMEOUT_SECS
            );
            assert!(
                entry.get("_pixtuoid").is_none(),
                "must NOT write a sentinel (Kimi rejects extra fields)"
            );
            assert!(
                is_managed_command(entry["command"].as_str().unwrap()),
                "our entry must be self-detecting"
            );
        }
    }

    #[test]
    fn install_is_idempotent_and_replaces_across_paths() {
        let a = merge_install("", CMD).unwrap();
        let b = merge_install(&a.content, CMD).unwrap();
        assert!(!b.changed, "same-command re-install is a semantic no-op");
        let c = merge_install(
            &a.content,
            "PIXTUOID_SOURCE=kimi '/usr/local/bin/pixtuoid-hook'",
        )
        .unwrap();
        assert_eq!(
            parse(&c.content)["hooks"].as_array().unwrap().len(),
            KIMI_EVENTS.len(),
            "path change must not duplicate entries"
        );
    }

    #[test]
    fn install_preserves_user_hooks_and_other_keys() {
        let user = r#"
default_model = "kimi-for-coding"

[providers.moonshot]
api_key = "secret"

[[hooks]]
event = "Notification"
command = "terminal-notifier -message done"
"#;
        let out = merge_install(user, CMD).unwrap();
        let v = parse(&out.content);
        assert_eq!(v["default_model"].as_str(), Some("kimi-for-coding"));
        assert_eq!(
            v["providers"]["moonshot"]["api_key"].as_str(),
            Some("secret"),
            "unrelated provider/key config survives"
        );
        let arr = v["hooks"].as_array().unwrap();
        assert_eq!(arr.len(), 1 + KIMI_EVENTS.len());
        assert!(
            arr.iter()
                .any(|e| e["command"].as_str() == Some("terminal-notifier -message done")),
            "the user's own hook must be preserved"
        );
    }

    #[test]
    fn uninstall_removes_only_managed_entries() {
        let user = "[[hooks]]\nevent = \"Notification\"\ncommand = \"my-own-hook\"\n";
        let installed = merge_install(user, CMD).unwrap();
        let cleaned = merge_uninstall(&installed.content).unwrap();
        assert!(cleaned.changed);
        let v = parse(&cleaned.content);
        let arr = v["hooks"].as_array().unwrap();
        assert_eq!(arr.len(), 1, "only the user's own hook remains");
        assert_eq!(arr[0]["command"].as_str(), Some("my-own-hook"));
    }

    #[test]
    fn codeislands_kimi_hook_is_never_ours() {
        let user = "[[hooks]]\nevent = \"Stop\"\ncommand = \"/Users/jane/.codeisland/codeisland-bridge --source kimi\"\n";
        assert!(!merge_uninstall(user).unwrap().changed);
        let installed = merge_install(user, CMD).unwrap();
        let cleaned = merge_uninstall(&installed.content).unwrap();
        assert_eq!(parse(&cleaned.content), parse(user));
    }

    #[test]
    fn uninstall_of_pixtuoid_only_install_drops_the_hooks_array() {
        let installed = merge_install("", CMD).unwrap();
        let cleaned = merge_uninstall(&installed.content).unwrap();
        let v = parse(&cleaned.content);
        assert!(
            v.get("hooks").is_none(),
            "a pixtuoid-only [[hooks]] must be fully removed, got {v}"
        );
    }

    #[test]
    fn uninstall_no_managed_hooks_is_a_noop() {
        let user = "[[hooks]]\nevent = \"Notification\"\ncommand = \"echo hi\"\n";
        let out = merge_uninstall(user).unwrap();
        assert!(!out.changed, "no managed entries → semantic no-op");
    }

    #[test]
    fn merge_install_rejects_invalid_toml() {
        assert!(merge_install("not = valid = toml", CMD).is_err());
    }

    #[test]
    fn verify_schema_passes_full_install_and_flags_missing_and_absent() {
        use crate::install::verify::ShimRef;
        let full = merge_install("", CMD).unwrap().content;
        let sound = verify_schema(&full);
        assert!(sound.issues.is_empty(), "{:?}", sound.issues);
        assert_ne!(sound.shim, ShimRef::Unknown);
        assert_eq!(
            sound.shim,
            ShimRef::Absolute(PathBuf::from("/opt/bin/pixtuoid-hook"))
        );

        let partial = "[[hooks]]\nevent = \"SessionStart\"\ncommand = \"PIXTUOID_SOURCE=kimi '/x/pixtuoid-hook'\"\n";
        let p = verify_schema(partial);
        let absent: Vec<&str> = KIMI_EVENTS
            .iter()
            .copied()
            .filter(|ev| *ev != "SessionStart")
            .collect();
        assert_eq!(
            p.issues,
            [format!(
                "missing hook entries for: {} (an older pixtuoid install, or an upstream \
                 config-schema change, orphaned them)",
                absent.join(", ")
            )]
        );

        let none = verify_schema("[[hooks]]\nevent = \"Notification\"\ncommand = \"echo hi\"\n");
        assert!(
            none.issues.iter().any(|i| i.contains("--source kimi")),
            "the no-managed message must name the command marker, not a sentinel, got {:?}",
            none.issues
        );
    }

    #[test]
    fn verify_schema_reports_broken_on_unparseable_toml() {
        use crate::install::verify::ShimRef;
        let res = verify_schema("not = = toml");
        assert_eq!(res.shim, ShimRef::Unknown);
        assert_eq!(res.issues, ["config.toml no longer parses as TOML"]);
    }

    #[cfg(unix)]
    #[test]
    fn hook_command_is_the_env_prefix_shell_form() {
        let cmd = hook_command(Path::new("/opt/bin/pixtuoid-hook"), false).unwrap();
        assert_eq!(cmd, "PIXTUOID_SOURCE=kimi '/opt/bin/pixtuoid-hook'");
        assert!(
            is_managed_command(&cmd),
            "the written command must self-detect"
        );
    }

    #[test]
    #[cfg(windows)]
    fn hook_command_emits_bare_form_with_source_flag_on_windows() {
        let cmd = hook_command(Path::new(r"C:\tools\pixtuoid-hook.exe"), false).unwrap();
        assert_eq!(cmd, r"C:\tools\pixtuoid-hook.exe --source kimi");
        assert!(
            is_managed_command(&cmd),
            "the Windows form must self-detect"
        );
    }

    #[test]
    #[cfg(unix)]
    fn hook_command_errors_on_non_utf8_path() {
        use std::os::unix::ffi::OsStrExt;
        let bad = Path::new(std::ffi::OsStr::from_bytes(b"/x/\xff/pixtuoid-hook"));
        assert!(hook_command(bad, false).is_err());
    }

    #[test]
    fn managed_command_detects_both_platform_forms_and_ignores_foreign() {
        for ours in [
            "PIXTUOID_SOURCE=kimi '/opt/pixtuoid-hook'",
            "PIXTUOID_SOURCE=kimi '/opt/renamed'",
            r"C:\bin\pixtuoid-hook.exe --source kimi",
            r"C:\bin\renamed.exe --source kimi",
            r#"C":\my tools\renamed.exe" --source kimi"#,
            r"\\srv\share\renamed.exe --source kimi",
            // As v0.24.0 wrote it.
            r"C:\O'Brien\renamed.exe --source kimi",
        ] {
            assert!(is_managed_command(ours), "{ours}");
        }
        for theirs in [
            "PIXTUOID_SOURCE=codex '/opt/pixtuoid-hook'",
            r"C:\bin\pixtuoid-hook.exe --source codex",
            r"C:\bin\renamed.exe --source codex",
            "terminal-notifier -message done",
            "bridge.exe --source kimi",
            r#""C:\my tools\bridge.exe" --source kimi"#,
            r"C:\my tools\bridge.exe --source kimi",
            r#""C:\bin\bridge.exe" send --stdin --source kimi"#,
            r"C:\bin\bridge.exe --source kimi --event Stop",
        ] {
            assert!(!is_managed_command(theirs), "{theirs}");
        }
    }

    #[test]
    fn every_registered_kimi_event_decodes() {
        use pixtuoid_core::source::decoder::decode_hook_payload;
        for ev in KIMI_EVENTS {
            let payload = serde_json::json!({
                "hook_event_name": ev,
                "session_id": "s",
                "cwd": "/repo",
                "tool_name": "Bash",
                "tool_call_id": "t1",
                "_pixtuoid_source": SOURCE_NAME,
            });
            assert!(
                decode_hook_payload(payload).is_ok(),
                "registered Kimi hook {ev:?} has no decoder arm — it would bail as \
                 unsupported. Add an arm in pixtuoid-core source/kimi.rs (or the shared arms)."
            );
        }
    }
}
