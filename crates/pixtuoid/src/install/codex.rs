use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde_json::json;

use crate::install::host_plugin::{self, NAME};
use crate::install::target::{CliConfig, HostRegistration, PluginCopy, Refresh, Unregistered};
use crate::install::verify::{SchemaParse, ShimRef};
use crate::install::{io, merge};
use pixtuoid_core::source::codex::{CodexHomeUnresolved, HOME_ENV};

pub(crate) const CODEX_EVENTS: &[&str] = &[
    "SessionStart",
    "PreToolUse",
    "PostToolUse",
    "UserPromptSubmit",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "PermissionRequest",
    // Fires at GRACEFUL teardown only → an immediate clean exit walk; abrupt
    // exits still ride the probe ladder + short-idle reap.
    "SessionEnd",
];

/// The `codex plugin` subcommands that add and remove one.
const PLUGIN_ADD: &str = "add";
const PLUGIN_REMOVE: &str = "remove";
/// The `codex plugin marketplace` subcommands that add and remove one: a
/// separate upstream enum.
const MARKETPLACE_ADD: &str = "add";
const MARKETPLACE_REMOVE: &str = "remove";
/// The `config.toml` tables and keys a marketplace and a plugin are recorded in.
const MARKETPLACES: &str = "marketplaces";
const SOURCE: &str = "source";
const PLUGINS: &str = "plugins";
const ENABLED: &str = "enabled";
/// Where in a marketplace root Codex reads its manifest.
const MARKETPLACE_MANIFEST: &str = ".agents/plugins/marketplace.json";
/// Where under Codex's home it caches an installed plugin.
const PLUGINS_CACHE: &str = "plugins/cache";
/// The version directory a version-less plugin lands in.
const LOCAL_VERSION: &str = "local";

/// Codex loads the hooks through its plugin system: a local marketplace it records in
/// place, and a plugin `codex plugin add` copies into its cache.
pub(crate) const HOST: HostRegistration = HostRegistration {
    cli: CLI,
    register,
    unregister,
    is_registered,
    home,
    refresh: Refresh::Recopy(PluginCopy {
        stale: copy_is_stale,
        recopy: add_plugin,
    }),
    // Written through v0.19.0: an untrusted config.toml hook is skipped
    // (`codex-rs/hooks/src/engine/discovery.rs:917-923`), but the startup hook review
    // returns on every launch because "continue without trusting" isn't saved
    // (`codex-rs/tui/src/startup_hooks_review.rs:144-146`, rust-v0.167.2).
    shim_hooks: Some(CliConfig {
        path: config_toml,
        strip: merge::strip_shim_toml,
    }),
};

const CLI: io::HostCli = io::HostCli { command: "codex" };

pub(crate) fn default_config_path() -> Result<PathBuf> {
    host_plugin::owned_path("codex-plugin", host_plugin::HOOKS_FILE)
}

/// Core's [`codex_home`](pixtuoid_core::source::codex::codex_home), the watcher's.
fn home() -> Result<PathBuf> {
    pixtuoid_core::source::codex::codex_home().map_err(remedy)
}

/// Each cause [`home`] resolves none for, worded as its remedy.
fn remedy(unresolved: CodexHomeUnresolved) -> anyhow::Error {
    match unresolved {
        CodexHomeUnresolved::NotADirectory(set) => anyhow!(
            "{HOME_ENV} is {}, which is no directory, so codex itself won't start; create it or unset {HOME_ENV}",
            crate::display_path(&set)
        ),
        CodexHomeUnresolved::NoHome => io::home_unset(
            "Codex's home",
            &pixtuoid_core::source::codex::codex_home_inputs().join("/"),
        ),
    }
}

/// Codex's own config, where it records the marketplace and the plugin's enablement.
fn config_toml() -> Result<PathBuf> {
    Ok(home()?.join("config.toml"))
}

/// Codex is present when its config is: an empty ~/.codex says nothing.
pub(crate) fn detect_installed() -> bool {
    config_toml().is_ok_and(|p| crate::install::target::config_present(&p))
}

/// The Codex hook `command`, which Codex runs on Windows too unless the entry sets a
/// `commandWindows`
/// (<https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/hooks/src/engine/discovery.rs#L735-L739>).
/// The forms themselves are [`crate::install::hook_cmd::shell_hook_command`]'s.
pub(crate) fn hook_command(resolved: &Path, _explicit: bool) -> Result<String> {
    // `_explicit` is Claude's bare-name-vs-absolute switch — Codex always
    // embeds the absolute path, so the flag changes nothing here.
    let p = merge::hook_path_str(resolved)?;
    crate::install::hook_cmd::shell_hook_command(p, pixtuoid_core::source::codex::SOURCE_NAME)
}

/// SECONDS, one value for every event: Codex lowers a `SessionEnd` that asks for more,
/// and warns
/// (<https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/hooks/src/engine/discovery.rs#L1082-L1094>).
const HOOK_TIMEOUT_SECS: u64 = 3;

pub(crate) fn render_hooks(hook_cmd: &str) -> Result<String> {
    // No `matcher`: without one a group matches every occurrence
    // (<https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/hooks/src/events/common.rs#L179-L184>).
    let group = json!({
        "hooks": [{
            "type": "command",
            "command": hook_cmd,
            "timeout": HOOK_TIMEOUT_SECS,
            "statusMessage": "pixtuoid visualizer",
        }]
    });
    host_plugin::render_hooks(CODEX_EVENTS, &group)
}

pub(crate) fn verify_schema(content: &str) -> SchemaParse {
    host_plugin::verify_hooks(content, host_plugin::CLAUDE_SHAPE, CODEX_EVENTS)
}

pub(crate) fn installed_shim(content: &str) -> ShimRef {
    verify_schema(content).shim
}

fn marketplace_manifest(root: &Path) -> PathBuf {
    MARKETPLACE_MANIFEST
        .split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

fn register(config: &Path) -> Result<()> {
    let (plugin, root) = host_plugin::layout(config, host_plugin::HOOKS_FILE)?;
    host_plugin::write_manifests(&[
        (
            marketplace_manifest(root),
            json!({
                "name": NAME,
                "plugins": [{
                    "name": NAME,
                    "source": { "source": "local", "path": host_plugin::relative_source(plugin)? },
                }],
            }),
        ),
        (
            plugin.join(".codex-plugin").join("plugin.json"),
            // No `version`: Codex then copies the plugin to a `local` dir
            // (https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/core-plugins/src/store.rs#L429-L436),
            // so no release moves what it runs.
            json!({
                "name": NAME,
                "description": "Sends Codex's session events to the pixtuoid office",
            }),
        ),
    ])?;
    // A repeat add of the same local source is a no-op, and of another source an
    // error (https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/core-plugins/src/marketplace_add.rs#L119-L145).
    if marketplace_moved_from(root)? {
        remove_marketplace()?;
    }
    CLI.run(&[
        "plugin".as_ref(),
        "marketplace".as_ref(),
        MARKETPLACE_ADD.as_ref(),
        root.as_os_str(),
    ])?;
    add_plugin()
}

/// Whether Codex records our marketplace from a dir other than `root`. `codex plugin
/// marketplace add` records a local source as `[marketplaces.<name>] source`, canonicalized
/// (`codex-rs/core-plugins/src/marketplace_add.rs:336-358` and
/// `marketplace_add/source.rs:149-163` @ rust-v0.162.1).
fn marketplace_moved_from(root: &Path) -> Result<bool> {
    let doc = read_codex_config()?;
    let Some(source) = doc
        .get(MARKETPLACES)
        .and_then(|m| m.get(NAME))
        .and_then(|m| m.get(SOURCE))
        .and_then(toml::Value::as_str)
    else {
        return Ok(false);
    };
    host_plugin::moved_from(source, root)
}

fn remove_marketplace() -> Result<()> {
    CLI.run(&[
        "plugin".as_ref(),
        "marketplace".as_ref(),
        MARKETPLACE_REMOVE.as_ref(),
        NAME.as_ref(),
    ])?;
    Ok(())
}

/// Copy the plugin into Codex's cache, replacing an older copy, and enable it
/// (<https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/core-plugins/src/manager.rs#L2572-L2605>).
fn add_plugin() -> Result<()> {
    CLI.run(&[
        "plugin".as_ref(),
        PLUGIN_ADD.as_ref(),
        host_plugin::plugin_id().as_ref(),
    ])?;
    Ok(())
}

/// Whether the hooks file Codex runs, under [`PLUGINS_CACHE`]`/<marketplace>/
/// <plugin>/`[`LOCAL_VERSION`]
/// (<https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/core-plugins/src/store.rs#L112-L120>),
/// differs from ours at `config`. A missing copy differs.
fn copy_is_stale(config: &Path) -> Result<bool> {
    let copy = PLUGINS_CACHE
        .split('/')
        .chain([NAME, NAME, LOCAL_VERSION])
        .chain(host_plugin::HOOKS_FILE.iter().copied())
        .fold(home()?, |p, c| p.join(c));
    Ok(io::read_config(&copy)? != io::read_config(config)?)
}

/// Reads Codex's config first, so a disconnect with nothing registered starts no CLI.
fn unregister(config: &Path) -> Result<Unregistered> {
    let (_, root) = host_plugin::layout(config, host_plugin::HOOKS_FILE)?;
    let doc = read_codex_config()?;
    let installed = plugin_entry(&doc).is_some();
    // The table `marketplace_moved_from` reads the source from.
    let listed = doc.get(MARKETPLACES).and_then(|m| m.get(NAME)).is_some();
    if !installed && !listed {
        host_plugin::remove_if_ours(root, &marketplace_manifest(root), host_plugin::names_us)?;
        return Ok(Unregistered::Absent);
    }
    if CLI.find()?.is_none() {
        // A marketplace Codex still lists must keep its manifest.
        tracing::warn!("codex not on PATH; leaving the pixtuoid plugin registered");
        return Ok(Unregistered::Unreachable);
    }
    if installed {
        CLI.run(&[
            "plugin".as_ref(),
            PLUGIN_REMOVE.as_ref(),
            host_plugin::plugin_id().as_ref(),
        ])?;
    }
    if listed {
        remove_marketplace()?;
    }
    host_plugin::remove_if_ours(root, &marketplace_manifest(root), host_plugin::names_us)?;
    Ok(Unregistered::Removed)
}

fn is_registered(config: &Path) -> Result<bool> {
    let doc = read_codex_config()?;
    let enabled = plugin_entry(&doc)
        .and_then(|e| e.get(ENABLED))
        .and_then(toml::Value::as_bool);
    if enabled != Some(true) {
        return Ok(false);
    }
    let (_, root) = host_plugin::layout(config, host_plugin::HOOKS_FILE)?;
    Ok(!marketplace_moved_from(root)?)
}

/// Where `codex plugin add` records the plugin and whether it is enabled
/// (<https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/config/src/plugin_edit.rs#L90-L103>).
fn plugin_entry(doc: &toml::Table) -> Option<&toml::Value> {
    doc.get(PLUGINS)?.get(host_plugin::plugin_id().as_str())
}

/// An empty table for a missing or empty file.
fn read_codex_config() -> Result<toml::Table> {
    let path = config_toml()?;
    let content = io::read_config(&path)?;
    merge::parse_toml(&content).with_context(|| format!("parsing {}", crate::display_path(&path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(s: &str) -> toml::Value {
        toml::from_str(s).unwrap()
    }

    /// One event as a pixtuoid from before the plugin merged it into config.toml.
    const LEGACY: &str = r#"
[[hooks.PreToolUse]]
[[hooks.PreToolUse.hooks]]
type = "command"
command = "PIXTUOID_SOURCE=codex '/x/pixtuoid-hook'"
timeout = 5
statusMessage = "pixtuoid visualizer"
_pixtuoid = true
"#;

    #[test]
    fn the_hooks_file_sits_in_pixtuoids_own_codex_marketplace() {
        let base = std::env::temp_dir().join("pixtuoid-xdg");
        temp_env::with_var("XDG_CONFIG_HOME", Some(&base), || {
            assert_eq!(
                default_config_path().unwrap(),
                base.join("pixtuoid/codex-plugin/pixtuoid/hooks/hooks.json")
            );
        });
    }

    #[test]
    fn a_marketplace_added_from_another_dir_is_not_registered() {
        let tmp = tempfile::tempdir().unwrap();
        let (ours, theirs) = (tmp.path().join("ours"), tmp.path().join("moved-from"));
        for dir in [&ours, &theirs] {
            std::fs::create_dir(dir).unwrap();
        }
        let config = (host_plugin::HOOKS_FILE.iter()).fold(ours.join("plugin"), |p, f| p.join(f));
        let registered = |marketplace: &str| {
            let doc = format!(
                "{marketplace}\n[plugins.\"{}\"]\nenabled = true\n",
                host_plugin::plugin_id()
            );
            std::fs::write(tmp.path().join("config.toml"), doc).unwrap();
            is_registered(&config).unwrap()
        };
        let added_from =
            |dir: &Path| format!("[marketplaces.{NAME}]\nsource = '{}'", dir.display());
        temp_env::with_var("CODEX_HOME", Some(tmp.path()), || {
            assert!(registered(&added_from(&ours)));
            assert!(!registered(&added_from(&theirs)));
            assert!(registered(""), "no recorded source to judge");
        });
    }

    #[test]
    fn codex_config_honors_codex_home() {
        let tmp = tempfile::tempdir().unwrap();
        temp_env::with_var("CODEX_HOME", Some(tmp.path()), || {
            assert_eq!(config_toml().unwrap(), tmp.path().join("config.toml"));
        });
        let missing = tmp.path().join("missing");
        temp_env::with_var("CODEX_HOME", Some(&missing), || {
            let err = format!("{:#}", config_toml().unwrap_err());
            assert!(err.contains("which is no directory"), "{err}");
        });
    }

    #[test]
    fn an_unresolved_home_names_exactly_what_this_platform_reads() {
        let read: &[&str] = if cfg!(windows) {
            &["CODEX_HOME"]
        } else {
            &["CODEX_HOME", "HOME"]
        };
        assert_eq!(
            remedy(CodexHomeUnresolved::NoHome).to_string(),
            io::home_unset("Codex's home", &read.join("/")).to_string()
        );
        io::assert_each_home_input_resolves_alone(read, || {
            pixtuoid_core::source::codex::codex_home().ok()
        });
    }

    #[test]
    fn a_codex_home_that_is_no_directory_reads_absent() {
        let probe = crate::install::target::CODEX.presence_probe;
        let tmp = tempfile::tempdir().unwrap();
        // Codex can't start under it, so setup and onboarding must not offer it.
        temp_env::with_var("CODEX_HOME", Some(tmp.path().join("codx")), || {
            assert!(!probe(), "a CODEX_HOME that is no directory");
        });
        temp_env::with_var("CODEX_HOME", Some(tmp.path()), || {
            assert!(!probe(), "a CODEX_HOME holding no config.toml");
            std::fs::write(tmp.path().join("config.toml"), "").unwrap();
            assert!(probe(), "a CODEX_HOME holding its config.toml");
        });
    }

    #[test]
    fn every_event_runs_the_shim_with_no_matcher_and_reads_it_back() {
        let cmd = "PIXTUOID_SOURCE=codex '/opt/bin/pixtuoid-hook'";
        let doc: serde_json::Value = serde_json::from_str(&render_hooks(cmd).unwrap()).unwrap();
        let hooks = doc["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), CODEX_EVENTS.len());
        for ev in CODEX_EVENTS {
            let group = &hooks[*ev][0];
            assert!(group.get("matcher").is_none(), "{ev}: {group}");
            assert_eq!(group["hooks"][0]["command"], json!(cmd));
            assert!(
                group["hooks"][0]
                    .get(crate::install::SENTINEL_KEY)
                    .is_none()
            );
        }
        assert_eq!(
            doc.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["hooks"],
            "Codex's `HooksFile` is `deny_unknown_fields` (`codex-rs/config/src/hook_config.rs` @ rust-v0.162.1)"
        );
        let v = verify_schema(&render_hooks(cmd).unwrap());
        assert!(v.issues.is_empty(), "{:?}", v.issues);
        #[cfg(unix)]
        assert_eq!(
            v.shim,
            ShimRef::Absolute(PathBuf::from("/opt/bin/pixtuoid-hook"))
        );
    }

    #[test]
    fn session_end_asks_for_no_more_time_than_codex_allows() {
        // <https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/hooks/src/events/session_end.rs#L23>
        const SESSION_END_MAX_TIMEOUT_SEC: u64 = 3;
        let doc: serde_json::Value =
            serde_json::from_str(&render_hooks("/opt/bin/pixtuoid-hook").unwrap()).unwrap();
        let timeout = doc["hooks"]["SessionEnd"][0]["hooks"][0]["timeout"]
            .as_u64()
            .unwrap();
        assert!(timeout <= SESSION_END_MAX_TIMEOUT_SEC, "{timeout} s");
    }

    #[test]
    fn uninstall_no_pixtuoid_hooks_reports_unchanged() {
        let cfg = "model = \"o1\"\n\n[[hooks.PreToolUse]]\nmatcher = \"*\"\n\n[[hooks.PreToolUse.hooks]]\ntype = \"command\"\ncommand = \"/usr/bin/mytool\"\n";
        let out = merge::strip_shim_toml(cfg).unwrap();
        assert!(!out.changed, "no managed entries → semantic no-op");
    }

    #[test]
    fn uninstall_keeps_user_handler_in_mixed_group() {
        let mut v = parse(LEGACY);
        let group = &mut v["hooks"]["PreToolUse"].as_array_mut().unwrap()[0];
        group["hooks"]
            .as_array_mut()
            .unwrap()
            .push(toml::Value::Table({
                let mut t = toml::value::Table::new();
                t.insert("type".into(), "command".into());
                t.insert("command".into(), "/usr/bin/mytool".into());
                t
            }));
        let cleaned = merge::strip_shim_toml(&toml::to_string_pretty(&v).unwrap()).unwrap();
        assert!(cleaned.changed, "the managed handler was removed");
        let cv = parse(&cleaned.content);
        let arr = cv["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(arr.len(), 1, "group kept (user handler remains)");
        let hooks = arr[0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0]["command"].as_str().unwrap(), "/usr/bin/mytool");
    }

    #[test]
    fn uninstall_removes_empty_groups_and_events() {
        let cleaned = merge::strip_shim_toml(LEGACY).unwrap();
        assert!(cleaned.changed);
        let v = parse(&cleaned.content);
        assert!(
            v.get("hooks").is_none(),
            "all managed → hooks table dropped: {}",
            cleaned.content
        );
    }

    /// `hook_cmd::invokes_shim` keys on the command, so a hand-written entry that runs
    /// the shim goes as one a release wrote does.
    #[test]
    fn uninstall_takes_a_hand_written_shim_entry_too() {
        let cfg = r#"
[[hooks.PreToolUse]]
matcher = "*"
[[hooks.PreToolUse.hooks]]
type = "command"
command = "/hand/written/pixtuoid-hook"
"#;
        let cleaned = merge::strip_shim_toml(cfg).unwrap();
        assert!(cleaned.changed);
        assert!(
            parse(&cleaned.content).get("hooks").is_none(),
            "{}",
            cleaned.content
        );
    }

    #[test]
    #[cfg(windows)]
    fn hook_command_emits_bare_form_with_source_flag_on_windows() {
        let cmd = hook_command(std::path::Path::new(r"C:\tools\pixtuoid-hook.exe"), false).unwrap();
        assert_eq!(cmd, r"C:\tools\pixtuoid-hook.exe --source codex");
    }

    #[test]
    #[cfg(unix)]
    fn hook_command_errors_on_non_utf8_path() {
        use std::os::unix::ffi::OsStrExt;
        let bad = std::path::Path::new(std::ffi::OsStr::from_bytes(b"/x/\xff/pixtuoid-hook"));
        assert!(hook_command(bad, false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn hook_command_prefixes_source_for_valid_path() {
        let cmd = hook_command(std::path::Path::new("/opt/bin/pixtuoid-hook"), false).unwrap();
        assert_eq!(cmd, "PIXTUOID_SOURCE=codex '/opt/bin/pixtuoid-hook'");
    }

    #[cfg(unix)]
    #[test]
    fn hook_command_quotes_path_with_spaces() {
        let cmd = hook_command(
            std::path::Path::new("/Users/Jane Doe/bin/pixtuoid-hook"),
            false,
        )
        .unwrap();
        assert_eq!(
            cmd,
            "PIXTUOID_SOURCE=codex '/Users/Jane Doe/bin/pixtuoid-hook'"
        );
    }

    #[test]
    fn uninstall_strips_a_hand_inlined_legacy_handler() {
        let cfg = "hooks = { Stop = [{ hooks = [{ command = \"PIXTUOID_SOURCE=codex '/x/pixtuoid-hook'\" }] }] }\n";
        let out = merge::strip_shim_toml(cfg).unwrap();
        assert!(out.changed);
        assert!(
            parse(&out.content).get("hooks").is_none(),
            "{}",
            out.content
        );
    }

    #[test]
    fn uninstall_doc_without_hooks_returns_unchanged() {
        let out = merge::strip_shim_toml("model = \"o1\"\n").unwrap();
        assert!(!out.changed, "no [hooks] → nothing to remove");
    }

    #[test]
    fn every_registered_codex_event_decodes() {
        use pixtuoid_core::source::decoder::decode_hook_payload;
        for ev in CODEX_EVENTS {
            // A complete-enough payload: `agent_id` satisfies SubagentStart/Stop;
            // the rest is ignored by events that don't need it.
            let payload = serde_json::json!({
                "hook_event_name": ev,
                "session_id": "sess",
                "agent_id": "child",
                "cwd": "/repo",
                "_pixtuoid_source": "codex",
            });
            assert!(
                decode_hook_payload(payload).is_ok(),
                "registered Codex hook {ev:?} has no decoder arm — it would bail \
                 as unsupported. Add an arm in pixtuoid-core source/decoder.rs."
            );
        }
    }
}
