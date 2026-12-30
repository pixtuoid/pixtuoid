//! Hermes Agent hook install target — a Python PLUGIN its gateway loads.
//!
//! Hermes runs every turn in its gateway, so pixtuoid drops a plugin at
//! `<hermes-home>/plugins/pixtuoid/` (the `hermes_plugin.py` template with the
//! shim's absolute path baked in, beside a `plugin.yaml`) and enables it through
//! `hermes plugins enable`, the documented path for a user plugin
//! (`apps/docs/content/en/user-guide/features/plugins.md:101` at v1.1.2), which also loads
//! it into a running gateway.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use pixtuoid_core::source::hermes::{HermesHomeUnresolved, hermes_home, hermes_home_inputs};
use saphyr::{MappingOwned, ScalarOwned, YamlOwned};

use crate::install::host_plugin::{self, NAME};
use crate::install::io;
use crate::install::merge::{self, SentinelPlugin};
use crate::install::target::{CliConfig, HostRegistration, PluginReload, Refresh, Unregistered};
use crate::install::verify::{SchemaParse, ShimRef};

pub(crate) const HOST: HostRegistration = HostRegistration {
    cli: CLI,
    register,
    unregister,
    is_registered,
    home,
    refresh: Refresh::Reload(PluginReload {
        pending: reload_pending,
        reload,
    }),
    shim_hooks: Some(CliConfig {
        path: config_path,
        strip: |content| merge::strip_shim_yaml(content, "config.yaml"),
    }),
};

const CLI: io::HostCli = io::HostCli { command: "hermes" };

/// Marks the plugin as holding pixtuoid's hooks (`holds_hooks`); the removed stub
/// lacks it, so a re-disconnect is a no-op.
const SENTINEL: &str = "@pixtuoid-hermes-plugin";

/// The template's shim declaration, as [`crate::install::verify::baked_hook_path_after`]
/// finds it.
const HOOK_DECL: &str = "HOOK_PATH =";

const PLUGIN_TEMPLATE: &str = include_str!("hermes_plugin.py");

/// A directory plugin is a manifest and an `__init__.py` exposing `register(ctx)`
/// (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_cli/plugins.py#L6-L7>).
const MANIFEST: &str = "plugin.yaml";
const PLUGIN_FILE: &str = "__init__.py";

/// The `hermes plugins` subcommands, and the `config.yaml` list `enable` keeps.
const PLUGINS: &str = "plugins";
const ENABLE: &str = "enable";
const DISABLE: &str = "disable";
const REMOVE: &str = "remove";
const ENABLED: &str = "enabled";

/// The bound hermes's dashboard and TUI installs put on proposing an enable that lost a
/// race (`_ENABLE_RACE_ATTEMPTS`, `hermes_cli/plugins_cmd_install.py:1039-1062` at
/// v1.1.2); its CLI's `plugins install`, `enable` and `disable` propose once
/// (`plugins_cmd_install.py:875`, `hermes_cli/plugins_cmd.py:655-677`).
pub(crate) const SELECTION_ATTEMPTS: u32 = 3;

/// A selection write that another writer beat published nothing, so proposing it
/// again is safe (`hermes_cli/plugins_admission.py:12-14` at v1.1.2).
const RACED: &str = "hermes_cli.plugins_admission.SelectionRaced";

/// A plugin that registers nothing and carries no sentinel: what a disconnect
/// leaves should hermes stay unreachable, and a re-uninstall no-ops on it.
pub(crate) const REMOVED_STUB: &str = "# pixtuoid hermes plugin removed by disconnecting Hermes Agent in pixtuoid's Sources panel (press s).\n\n\ndef register(ctx):\n    pass\n";

const PLUGIN: SentinelPlugin = SentinelPlugin {
    sentinel: SENTINEL,
    what: "the Hermes plugin",
};

fn home() -> Result<PathBuf> {
    hermes_home().map_err(|unresolved| match unresolved {
        HermesHomeUnresolved::NoHome => {
            io::home_unset("the Hermes home", &hermes_home_inputs().join("/"))
        }
        // With the chosen profile gone, `default` is the only name `hermes profile use` takes
        // (https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_cli/main_profile_recovery.py#L37-L46).
        HermesHomeUnresolved::NoProfile(chosen) => anyhow!(
            "Hermes is set to use the profile {chosen:?}, which does not exist; switch back with `hermes profile use default`"
        ),
    })
}

/// Where hermes discovers a user plugin
/// (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_cli/plugins.py#L3-L4>).
pub(crate) fn default_config_path() -> Result<PathBuf> {
    Ok(home()?.join(PLUGINS).join(NAME).join(PLUGIN_FILE))
}

/// The `config.yaml` hermes keeps its plugin lists and shell hooks in.
fn config_path() -> Result<PathBuf> {
    Ok(home()?.join("config.yaml"))
}

/// Probes the home DIR, not config.yaml: Hermes reads a missing config.yaml as empty
/// (<https://github.com/NousResearch/hermes-agent/blob/v1.1.2/hermes_cli/config.py#L1613-L1615>).
pub(crate) fn detect_installed() -> bool {
    match hermes_home() {
        Ok(home) => home.exists(),
        // The choice was read from a home that exists, so Hermes is there.
        Err(HermesHomeUnresolved::NoProfile(_)) => true,
        Err(HermesHomeUnresolved::NoHome) => false,
    }
}

/// The plugin spawns the shim by embedded path, so `_explicit` changes nothing.
pub(crate) fn hook_command(resolved: &Path, _explicit: bool) -> Result<String> {
    merge::hook_path_str(resolved).map(str::to_string)
}

pub(crate) fn render_plugin(hook_path: &str) -> Result<String> {
    merge::bake_hook_path(PLUGIN_TEMPLATE, hook_path, "hermes")
}

pub(crate) fn installed_shim(content: &str) -> ShimRef {
    crate::install::verify::baked_hook_path_after(content, HOOK_DECL)
        .map_or(ShimRef::Unknown, ShimRef::Absolute)
}

pub(crate) fn holds_hooks(content: &str) -> Result<bool> {
    Ok(PLUGIN.holds_hooks(content))
}

pub(crate) fn verify_schema(content: &str) -> SchemaParse {
    crate::install::verify::sentinel_plugin_schema(&PLUGIN, content, installed_shim(content))
}

/// The plugin dir that holds `config`.
fn plugin_dir(config: &Path) -> Result<&Path> {
    config
        .parent()
        .with_context(|| format!("{} has no plugin dir", crate::display_path(config)))
}

/// No `version`: none is required, and the manifest is rewritten on every connect.
fn manifest() -> String {
    format!(
        "name: {NAME}\ndescription: Sends Hermes Agent's session events to the pixtuoid office\n"
    )
}

fn register(config: &Path) -> Result<()> {
    let dir = plugin_dir(config)?;
    let manifest_path = dir.join(MANIFEST);
    let fresh = !manifest_path.exists();
    let reload_due = is_registered(config)? || reload_pending()?;
    io::write_config_atomic(&manifest_path, &manifest())?;
    let registered = if reload_due {
        reload()
    } else {
        write_selection(ENABLE)
    };
    // Hermes lists any user dir that holds a manifest, code or none
    // (`hermes_cli/plugins_cmd.py:1052-1067` at v1.1.2).
    registered.map_err(|e| {
        if fresh {
            host_plugin::undo_registration(e, dir, config, is_ours)
        } else {
            e
        }
    })
}

/// `enable` reloads the gateway only for a selection it changed
/// (`hermes_cli/plugins_cmd.py:907-911` at v1.1.2), so the plugin is disabled,
/// which unloads it, then enabled, which loads the files on disk
/// (`hermes_cli/plugins_activation.py:193-196`).
fn reload() -> Result<()> {
    write_selection(DISABLE)?;
    let marker = pending_marker()?;
    io::write_config_atomic(&marker, "")?;
    write_selection(ENABLE)?;
    io::lock_config(&marker)?.restore(None)
}

/// `hermes plugins <action> pixtuoid`, proposed again while it loses a race. At
/// v1.1.2 every hermes start may spawn a detached default-plugin installer
/// (`hermes_cli/main.py:3057-3060`, `hermes_cli/default_plugins.py:18-20`), which
/// rewrites the config.yaml this write versioned its selection against
/// (`hermes_cli/plugins_cmd.py:761`, `pm/publication.py:254-258`).
fn write_selection(action: &str) -> Result<()> {
    let write = || {
        CLI.run(&[PLUGINS.as_ref(), action.as_ref(), NAME.as_ref()])
            .map(drop)
    };
    for _ in 1..SELECTION_ATTEMPTS {
        match write() {
            Err(e) if format!("{e:#}").contains(RACED) => {}
            done => return done,
        }
    }
    write()
}

fn reload_pending() -> Result<bool> {
    Ok(pending_marker()?.exists())
}

/// Spans a [`reload`] from its `disable` landing to its `enable` landing: the plugin
/// unloaded by pixtuoid and not yet back ([`PluginReload::pending`]).
fn pending_marker() -> Result<PathBuf> {
    Ok(default_config_path()?.with_file_name("reload-pending"))
}

/// Disable first: it unloads the plugin from a running gateway, which `remove`
/// leaves firing (`hermes_cli/plugins_cmd.py:934-950`, `plugins_cmd_remove.py:109-125`
/// at v1.1.2). `remove` then deletes the dir and the config's every trace of it.
fn unregister(config: &Path) -> Result<Unregistered> {
    let dir = plugin_dir(config)?;
    if !dir.join(MANIFEST).exists() {
        host_plugin::remove_if_ours(dir, config, is_ours)?;
        return Ok(Unregistered::Absent);
    }
    if CLI.find()?.is_none() {
        tracing::warn!("hermes not on PATH; leaving the pixtuoid plugin registered");
        return Ok(Unregistered::Unreachable);
    }
    write_selection(DISABLE)?;
    CLI.run(&[PLUGINS.as_ref(), REMOVE.as_ref(), NAME.as_ref()])?;
    Ok(Unregistered::Removed)
}

/// Our plugin, or the stub its disconnect leaves.
fn is_ours(plugin: &str) -> bool {
    plugin.contains(SENTINEL) || plugin == REMOVED_STUB
}

/// Read-only, so a status check starts no CLI.
fn is_registered(_config: &Path) -> Result<bool> {
    let root = parse_root_mapping(&io::read_config(&config_path()?)?)?;
    let listed = root
        .get(&ystr(PLUGINS))
        .and_then(|p| match p {
            YamlOwned::Mapping(m) => m.get(&ystr(ENABLED)),
            _ => None,
        })
        .is_some_and(
            |enabled| matches!(enabled, YamlOwned::Sequence(names) if names.contains(&ystr(NAME))),
        );
    Ok(listed)
}

fn ystr(s: &str) -> YamlOwned {
    YamlOwned::Value(ScalarOwned::String(s.to_string()))
}

fn parse_root_mapping(content: &str) -> Result<MappingOwned> {
    match merge::single_yaml_doc(content, "config.yaml")? {
        None => Ok(MappingOwned::new()),
        Some(YamlOwned::Mapping(m)) => Ok(m),
        Some(_) => bail!("config.yaml is valid YAML but its root is not a mapping"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::merge::HOOK_PLACEHOLDER;

    #[test]
    fn the_rendered_plugin_bakes_the_shim_and_verifies_sound() {
        let installed = render_plugin("/Users/Jane Doe/bin/pixtuoid-hook").unwrap();
        assert!(installed.contains(r#"HOOK_PATH = "/Users/Jane Doe/bin/pixtuoid-hook""#));
        let sound = verify_schema(&installed);
        assert!(sound.issues.is_empty(), "{:?}", sound.issues);
        assert_eq!(
            sound.shim,
            ShimRef::Absolute(PathBuf::from("/Users/Jane Doe/bin/pixtuoid-hook")),
            "the baked HOOK_PATH must be reported, or the shim-on-disk check is skipped"
        );
    }

    #[test]
    fn verify_reports_every_way_the_plugin_can_be_dead() {
        let unbaked = PLUGIN_TEMPLATE.replace(HOOK_PLACEHOLDER, "None");
        for (content, why) in [
            (PLUGIN_TEMPLATE, "never substituted"),
            (unbaked.as_str(), "could not read HOOK_PATH"),
        ] {
            let v = verify_schema(content);
            assert!(
                v.issues.iter().any(|i| i.contains(why)),
                "{why}: {:?}",
                v.issues
            );
            assert_eq!(v.shim, ShimRef::Unknown);
        }
    }

    #[test]
    fn only_the_installed_plugin_holds_hooks() {
        assert!(holds_hooks(&render_plugin("/opt/pixtuoid-hook").unwrap()).unwrap());
        let removed = crate::install::target::HERMES.removed();
        for content in [&removed, "def register(ctx):\n    pass\n"] {
            assert!(!holds_hooks(content).unwrap(), "{content}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn hook_command_is_the_absolute_path() {
        let cmd = hook_command(Path::new("/Users/Jane Doe/bin/pixtuoid-hook"), false).unwrap();
        assert_eq!(cmd, "/Users/Jane Doe/bin/pixtuoid-hook");
    }

    #[test]
    #[cfg(unix)]
    fn hook_command_errors_on_non_utf8_path() {
        use std::os::unix::ffi::OsStrExt;
        let bad = Path::new(std::ffi::OsStr::from_bytes(b"/x/\xff/pixtuoid-hook"));
        assert!(hook_command(bad, false).is_err());
    }

    #[test]
    fn an_unresolved_home_names_exactly_what_this_platform_reads() {
        let vars = [
            "HERMES_HOME",
            "LOCALAPPDATA",
            "USERPROFILE",
            "HOMEDRIVE",
            "HOMEPATH",
            "HOME",
        ];
        let read: &[&str] = if cfg!(windows) {
            &["HERMES_HOME", "LOCALAPPDATA", "USERPROFILE", "HOMEPATH"]
        } else {
            &["HERMES_HOME", "HOME"]
        };
        temp_env::with_vars_unset(vars, || {
            assert_eq!(
                home().unwrap_err().to_string(),
                io::home_unset("the Hermes home", &read.join("/")).to_string()
            );
        });
    }

    #[test]
    fn the_presence_probe_reads_hermes_home() {
        let home = tempfile::TempDir::new().unwrap();
        let dir = home.path().join("hermes");
        temp_env::with_vars(
            [
                ("HERMES_HOME", Some(dir.as_path())),
                ("HOME", Some(home.path())),
                ("USERPROFILE", Some(home.path())),
            ],
            || {
                let probe = crate::install::target::HERMES.presence_probe;
                assert!(!probe());
                std::fs::create_dir(&dir).unwrap();
                assert!(probe());
            },
        );
    }

    #[test]
    fn is_registered_reads_hermes_own_enabled_list() {
        let home = tempfile::TempDir::new().unwrap();
        temp_env::with_var("HERMES_HOME", Some(home.path()), || {
            let is_registered = || is_registered(&default_config_path().unwrap());
            let config = home.path().join("config.yaml");
            assert!(!is_registered().unwrap(), "no config.yaml");
            for (content, want) in [
                ("plugins:\n  enabled:\n  - pixtuoid\n", true),
                (
                    "plugins:\n  enabled: []\n  disabled:\n  - pixtuoid\n",
                    false,
                ),
                ("plugins:\n  enabled:\n  - other\n", false),
            ] {
                std::fs::write(&config, content).unwrap();
                assert_eq!(is_registered().unwrap(), want, "{content}");
            }
            for unreadable in ["- pixtuoid\n", "plugins: {}\n---\nmodel: other\n"] {
                std::fs::write(&config, unreadable).unwrap();
                let unread = format!("{:#}", is_registered().unwrap_err());
                assert!(
                    !unread.contains("refusing"),
                    "a read declines no write: {unread}"
                );
            }
        });
    }
}
