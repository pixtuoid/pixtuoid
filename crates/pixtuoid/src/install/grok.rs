//! grok (Grok Build) hook install target — a wholly-owned drop-in JSON file.
//!
//! grok discovers hooks from every `*.json` in `{grok_home}/hooks/` (global
//! scope, run once the folder is trusted, which a headless run assumes:
//! `10-hooks.md:68`, `:86` of the user guide grok unpacks into
//! `{grok_home}/docs/user-guide/`), so pixtuoid writes its OWN file
//! `{grok_home}/hooks/pixtuoid.json` and never merges into a shared settings
//! file. A disconnect replaces it with a sentinel-free empty stub because
//! the write-only orchestrator cannot delete.
//!
//! **Source attribution rides the handler `env` map** ([`SOURCE_ENV`] set to
//! [`SOURCE_NAME`](pixtuoid_core::source::grok::SOURCE_NAME)), NOT a command argument: grok's
//! runner injects handler env into the hook process on every platform, and an argument-less
//! absolute path is DIRECT-exec'd, avoiding grok's shell heuristic entirely.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{Value, json};

use crate::install::hook_cmd::SOURCE_ENV;
use crate::install::io;
use crate::install::verify::{SchemaParse, ShimRef};

/// The KEY is the detection signal; the value is only a human note for anyone
/// who opens the file.
const SENTINEL_KEY: &str = "_pixtuoid";
const SENTINEL_NOTE: &str =
    "managed by pixtuoid — disconnect grok in the Sources panel (press s) to remove";

/// Written on uninstall: a valid hooks file registering nothing, WITHOUT the
/// sentinel, so a re-uninstall is a clean no-op.
pub(crate) const REMOVED_STUB: &str = "{\n  \"_note\": \"pixtuoid hooks removed by disconnecting grok in pixtuoid's Sources panel (press s).\",\n  \"hooks\": {}\n}\n";

/// SECONDS — grok's settings-file unit. A gate (`PreToolUse`, `Stop`) holds its
/// turn while it runs, so this caps a wedged shim at 2s instead of the 5s
/// default, or `Stop`'s and `PostToolUse`'s 600 (`10-hooks.md:272`).
const HOOK_TIMEOUT_SECS: u64 = 2;

/// Registration keys (PascalCase; the wire `hookEventName` values are snake_case).
/// Every entry must decode — `every_registered_grok_event_decodes` pins it.
pub(crate) const GROK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionDenied",
    "Notification",
    // A turn's end, reported once however it ended (`10-hooks.md:104-109`): the
    // transcript holds none.
    "Stop",
    "StopFailure",
    "StopCancelled",
    "SubagentStart",
    "SubagentStop",
    "SessionEnd",
];

/// `{user_grok_home}/hooks/pixtuoid.json`: grok's hook discovery scans only
/// under `user_grok_home()`, so with neither GROK_HOME nor a home dir it scans
/// NOTHING, and writing into `grok_home()`'s cwd fallback would land hooks grok
/// never reads.
pub(crate) fn default_config_path() -> Result<PathBuf> {
    let home = pixtuoid_core::source::grok::user_grok_home().ok_or_else(home_unresolved)?;
    Ok(home.join("hooks").join("pixtuoid.json"))
}

fn home_unresolved() -> anyhow::Error {
    io::home_unset(
        "grok's home",
        &pixtuoid_core::source::grok::user_grok_home_inputs().join("/"),
    )
}

/// Presence probe for auto-detect: grok's OWN root or its canonical binary path,
/// NOT our hooks file — keying on our own artifact would chicken-and-egg
/// auto-detection.
pub(crate) fn detect_installed() -> bool {
    let home = pixtuoid_core::source::grok::grok_home();
    home.join("bin").join(grok_binary_name()).exists() || home.join("sessions").exists()
}

fn grok_binary_name() -> &'static str {
    if cfg!(windows) { "grok.exe" } else { "grok" }
}

/// grok's own shell heuristic, mirrored so `hook_command` knows when quoting is
/// needed: a command containing any of these (or starting `~`) runs via
/// `sh -c` / PowerShell; otherwise it is direct-exec'd.
fn needs_shell_route(cmd: &str) -> bool {
    cmd.starts_with('~')
        || cmd
            .chars()
            .any(|c| matches!(c, ' ' | '|' | '&' | ';' | '>' | '<' | '$'))
}

/// The command string: the bare absolute shim path when it direct-execs, else
/// quoted for the shell grok will route it through. The `--source` argument is
/// deliberately absent — attribution rides the handler `env` map, keeping the
/// command argument-less and therefore direct-exec'd on every platform.
///
/// A path containing `$` is REJECTED outright: grok env-expands `$VAR`/`${VAR}`
/// in the command string at LOAD time, before any quoting applies, so the
/// expansion mangles the path and the hooks silently never fire.
pub(crate) fn hook_command(resolved: &Path, _explicit: bool) -> Result<String> {
    let path = crate::install::merge::hook_path_str(resolved)?;
    if path.contains('$') {
        anyhow::bail!(
            "the hook binary path {} contains '$' — grok env-expands hook command \
             strings at load time, so this path cannot be installed faithfully; move the \
             shim, or point {} at a '$'-free absolute path",
            crate::display_path(resolved),
            crate::install::io::HOOK_OVERRIDE_ENV
        );
    }
    if !needs_shell_route(path) {
        return Ok(path.to_string());
    }
    #[cfg(unix)]
    {
        Ok(crate::install::hook_cmd::shell_single_quote(path))
    }
    #[cfg(windows)]
    {
        // A short form free of the route's metacharacters drops the command back
        // to the direct-exec path — immune to grok's shell cascade.
        if let Some(short) = crate::install::hook_cmd::windows_short_path(path)
            && !needs_shell_route(&short)
        {
            return Ok(short);
        }
        // No such short form: PowerShell, grok's default shell, runs this spelling, and
        // Git Bash, its fallback, reads the path in it but a syntax error in `& '…'`
        // (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-config/src/shell.rs#L66-L93>).
        // Under `GROK_SHELL=cmd` grok hands cmd the command as one argument
        // (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-config/src/shell.rs#L296-L300>),
        // whose quotes Rust escapes
        // (<https://doc.rust-lang.org/std/os/windows/process/trait.CommandExt.html#tymethod.raw_arg>),
        // so no quoted path runs there: the accepted residual.
        crate::install::hook_cmd::windows_word(path)
    }
}

pub(crate) fn installed_shim(content: &str) -> ShimRef {
    verify_schema(content).shim
}

pub(crate) fn holds_hooks(content: &str) -> Result<bool> {
    Ok(serde_json::from_str::<Value>(content)?
        .get(SENTINEL_KEY)
        .is_some())
}

pub(crate) fn render_hooks(hook_cmd: &str) -> Result<String> {
    let mut hooks = serde_json::Map::new();
    for event in GROK_EVENTS {
        // NO `matcher` key on ANY group: an absent one matches every fire
        // (`10-hooks.md:312`), where one naming a tool, a source or a reason
        // drops the rest.
        hooks.insert(
            (*event).to_string(),
            json!([{
                "hooks": [{
                    "type": "command",
                    "command": hook_cmd,
                    "timeout": HOOK_TIMEOUT_SECS,
                    "env": { SOURCE_ENV: pixtuoid_core::source::grok::SOURCE_NAME }
                }]
            }]),
        );
    }
    let file = json!({ SENTINEL_KEY: SENTINEL_NOTE, "hooks": hooks });
    Ok(format!("{}\n", serde_json::to_string_pretty(&file)?))
}

/// Install-schema verification. Checking EVERY registered event catches the
/// half-dead classes: an older install missing newly-registered events, and a
/// hand-added matcher that may drop the fires it doesn't name.
pub(crate) fn verify_schema(content: &str) -> SchemaParse {
    let Ok(doc) = serde_json::from_str::<Value>(content.trim()) else {
        return SchemaParse::broken("the grok hooks file no longer parses as JSON");
    };
    let mut issues = Vec::new();
    let mut shim = ShimRef::Unknown;
    let hooks = doc.get("hooks").and_then(|h| h.as_object());
    for event in GROK_EVENTS {
        let Some(groups) = hooks.and_then(|h| h.get(*event)).and_then(|g| g.as_array()) else {
            issues.push(format!(
                "registered grok event {event} has no hook entry — an older install"
            ));
            continue;
        };
        for group in groups {
            // `"*"` and `""` match every fire (`10-hooks.md:312`).
            if group
                .get("matcher")
                .is_some_and(|m| !matches!(m.as_str(), Some("*" | "")))
            {
                issues.push(format!(
                    "grok event {event} carries a matcher — it may drop the fires it doesn't name"
                ));
            }
            for handler in group
                .get("hooks")
                .and_then(|h| h.as_array())
                .into_iter()
                .flatten()
            {
                if handler
                    .pointer(&format!("/env/{SOURCE_ENV}"))
                    .and_then(|v| v.as_str())
                    != Some(pixtuoid_core::source::grok::SOURCE_NAME)
                {
                    issues.push(format!(
                        "grok event {event}'s handler lost its {SOURCE_ENV} env — events \
                         would attribute to claude-code and be dropped"
                    ));
                }
                if let Some(cmd) = handler.get("command").and_then(|c| c.as_str())
                    && let Some(path) = extract_shim_path(cmd)
                {
                    shim = ShimRef::Absolute(path);
                }
            }
        }
    }
    if matches!(shim, ShimRef::Unknown) {
        issues.push("could not read the shim path from the grok hooks file".to_string());
    }
    SchemaParse {
        issues,
        shim,
        ..Default::default()
    }
}

/// Undo `hook_command`'s shapes, and the `& '…'` that releases through v0.24.0 wrote for
/// PowerShell.
fn extract_shim_path(cmd: &str) -> Option<PathBuf> {
    let cmd = cmd.trim();
    let inner = if let Some(rest) = cmd.strip_prefix("& ") {
        rest.trim()
            .strip_prefix('\'')?
            .strip_suffix('\'')?
            .replace("''", "'")
    } else if cmd.starts_with('\'') {
        let [path] = <[String; 1]>::try_from(shell_words::split(cmd).ok()?).ok()?;
        path
    } else if cfg!(windows) {
        crate::install::hook_cmd::windows_program(cmd)
    } else {
        cmd.to_string()
    };
    (!inner.is_empty()).then(|| PathBuf::from(inner))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unresolved_home_names_exactly_what_this_platform_reads() {
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let read = ["GROK_HOME", home];
        assert_eq!(
            home_unresolved().to_string(),
            io::home_unset("grok's home", &read.join("/")).to_string()
        );
        io::assert_each_home_input_resolves_alone(
            &read,
            pixtuoid_core::source::grok::user_grok_home,
        );
    }

    #[test]
    fn the_presence_probe_reads_groks_sessions_root() {
        let home = tempfile::tempdir().unwrap();
        temp_env::with_vars(
            [
                ("GROK_HOME", Some(home.path())),
                ("HOME", Some(home.path())),
                ("USERPROFILE", Some(home.path())),
            ],
            || {
                let probe = crate::install::target::GROK.presence_probe;
                assert!(!probe());
                std::fs::create_dir(home.path().join("sessions")).unwrap();
                assert!(probe());
            },
        );
    }

    #[test]
    fn install_renders_every_registered_event_with_env_attribution() {
        let doc: Value =
            serde_json::from_str(&render_hooks("/opt/bin/pixtuoid-hook").unwrap()).unwrap();
        assert!(doc.get(SENTINEL_KEY).is_some(), "sentinel present");
        let hooks = doc["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), GROK_EVENTS.len());
        for event in GROK_EVENTS {
            let handler = &hooks[*event][0]["hooks"][0];
            assert_eq!(handler["command"], "/opt/bin/pixtuoid-hook");
            assert_eq!(handler["env"]["PIXTUOID_SOURCE"], "grok");
            assert_eq!(handler["timeout"], HOOK_TIMEOUT_SECS);
            assert!(
                hooks[*event][0].get("matcher").is_none(),
                "{event}: no matcher key — an absent one matches every fire"
            );
        }
    }

    #[test]
    fn only_the_installed_file_holds_hooks_and_the_stub_registers_none() {
        assert!(holds_hooks(&render_hooks("/opt/bin/pixtuoid-hook").unwrap()).unwrap());
        let removed = crate::install::target::GROK.removed();
        let doc: Value = serde_json::from_str(&removed).unwrap();
        assert_eq!(doc["hooks"], json!({}), "stub registers zero hooks");
        assert!(!holds_hooks(&removed).unwrap());
        assert!(!holds_hooks(r#"{"hooks":{"PreToolUse":[]}}"#).unwrap());
    }

    #[test]
    fn hook_command_is_bare_when_direct_execable_and_quoted_otherwise() {
        assert_eq!(
            hook_command(Path::new("/opt/bin/pixtuoid-hook"), false).unwrap(),
            "/opt/bin/pixtuoid-hook"
        );
        // On Windows the 8.3 short name is preferred first, but this fixture path
        // doesn't exist, so GetShortPathNameW fails.
        let spacey = hook_command(Path::new("/Users/Foo Bar/bin/pixtuoid-hook"), false).unwrap();
        #[cfg(unix)]
        assert_eq!(spacey, "'/Users/Foo Bar/bin/pixtuoid-hook'");
        #[cfg(windows)]
        assert_eq!(spacey, r#"/"Users/Foo Bar/bin/pixtuoid-hook""#);
        for p in ["/opt/bin/pixtuoid-hook", "/Users/Foo Bar/bin/pixtuoid-hook"] {
            let cmd = hook_command(Path::new(p), false).unwrap();
            assert_eq!(extract_shim_path(&cmd), Some(PathBuf::from(p)), "{cmd}");
        }
    }

    #[test]
    fn the_powershell_call_a_release_wrote_gives_back_its_path() {
        assert_eq!(
            extract_shim_path(r"& 'C:\Users\Bob O''Brien\pixtuoid-hook.exe'"),
            Some(PathBuf::from(r"C:\Users\Bob O'Brien\pixtuoid-hook.exe"))
        );
    }

    #[test]
    fn hook_command_rejects_a_dollar_path_loudly() {
        let err = hook_command(Path::new("/opt/$weird\x1b[2J/pixtuoid-hook"), false)
            .expect_err("a $-carrying path must be refused");
        let msg = format!("{err:#}");
        assert!(msg.contains("/opt/$weird[2J/pixtuoid-hook"), "{msg:?}");
        assert!(
            !msg.chars()
                .any(pixtuoid_core::source::decoder::is_terminal_unsafe),
            "{msg:?}"
        );
        // `--hook-path` no longer exists — clap rejects it, so the remedy the
        // bail names must be one the user can actually take.
        assert!(
            !msg.contains("--hook-path"),
            "the bail names a flag the CLI rejects: {msg}"
        );
        assert!(
            msg.contains(crate::install::io::HOOK_OVERRIDE_ENV),
            "the bail must name the escape hatch that works: {msg}"
        );
    }

    #[test]
    fn verify_flags_missing_events_a_lost_env_a_matcher_and_bad_json() {
        let installed = render_hooks("/opt/bin/pixtuoid-hook").unwrap();
        let sound = verify_schema(&installed);
        assert!(sound.issues.is_empty(), "{:?}", sound.issues);
        assert_eq!(
            sound.shim,
            ShimRef::Absolute(PathBuf::from("/opt/bin/pixtuoid-hook"))
        );

        let mut doc: Value = serde_json::from_str(&installed).unwrap();
        doc["hooks"]
            .as_object_mut()
            .unwrap()
            .remove("SubagentStart");
        assert_eq!(
            verify_schema(&doc.to_string()).issues,
            ["registered grok event SubagentStart has no hook entry \u{2014} an older install"]
        );

        let mut doc: Value = serde_json::from_str(&installed).unwrap();
        doc["hooks"]["SessionEnd"][0]["hooks"][0]["env"] = json!({});
        assert_eq!(
            verify_schema(&doc.to_string()).issues,
            [
                "grok event SessionEnd's handler lost its PIXTUOID_SOURCE env \u{2014} events \
              would attribute to claude-code and be dropped"
            ]
        );

        let mut doc: Value = serde_json::from_str(&installed).unwrap();
        for every_fire in ["*", ""] {
            doc["hooks"]["SessionStart"][0]["matcher"] = json!(every_fire);
            assert!(
                verify_schema(&doc.to_string()).issues.is_empty(),
                "{every_fire:?}"
            );
        }
        doc["hooks"]["SessionStart"][0]["matcher"] = json!("new");
        assert_eq!(
            verify_schema(&doc.to_string()).issues,
            [
                "grok event SessionStart carries a matcher \u{2014} it may drop the fires it doesn't name"
            ]
        );

        // The connect rewrites the whole file it owns.
        assert_eq!(
            verify_schema("not json").issues,
            ["the grok hooks file no longer parses as JSON"]
        );
    }

    #[test]
    fn every_registered_grok_event_decodes() {
        use pixtuoid_core::source::decoder::decode_hook_payload;
        for event in GROK_EVENTS {
            let mut wire = String::new();
            for (i, c) in event.chars().enumerate() {
                if c.is_uppercase() {
                    if i > 0 {
                        wire.push('_');
                    }
                    wire.extend(c.to_lowercase());
                } else {
                    wire.push(c);
                }
            }
            let mut payload = serde_json::json!({
                "_pixtuoid_source": "grok",
                "hookEventName": wire,
                "sessionId": "0197fa30-sess",
                "cwd": "/repo",
                "workspaceRoot": "/repo",
                "timestamp": "2026-07-16T12:00:00Z"
            });
            match *event {
                "PreToolUse" | "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
                    payload["toolName"] = serde_json::json!("run_terminal_command");
                    payload["toolUseId"] = serde_json::json!("c1");
                    payload["toolInput"] = serde_json::json!({"command": "ls"});
                }
                "Notification" => {
                    payload["notificationType"] = serde_json::json!("permission_prompt");
                }
                "UserPromptSubmit" => {
                    payload["promptId"] = serde_json::json!("p1");
                }
                "SubagentStart" => {
                    payload["subagentId"] = serde_json::json!("0197fa31-child");
                    payload["subagentType"] = serde_json::json!("explore");
                }
                _ => {}
            }
            assert!(
                decode_hook_payload(payload).is_ok(),
                "registered grok event {event} (wire {wire}) failed to decode — \
                 add an arm in source/grok.rs"
            );
        }
    }

    #[test]
    fn grok_events_pins_the_exact_registered_set() {
        crate::install::assert_event_roster(
            "GROK_EVENTS",
            GROK_EVENTS,
            &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "PostToolUseFailure",
                "PermissionDenied",
                "Notification",
                "Stop",
                "StopFailure",
                "StopCancelled",
                "SubagentStart",
                "SubagentStop",
                "SessionEnd",
            ],
        );
    }
}
