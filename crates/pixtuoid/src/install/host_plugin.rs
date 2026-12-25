//! The plugin pixtuoid lays out for a CLI whose own plugin system loads the hooks:
//! a root per host under pixtuoid's config dir, so no two hosts share a file, holding
//! one plugin named [`NAME`] that the host's CLI registers.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::install::hook_cmd::is_exec_form;
use crate::install::io;
use crate::install::verify::{SchemaParse, ShimRef, assemble, named_shim, shell_shim_ref};

/// The marketplace and the plugin share one name, so the plugin id is
/// `pixtuoid@pixtuoid`.
pub(crate) const NAME: &str = "pixtuoid";

/// A hooks file's place in its plugin dir: Claude Code's default
/// (<https://code.claude.com/docs/en/plugins/components#hooks>), and Codex's
/// (<https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/core-plugins/src/loader.rs#L75>).
pub(crate) const HOOKS_FILE: &[&str] = &["hooks", "hooks.json"];

/// Where a plugin file keeps its per-event hooks, and where an event's first entry
/// keeps its hook, as JSON pointers.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HooksAt {
    pub(crate) hooks: &'static str,
    pub(crate) hook: &'static str,
}

/// Claude Code's plugin shape, `{"hooks": {<event>: [{"hooks": [{"command": …}]}]}}`,
/// which Codex's plugins read too
/// (<https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/config/src/hook_config.rs#L12-L19>).
pub(crate) const CLAUDE_SHAPE: HooksAt = HooksAt {
    hooks: "/hooks",
    hook: "/hooks/0",
};

pub(crate) fn plugin_id() -> String {
    format!("{NAME}@{NAME}")
}

/// `<pixtuoid config>/<root>/<plugin>/<file…>`.
pub(crate) fn owned_path(root: &str, file: &[&str]) -> Result<PathBuf> {
    let base = crate::config::config_base().ok_or_else(config_base_unresolved)?;
    Ok(file
        .iter()
        .fold(base.join("pixtuoid").join(root).join(NAME), |p, c| {
            p.join(c)
        }))
}

fn config_base_unresolved() -> anyhow::Error {
    io::home_unset(
        "pixtuoid's config dir",
        &crate::config::CONFIG_BASE_INPUTS.join("/"),
    )
}

/// The plugin dir and the root of `<root>/<plugin>/<file…>`, `file` as [`owned_path`]
/// joined it.
pub(crate) fn layout<'a>(config: &'a Path, file: &[&str]) -> Result<(&'a Path, &'a Path)> {
    let plugin = config.ancestors().nth(file.len());
    plugin.zip(plugin.and_then(Path::parent)).with_context(|| {
        format!(
            "{} is not <root>/<plugin>/{}",
            config.display(),
            file.join("/")
        )
    })
}

/// Whether a CLI that `recorded` where our files are loads them from a dir other than
/// `ours`, as after pixtuoid's config dir moved. A dir gone from disk has moved.
pub(crate) fn moved_from(recorded: &str, ours: &Path) -> Result<bool> {
    Ok(std::fs::canonicalize(recorded).ok() != Some(std::fs::canonicalize(ours)?))
}

/// `./<plugin dir name>`, how a marketplace names a plugin dir inside its root.
pub(crate) fn relative_source(plugin: &Path) -> Result<String> {
    let name = plugin.file_name().context("the plugin dir has no name")?;
    Ok(format!("./{}", name.to_string_lossy()))
}

/// Write each manifest, creating its dir.
pub(crate) fn write_manifests(docs: &[(PathBuf, Value)]) -> Result<()> {
    for (path, doc) in docs {
        io::write_config_atomic(path, &serde_json::to_string_pretty(doc)?)?;
    }
    Ok(())
}

/// Delete `dir` only when `ours` recognizes `file`, one it holds: a custom config
/// path must not take a stranger's dir.
pub(crate) fn remove_if_ours(dir: &Path, file: &Path, ours: fn(&str) -> bool) -> Result<()> {
    let Ok(text) = std::fs::read_to_string(file) else {
        return Ok(());
    };
    if ours(&text) {
        std::fs::remove_dir_all(dir).with_context(|| format!("removing {}", dir.display()))?;
    }
    Ok(())
}

/// `e`, a failed registration of a plugin `dir` that didn't exist before it, once
/// [`remove_if_ours`] has taken the dir back: its manifest alone is a plugin the CLI
/// lists.
pub(crate) fn undo_registration(
    e: anyhow::Error,
    dir: &Path,
    file: &Path,
    ours: fn(&str) -> bool,
) -> anyhow::Error {
    match remove_if_ours(dir, file, ours) {
        Ok(()) => e,
        Err(undo) => e.context(format!("its manifest stays in place: {undo:#}")),
    }
}

/// A JSON manifest naming [`NAME`].
pub(crate) fn names_us(manifest: &str) -> bool {
    serde_json::from_str::<Value>(manifest).is_ok_and(|m| m["name"].as_str() == Some(NAME))
}

/// `{<event>: [entry]}` for each of `events`.
pub(crate) fn hooks_map(events: &[&str], entry: &Value) -> Value {
    events
        .iter()
        .map(|ev| ((*ev).to_string(), json!([entry])))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// A hooks file in [`CLAUDE_SHAPE`], one `group` per event.
pub(crate) fn render_hooks(events: &[&str], group: &Value) -> Result<String> {
    Ok(serde_json::to_string_pretty(
        &json!({ "hooks": hooks_map(events, group) }),
    )?)
}

/// Every event in `events` holds an entry at `at`, and the first one's hook gives the
/// shim back.
pub(crate) fn verify_hooks(content: &str, at: HooksAt, events: &[&str]) -> SchemaParse {
    let Ok(doc) = serde_json::from_str::<Value>(content) else {
        return SchemaParse::broken("the plugin file no longer parses as JSON");
    };
    let hooks = doc.pointer(at.hooks).and_then(Value::as_object);
    let mut missing = Vec::new();
    let mut any = false;
    let mut shim = ShimRef::Unknown;
    for ev in events {
        let entry = hooks
            .and_then(|h| h.get(*ev))
            .and_then(Value::as_array)
            .and_then(|entries| entries.first());
        let Some(entry) = entry else {
            missing.push(*ev);
            continue;
        };
        any = true;
        if shim == ShimRef::Unknown {
            shim = entry.pointer(at.hook).map_or(ShimRef::Unknown, hook_shim);
        }
    }
    // `assemble`'s own wording names a sentinel no plugin file carries.
    if !any {
        return SchemaParse::broken("the plugin file holds no pixtuoid hooks (hand-edited)");
    }
    assemble(&missing, any, shim, vec![])
}

fn hook_shim(hook: &Value) -> ShimRef {
    match hook["command"].as_str() {
        Some(program) if is_exec_form(hook) => named_shim(program),
        Some(command) => shell_shim_ref(command),
        None => ShimRef::Unknown,
    }
}

/// Whether `content` holds any hooks at `at`, which a disconnect then removes.
pub(crate) fn holds_hooks(content: &str, at: HooksAt) -> Result<bool> {
    let doc: Value = serde_json::from_str(content)?;
    Ok(doc
        .pointer(at.hooks)
        .and_then(Value::as_object)
        .is_some_and(|h| !h.is_empty()))
}

/// A plugin hooks file as a disconnect leaves it, should the plugin stay registered.
pub(crate) const REMOVED_HOOKS: &str = "{}\n";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unresolved_home_names_exactly_what_this_platform_reads() {
        let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        let read = ["XDG_CONFIG_HOME", home];
        assert_eq!(
            config_base_unresolved().to_string(),
            io::home_unset("pixtuoid's config dir", &read.join("/")).to_string()
        );
        io::assert_each_home_input_resolves_alone(&read, crate::config::config_base);
    }

    #[test]
    fn a_hooks_file_sits_two_levels_inside_its_plugin_root() {
        let base = std::env::temp_dir().join("pixtuoid-xdg");
        temp_env::with_var("XDG_CONFIG_HOME", Some(&base), || {
            let hooks = owned_path("some-plugin", HOOKS_FILE).unwrap();
            let root = base.join("pixtuoid").join("some-plugin");
            assert_eq!(
                hooks,
                root.join("pixtuoid").join("hooks").join("hooks.json")
            );
            let (plugin, at) = layout(&hooks, HOOKS_FILE).unwrap();
            assert_eq!(
                (plugin, at),
                (root.join("pixtuoid").as_path(), root.as_path())
            );
            assert_eq!(relative_source(plugin).unwrap(), "./pixtuoid");
        });
    }

    #[test]
    fn only_a_hooks_file_with_hooks_holds_any() {
        let installed = render_hooks(&["Stop"], &json!({ "hooks": [] })).unwrap();
        assert!(holds_hooks(&installed, CLAUDE_SHAPE).unwrap());
        for t in [
            &crate::install::target::CLAUDE,
            &crate::install::target::CODEX,
        ] {
            assert!(
                !holds_hooks(&t.removed(), CLAUDE_SHAPE).unwrap(),
                "{}",
                t.name
            );
        }
    }

    /// A plugin file carries no sentinel, so one with no hooks must not be reported
    /// as missing it.
    #[test]
    fn a_plugin_file_with_no_hooks_says_so_without_naming_a_sentinel() {
        for content in [
            r#"{"hooks":{"Notification":[]}}"#,
            r#"{"hooks":{"Stop":[]}}"#,
        ] {
            let v = verify_hooks(content, CLAUDE_SHAPE, &["Stop"]);
            assert_eq!(
                v.issues,
                ["the plugin file holds no pixtuoid hooks (hand-edited)"],
                "{content}"
            );
        }
    }

    #[test]
    fn only_a_manifest_naming_us_lets_its_dir_go() {
        let tmp = tempfile::TempDir::new().unwrap();
        let manifest = tmp.path().join("dir").join("m.json");
        std::fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        std::fs::write(&manifest, r#"{"name":"someone-else"}"#).unwrap();
        remove_if_ours(manifest.parent().unwrap(), &manifest, names_us).unwrap();
        assert!(manifest.exists());
        std::fs::write(&manifest, r#"{"name":"pixtuoid"}"#).unwrap();
        remove_if_ours(manifest.parent().unwrap(), &manifest, names_us).unwrap();
        assert!(!manifest.exists());
    }
}
