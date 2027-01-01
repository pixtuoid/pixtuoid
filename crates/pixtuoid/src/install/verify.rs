//! Install-schema verification — the "silent-dead source" detector: a source the
//! user CONNECTED renders ZERO sprites when its install is structurally broken.
//!
//! Per-source FORMAT knowledge stays in each `install/<target>.rs` `verify_schema`
//! (invariant #3) — this module holds only the shared READ-side machinery.

use std::path::PathBuf;

use crate::install::hook_cmd::{SOURCE_FLAG, ShellCommand, windows_program};

/// Pull the baked shim path back out of a RENDERED code artifact's
/// `const HOOK_PATH … = "<json string>"` line.
pub(crate) fn baked_hook_path(content: &str) -> Option<PathBuf> {
    baked_hook_path_after(content, BAKED_HOOK_MARKER)
}

/// [`baked_hook_path`] for an artifact whose declaration starts with `decl`.
pub(crate) fn baked_hook_path_after(content: &str, decl: &str) -> Option<PathBuf> {
    // Anchor on the DECLARATION, not a mention: a line that merely contains
    // it would otherwise match first, yield no JSON literal, and report a sound
    // plugin as broken.
    let line = content.lines().find(|l| l.trim_start().starts_with(decl))?;
    let literal = line.split_once('=')?.1.trim().trim_end_matches(';').trim();
    let path: String = serde_json::from_str(literal).ok()?;
    Some(path.into())
}

/// All there is to check of a code artifact
/// [`installed_primary`](crate::install::installed_primary) found its sentinel in: a
/// substituted placeholder, and the `shim` read back from its baked `HOOK_PATH`.
pub(crate) fn sentinel_plugin_schema(
    plugin: &crate::install::merge::SentinelPlugin,
    content: &str,
    shim: Option<PathBuf>,
) -> SchemaParse {
    let what = plugin.what;
    if content.contains(crate::install::merge::HOOK_PLACEHOLDER) {
        return SchemaParse::broken(format!(
            "{what}'s shim-path placeholder was never substituted"
        ));
    }
    if shim.is_none() {
        return SchemaParse::broken(format!("could not read HOOK_PATH from {what}"));
    }
    SchemaParse {
        shim,
        ..Default::default()
    }
}

/// Marks a rendered artifact that BAKES the shim path. Matched against the
/// INTENDED content the installer renders, never the file on disk.
pub(crate) const BAKED_HOOK_MARKER: &str = "const HOOK_PATH";

/// What repairs a broken install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Repair {
    /// A connect: it runs on the config as it stands, and rewrites everything
    /// wrong.
    Reconnect,
    /// The user's own edit, which each by-hand issue names: a connect fails, or
    /// never edits what is wrong.
    ByHand,
}

/// The half of a verification that touches no file. `issues` and `by_hand`
/// are HARD problems (definitely broken), `by_hand` those a connect runs past
/// without editing; `notes` are SOFT ones — real and actionable, but not proof of
/// a break.
#[derive(Debug, Default)]
pub(crate) struct SchemaParse {
    pub issues: Vec<String>,
    pub by_hand: Vec<String>,
    pub notes: Vec<String>,
    /// The shim its hooks name, `None` where the content gives none back.
    pub shim: Option<PathBuf>,
}

impl SchemaParse {
    /// A target whose config is broken by `issue` alone.
    pub(crate) fn broken(issue: impl Into<String>) -> Self {
        SchemaParse {
            issues: vec![issue.into()],
            ..Default::default()
        }
    }
}

/// The full install-schema verdict for one target: its HARD issues, and any
/// SOFT `notes` — environment-dependent, never a "broken" verdict on their own.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SchemaVerifyResult {
    /// The HARD issues a connect repairs ([`Repair::Reconnect`]): the config's
    /// own, and this layer's.
    pub issues: Vec<String>,
    /// The HARD issues no connect repairs ([`Repair::ByHand`]): the content's
    /// own a connect runs past, an unreadable file, and what refuses the
    /// connect itself.
    pub by_hand: Vec<String>,
    /// Shown by `doctor`, never the boot warning.
    pub notes: Vec<String>,
    /// The shim this install's hooks run, for `doctor` to run.
    pub shim: Option<PathBuf>,
}

impl SchemaVerifyResult {
    /// Sound iff there are no HARD issues (soft notes don't count).
    pub(crate) fn is_sound(&self) -> bool {
        self.issues.is_empty() && self.by_hand.is_empty()
    }

    /// What repairs it: a connect only when it repairs every issue, so a by-hand
    /// fix always comes first.
    pub(crate) fn repair(&self) -> Repair {
        if self.by_hand.is_empty() {
            Repair::Reconnect
        } else {
            Repair::ByHand
        }
    }

    /// Every HARD issue, in one line.
    pub(crate) fn summary(&self) -> String {
        self.issues
            .iter()
            .chain(&self.by_hand)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// [`Self::summary`] as every surface says it of an install that isn't
    /// [sound](Self::is_sound), each behind its own glyph.
    pub(crate) fn broken_summary(&self) -> String {
        format!("install broken: {}", self.summary())
    }
}

/// Assemble a `SchemaParse` from a per-target scan, centralizing the issue
/// wording so every target reports consistently.
pub(crate) fn assemble(
    missing_events: &[&str],
    shim: Option<PathBuf>,
    extra: Vec<String>,
) -> SchemaParse {
    let mut issues = extra;
    if !missing_events.is_empty() {
        // The reason comes first: the Sources panel gives an issue one row, and a long list
        // would fill it.
        issues.push(format!(
            "missing hook entries after a hand edit, an older pixtuoid install or an upstream \
             config-schema change: {}",
            missing_events.join(", ")
        ));
    }
    SchemaParse {
        issues,
        shim,
        ..Default::default()
    }
}

/// [`assemble`] over a config's managed `{event, command}` TOML tables: each of `events`
/// needs one, and the first found names the shim.
pub(crate) fn assemble_toml<'a>(
    events: impl Iterator<Item = &'a str>,
    managed: &[&toml_edit::Table],
) -> SchemaParse {
    fn text<'t>(table: &'t toml_edit::Table, key: &str) -> Option<&'t str> {
        table.get(key)?.as_str()
    }
    let mut missing = Vec::new();
    let mut shim = None;
    for event in events {
        let Some(hook) = managed.iter().find(|t| text(t, "event") == Some(event)) else {
            missing.push(event);
            continue;
        };
        if shim.is_none() {
            shim = text(hook, "command").and_then(shell_shim);
        }
    }
    assemble(&missing, shim, vec![])
}

/// The shim a shell-form managed command names, in the forms
/// `hook_cmd::shell_hook_command` writes: Unix `PIXTUOID_SOURCE=<source> '<path>'`, beside
/// any assignment the user adds (`PIXTUOID_SOCKET=<path>`), and Windows
/// [`windows_program`]'s two, each followed by the shim's own arguments, if any
/// (CodeWhale's ` --event <name>`).
pub(crate) fn shell_shim(command: &str) -> Option<PathBuf> {
    if let Some(read) = ShellCommand::read(command)
        && read.assigned
    {
        return read.program.map(PathBuf::from);
    }
    command
        .contains(SOURCE_FLAG)
        .then(|| windows_program(command).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baked_hook_path_anchors_on_the_declaration_not_a_mention() {
        assert_eq!(
            baked_hook_path(
                "// HOOK_PATH is baked in — see `const HOOK_PATH` below\n\
                 const HOOK_PATH = \"/opt/bin/pixtuoid-hook\";\n"
            ),
            Some(PathBuf::from("/opt/bin/pixtuoid-hook"))
        );
        assert_eq!(
            baked_hook_path("const HOOK_PATH: string = \"/opt/hook\"\n"),
            Some(PathBuf::from("/opt/hook"))
        );
        assert_eq!(baked_hook_path("// no binding at all\n"), None);
        assert_eq!(
            baked_hook_path_after(
                "# HOOK_PATH is baked in at install time\nHOOK_PATH = \"/opt/hook\"\n",
                "HOOK_PATH ="
            ),
            Some(PathBuf::from("/opt/hook"))
        );
    }

    #[test]
    fn shell_shim_separates_words_only_at_ascii_whitespace() {
        assert_eq!(
            shell_shim("C:\\tools\\hook\u{3000} --source codex"),
            Some("C:\\tools\\hook\u{3000}".into())
        );
    }

    #[test]
    fn a_users_assignment_leaves_the_shim_found() {
        for command in [
            "PIXTUOID_SOURCE=kimi PIXTUOID_SOCKET=/run/px.sock '/opt/bin/pixtuoid-hook'",
            "PIXTUOID_SOCKET=/run/px.sock PIXTUOID_SOURCE=kimi '/opt/bin/pixtuoid-hook'",
            "PIXTUOID_SOCKET=/run/px.sock '/opt/bin/pixtuoid-hook' --source kimi",
        ] {
            assert!(crate::install::hook_cmd::invokes_shim(command), "{command}");
            assert_eq!(
                shell_shim(command),
                Some("/opt/bin/pixtuoid-hook".into()),
                "{command}"
            );
        }
    }
}
