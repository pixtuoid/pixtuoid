use std::path::{Path, PathBuf};

use anyhow::Result;

/// Each file pixtuoid owns beside a config, at its absolute path with `hook_cmd` baked
/// in, the one that bakes the shim first. The paths come from the CLI's OWN state
/// resolver, not the config path a test isolates itself with, so a test must redirect
/// that resolver too or it writes the developer's real plugin.
pub(crate) type RenderBeside = fn(hook_cmd: &str) -> Result<Vec<(PathBuf, String)>>;

pub(crate) type HookCommand = fn(resolved: &Path, explicit: bool) -> Result<String>;

/// Where the shim a rendered plugin file bakes lives, read back from its content.
pub(crate) type InstalledShim = fn(content: &str) -> crate::install::verify::ShimRef;

/// A target's owned files, whichever kind of primary keys them: all `install::converge_files`
/// is handed, so it cannot reach a config merge or a host registration.
#[derive(Debug, Clone, Copy)]
pub(crate) enum OwnedFiles {
    Primary {
        render: fn(hook_cmd: &str) -> Result<String>,
        installed_shim: InstalledShim,
    },
    /// Its first file bakes the shim the way [`crate::install::verify::baked_shim`]
    /// reads it, the reader doctor's `check_beside_shim` shares.
    Beside(RenderBeside),
}

impl OwnedFiles {
    /// Each file at its absolute path with `hook_cmd` baked in, the one that bakes the
    /// shim first; an owned primary sits at `primary`.
    pub(crate) fn render(self, primary: &Path, hook_cmd: &str) -> Result<Vec<(PathBuf, String)>> {
        match self {
            OwnedFiles::Primary { render, .. } => {
                Ok(vec![(primary.to_path_buf(), render(hook_cmd)?)])
            }
            OwnedFiles::Beside(render) => render(hook_cmd),
        }
    }

    pub(crate) fn installed_shim(self, content: &str) -> crate::install::verify::ShimRef {
        match self {
            OwnedFiles::Primary { installed_shim, .. } => installed_shim(content),
            OwnedFiles::Beside(_) => crate::install::verify::baked_shim(content),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryStrategy {
    /// Write the BARE name and rely on PATH. An unresolvable binary is non-fatal
    /// (falls back to the bare name); warn if not on PATH.
    BareNameOnPath,
    /// EMBED the resolved absolute path. An unresolvable binary is FATAL.
    EmbedAbsolute,
}

/// A merge's `changed` compares the PARSED document before and after, never the
/// serialized bytes (which always differ from a hand-formatted file): a byte
/// comparison would make a semantic no-op look like a change, rewriting the user's
/// formatting. An owned primary is pixtuoid's whole file, so its install compares bytes.
#[derive(Debug)]
pub struct MergeOutcome {
    pub content: String,
    pub changed: bool,
}

/// A single install destination (one CLI's primary file). `const` data, not
/// `static`: `&CONST` in `const TARGETS` is legal via rvalue static promotion.
#[derive(Debug)]
pub struct Target {
    /// The `--target` / CLI-facing id, which does NOT always equal the core
    /// source id — join against the source registry via `core_source`, never this.
    pub name: &'static str,
    /// The core `SourceDescriptor.name` this target installs hooks FOR — usually
    /// `name`, but Claude's target is "claude" while its source is "claude-code".
    /// The Sources panel joins its rows to targets on this via `by_source`.
    pub core_source: &'static str,
    /// The file the target is keyed on ([`Primary`] says whose; reads $HOME, hence a
    /// fn not a const). Errs when no home dir resolves — a CWD fallback would
    /// "succeed" with a file the CLI never reads.
    pub default_config_path: fn() -> Result<PathBuf>,
    /// Build the command string written into config from the resolved binary.
    /// `explicit` (the user set
    /// [`HOOK_OVERRIDE_ENV`](crate::install::io::HOOK_OVERRIDE_ENV)) always wins
    /// over a bare PATH-resolved name. Usually this IS the verbatim command written for every
    /// event, but a Config target's `merge_install` MAY append a per-entry suffix —
    /// CodeWhale bakes ` --event <name>` onto each entry, so its `hook_command`
    /// returns a per-source BASE that `merge_install` extends.
    pub hook_command: HookCommand,
    pub primary: Primary,
    pub binary_strategy: BinaryStrategy,
    /// Whether the CLI is installed, read from something the CLI itself creates: the
    /// file pixtuoid writes would mean auto-detection never fires before a connect.
    pub presence_probe: fn() -> bool,
    /// A step of its own the user must still take after a write of its files before
    /// the hooks fire, in place of the one its [`Self::pickup`] implies
    /// ([`Self::step_after`] says which writes). Its target's row says why.
    pub own_step: Option<OwnStep>,
    /// How the CLI picks up the files pixtuoid writes, a rewrite included.
    pub pickup: Pickup,
    /// The hook names the installed artifact subscribes to: a profiled CLI's
    /// hermetic scenarios fire or owe each it forwards
    /// (`every_hook_a_profiled_cli_forwards_is_fired_or_owed`).
    #[cfg(test)]
    pub(crate) registers: fn() -> Vec<&'static str>,
    /// Those the artifact consumes itself and never forwards, so no capture
    /// holds them.
    #[cfg(test)]
    pub(crate) consumes: &'static [&'static str],
}

impl Target {
    /// Its source's [`display_name`](pixtuoid_core::source::display_name), or
    /// `core_source` for an id with no row, which
    /// `every_target_names_a_registered_source` keeps every shipped target off.
    pub(crate) fn display_name(&self) -> &'static str {
        pixtuoid_core::source::display_name(self.core_source).unwrap_or(self.core_source)
    }

    pub(crate) const fn host(&self) -> Option<&'static HostRegistration> {
        match self.pickup {
            Pickup::Plugin(host) => Some(host),
            Pickup::NextStart | Pickup::Watches => None,
        }
    }

    /// The one-line step the presenters append after a SUCCESSFUL write of its files: a
    /// connect's, or a launch's refresh ([`crate::sources::refreshed_notice`]), its facts
    /// as [`OwnStep::Written`] reads them.
    pub(crate) fn step_after(
        &self,
        content: &str,
        changed: bool,
        plugin: PluginWrite,
    ) -> Option<&'static str> {
        self.step_by(|own| own.after(content, changed, plugin))
    }

    /// The step a reader without the written primary can name.
    pub(crate) fn step(&self) -> Option<&'static str> {
        self.step_by(OwnStep::always)
    }

    /// `own` read off its [`Self::own_step`], else the restart its pickup needs.
    fn step_by(&self, own: impl FnOnce(OwnStep) -> Option<&'static str>) -> Option<&'static str> {
        match self.own_step {
            Some(step) => own(step),
            None => self.pickup.restart_step(),
        }
    }

    /// What a disconnect writes to its owned primary, so a test checks the wiring
    /// rather than a module constant.
    #[cfg(test)]
    pub(crate) fn removed(&self) -> String {
        let Primary::Owned { removed, .. } = self.primary else {
            panic!("{} merges into a config", self.name);
        };
        removed().expect("renders")
    }
}

/// A [`Target::own_step`].
#[derive(Debug, Clone, Copy)]
pub enum OwnStep {
    /// After every write.
    Always(&'static str),
    /// After a write that left the primary as `content`, `changed` when the write
    /// changed it, and `plugin` what it did to the plugin files beside it.
    Written(fn(content: &str, changed: bool, plugin: PluginWrite) -> Option<&'static str>),
}

impl OwnStep {
    /// The step after a write, its facts as [`Self::Written`] reads them.
    pub(crate) fn after(
        self,
        content: &str,
        changed: bool,
        plugin: PluginWrite,
    ) -> Option<&'static str> {
        match self {
            Self::Always(step) => Some(step),
            Self::Written(step) => step(content, changed, plugin),
        }
    }

    /// The step a reader without the written primary can name.
    pub(crate) fn always(self) -> Option<&'static str> {
        match self {
            Self::Always(step) => Some(step),
            Self::Written(_) => None,
        }
    }
}

/// What a write did to the plugin files beside its primary.
#[derive(Debug, Clone, Copy, Default)]
pub struct PluginWrite {
    /// It wrote one.
    pub written: bool,
    /// A write replaced content a file held.
    pub replaced: bool,
}

#[derive(Debug)]
pub enum Pickup {
    /// Its next start loads the files where it looks for them.
    NextStart,
    /// It reloads the files when they change.
    Watches,
    /// It loads the files through its own plugin system: the owned primary is then
    /// the plugin file that carries the hooks (a hooks file, a manifest with the
    /// hooks inside, or code that registers them), which this registers.
    Plugin(&'static HostRegistration),
}

pub(crate) const RESTART_STEP: &str = "running sessions load the hooks once restarted";

impl Pickup {
    /// [`RESTART_STEP`] for a CLI whose running process keeps the files it loaded.
    pub(crate) const fn restart_step(&self) -> Option<&'static str> {
        match self {
            Pickup::Watches => None,
            Pickup::NextStart => Some(RESTART_STEP),
            Pickup::Plugin(host) => match host.refresh {
                // A connect runs the reload.
                Refresh::Reload(_) => None,
                Refresh::NextStart | Refresh::Recopy(_) => Some(RESTART_STEP),
            },
        }
    }
}

/// Whose the primary file is: the user's, with pixtuoid's entries merged in, or
/// pixtuoid's whole. Exactly one per target, so no target is both or neither.
#[derive(Debug)]
pub enum Primary {
    Config {
        /// Parse `content`, inject managed hook entries, reserialize. MUST treat
        /// empty/whitespace-only content as the empty document — never error on empty.
        merge_install: fn(content: &str, hook_cmd: &str) -> Result<MergeOutcome>,
        /// Remove only managed entries. Same empty rule.
        merge_uninstall: fn(content: &str) -> Result<MergeOutcome>,
        /// Verify the installed config is structurally sound — PURE over the config
        /// content, extracting the shim path for `install::verify_target` to stat.
        /// Per-source format knowledge stays here, like the merge fns.
        verify_schema: fn(content: &str) -> crate::install::verify::SchemaParse,
        /// Files pixtuoid owns beside the config, where [`RenderBeside`] says they
        /// live. Left in place on uninstall (the config un-merge disables loading).
        beside: Option<RenderBeside>,
        /// Why no route pixtuoid owns can load the hooks unattended, with the
        /// upstream cite (`every_merge_cites_why_no_owned_route_runs_unattended`).
        #[cfg(test)]
        no_owned_route: &'static str,
    },
    Owned {
        /// The primary's whole content, `hook_cmd` baked in.
        render: fn(hook_cmd: &str) -> Result<String>,
        installed_shim: InstalledShim,
        /// Whether `content` holds hooks a disconnect removes; errs on content its
        /// format can't read.
        holds_hooks: fn(content: &str) -> Result<bool>,
        /// The primary as a disconnect leaves it.
        removed: fn() -> Result<String>,
        /// As `Config`'s, over the owned primary.
        verify_schema: fn(content: &str) -> crate::install::verify::SchemaParse,
        /// A stub an older pixtuoid's disconnect wrote that the CLI no longer loads,
        /// which a launch rewrites to `removed`. `uninstall`'s `changed` is the
        /// connected fact, so `holds_hooks` must read it as holding none (`Ok(false)`).
        retired: Option<&'static str>,
    },
}

impl Primary {
    /// What an uninstall does to the primary's content, and the dry run `has_hooks` reads.
    pub(crate) fn uninstall(&self, content: &str) -> Result<MergeOutcome> {
        match self {
            Primary::Config {
                merge_uninstall, ..
            } => merge_uninstall(content),
            Primary::Owned {
                holds_hooks,
                removed,
                ..
            } => {
                // Ours by its path, so content no format reads is ours to remove too,
                // and stays connected for verify to report.
                let changed = !content.trim().is_empty() && holds_hooks(content).unwrap_or(true);
                Ok(MergeOutcome {
                    content: if changed {
                        removed()?
                    } else {
                        content.to_owned()
                    },
                    changed,
                })
            }
        }
    }

    pub(crate) fn verify(&self) -> fn(&str) -> crate::install::verify::SchemaParse {
        match self {
            Primary::Config { verify_schema, .. } | Primary::Owned { verify_schema, .. } => {
                *verify_schema
            }
        }
    }

    pub(crate) fn owned_files(&self) -> Option<OwnedFiles> {
        match *self {
            Primary::Config { beside, .. } => beside.map(OwnedFiles::Beside),
            Primary::Owned {
                render,
                installed_shim,
                ..
            } => Some(OwnedFiles::Primary {
                render,
                installed_shim,
            }),
        }
    }
}

/// A CLI-side plugin registration, run through the CLI's own commands so the CLI
/// owns its settings.
#[derive(Debug)]
pub struct HostRegistration {
    pub(crate) cli: crate::install::io::HostCli,
    /// Register the plugin around the owned primary `config`, first writing any
    /// manifest the CLI needs beside it. Idempotent, and run on every install so a
    /// deregistered plugin heals.
    pub register: fn(config: &Path) -> Result<()>,
    /// Deregister the plugin and delete its files, `config` included; an
    /// unreachable CLI leaves both in place.
    pub unregister: fn(config: &Path) -> Result<Unregistered>,
    /// Whether the CLI reports the plugin installed and enabled.
    pub is_registered: fn() -> Result<bool>,
    /// The dir the CLI keeps the state its own commands write.
    pub home: fn() -> Result<PathBuf>,
    /// What brings a rewrite of the plugin's files to the CLI.
    pub refresh: Refresh,
    /// The CLI's own hook config, from which a connect and a disconnect remove every
    /// entry whose command runs pixtuoid's shim, whichever release wrote it.
    pub shim_hooks: Option<CliConfig>,
}

impl HostRegistration {
    pub(crate) fn copy(&self) -> Option<&PluginCopy> {
        match &self.refresh {
            Refresh::Recopy(copy) => Some(copy),
            Refresh::NextStart | Refresh::Reload(_) => None,
        }
    }
}

#[derive(Debug)]
pub enum Refresh {
    /// Its next start loads the files in place.
    NextStart,
    Recopy(PluginCopy),
    Reload(PluginReload),
}

/// A CLI that loads the files in place but keeps what it loaded until told.
#[derive(Debug)]
pub struct PluginReload {
    /// Whether a reload stopped after unloading the plugin, which leaves it off by
    /// pixtuoid's doing rather than the user's.
    pub pending: fn() -> Result<bool>,
    /// Load the files on disk. It may re-enable a plugin the user disabled, so it runs
    /// only while [`HostRegistration::is_registered`] or [`Self::pending`].
    pub reload: fn() -> Result<()>,
}

/// A CLI that runs its own copy of the plugin, so a rewrite of the files reaches it
/// only once re-copied.
#[derive(Debug)]
pub struct PluginCopy {
    /// Whether the copy differs from the plugin around the owned primary `config`.
    pub stale: fn(config: &Path) -> Result<bool>,
    /// Re-copy the plugin. It may also re-enable a plugin the user disabled, so it
    /// runs only while [`HostRegistration::is_registered`].
    pub recopy: fn() -> Result<()>,
}

/// A config of the CLI's own that pixtuoid strips the shim's entries from.
#[derive(Debug)]
pub struct CliConfig {
    pub path: fn() -> Result<PathBuf>,
    /// Remove every entry that runs the shim, a hand-written one included, read as
    /// each format's strip says ([`strip_shim_json`](crate::install::merge::strip_shim_json)).
    pub strip: fn(content: &str) -> Result<MergeOutcome>,
}

/// What [`HostRegistration::unregister`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unregistered {
    /// The CLI had the plugin, and it is gone.
    Removed,
    /// The CLI had nothing to deregister.
    Absent,
    /// The CLI couldn't be reached, so the plugin stays registered.
    Unreachable,
}

pub(crate) const CLAUDE: Target = Target {
    name: "claude",
    core_source: pixtuoid_core::source::claude_code::SOURCE_NAME,
    default_config_path: crate::install::claude::default_config_path,
    hook_command: crate::install::claude::hook_command,
    primary: Primary::Owned {
        render: crate::install::claude::render_hooks,
        installed_shim: crate::install::claude::installed_shim,
        holds_hooks: |c| {
            crate::install::host_plugin::holds_hooks(c, crate::install::host_plugin::CLAUDE_SHAPE)
        },
        removed: || Ok(crate::install::host_plugin::REMOVED_HOOKS.to_owned()),
        verify_schema: crate::install::claude::verify_schema,
        retired: None,
    },
    // Windows: the exec form embeds the absolute path, and a hook spawned without
    // a shell can't PATH-search, so an unresolvable binary is fatal there.
    binary_strategy: if cfg!(windows) {
        BinaryStrategy::EmbedAbsolute
    } else {
        BinaryStrategy::BareNameOnPath
    },
    presence_probe: crate::install::claude::detect_installed,
    own_step: None,
    pickup: Pickup::Plugin(&crate::install::claude::HOST),
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || crate::install::claude::EVENTS.to_vec(),
};

pub(crate) const CODEX: Target = Target {
    name: "codex",
    core_source: pixtuoid_core::source::codex::SOURCE_NAME,
    default_config_path: crate::install::codex::default_config_path,
    hook_command: crate::install::codex::hook_command,
    primary: Primary::Owned {
        render: crate::install::codex::render_hooks,
        installed_shim: crate::install::codex::installed_shim,
        holds_hooks: |c| {
            crate::install::host_plugin::holds_hooks(c, crate::install::host_plugin::CLAUDE_SHAPE)
        },
        removed: || Ok(crate::install::host_plugin::REMOVED_HOOKS.to_owned()),
        verify_schema: crate::install::codex::verify_schema,
        retired: None,
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    presence_probe: crate::install::codex::detect_installed,
    // Untrusted hooks never run, and a changed hook asks again
    // (https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/hooks/src/engine/discovery.rs#L928-L935,
    // https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/hooks/src/engine/discovery.rs#L1022-L1025).
    own_step: Some(OwnStep::Always(
        "running sessions must restart, then trust pixtuoid's hooks at the \"Hooks need review\" prompt",
    )),
    pickup: Pickup::Plugin(&crate::install::codex::HOST),
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || crate::install::codex::CODEX_EVENTS.to_vec(),
};

pub(crate) const REASONIX: Target = Target {
    name: "reasonix",
    core_source: pixtuoid_core::source::reasonix::SOURCE_NAME,
    default_config_path: crate::install::reasonix::default_config_path,
    hook_command: crate::install::reasonix::hook_command,
    primary: Primary::Owned {
        render: crate::install::reasonix::render_manifest,
        installed_shim: crate::install::reasonix::installed_shim,
        holds_hooks: crate::install::reasonix::holds_hooks,
        removed: crate::install::reasonix::removed_manifest,
        verify_schema: crate::install::reasonix::verify_schema,
        retired: None,
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    presence_probe: crate::install::reasonix::detect_installed,
    own_step: None,
    pickup: Pickup::Plugin(&crate::install::reasonix::HOST),
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || crate::install::reasonix::REASONIX_EVENTS.to_vec(),
};

pub(crate) const CODEWHALE: Target = Target {
    name: "codewhale",
    core_source: pixtuoid_core::source::codewhale::SOURCE_NAME,
    default_config_path: crate::install::codewhale::default_config_path,
    hook_command: crate::install::codewhale::hook_command,
    primary: Primary::Config {
        merge_install: crate::install::codewhale::merge_install,
        merge_uninstall: crate::install::codewhale::merge_uninstall,
        verify_schema: crate::install::codewhale::verify_schema,
        beside: None,
        #[cfg(test)]
        no_owned_route: "`codewhale install` leaves a plugin disabled and untrusted until `/plugin trust` and `/plugin enable` run in a session (`docs/PLUGINS.md:79-81,151-152` @ v0.10.2)",
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    presence_probe: crate::install::codewhale::detect_installed,
    own_step: None,
    // Hooks load at launch, and only an action in a session, such as a workspace switch,
    // rebinds them (`crates/tui/src/tui/app/init.rs:637-644`,
    // `crates/tui/src/tui/ui/apply.rs:3511-3518` @ v0.10.4).
    pickup: Pickup::NextStart,
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || {
        crate::install::codewhale::CODEWHALE_EVENTS
            .iter()
            .map(|&(name, _)| name)
            .collect()
    },
};

pub(crate) const OPENCODE: Target = Target {
    name: "opencode",
    core_source: pixtuoid_core::source::opencode::SOURCE_NAME,
    default_config_path: crate::install::opencode::default_config_path,
    hook_command: crate::install::opencode::hook_command,
    primary: Primary::Owned {
        render: crate::install::opencode::render_plugin,
        installed_shim: crate::install::verify::baked_shim,
        holds_hooks: crate::install::opencode::holds_hooks,
        removed: || Ok(crate::install::opencode::REMOVED_STUB.to_owned()),
        verify_schema: crate::install::opencode::verify_schema,
        // Written through v0.19.0: opencode 2 logs "failed to load plugin" and marks the
        // plugin failed on every start (`packages/core/src/plugin/supervisor.ts:57-59`, v2.2.7).
        retired: Some(crate::install::opencode::V1_REMOVED_STUB),
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    // A post-uninstall stub still exists, so detect on opencode's own dirs
    // rather than our plugin file.
    presence_probe: crate::install::opencode::detect_installed,
    own_step: None,
    // `packages/core/src/plugin/supervisor.ts:219` watches `plugins/`.
    pickup: Pickup::Watches,
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || pixtuoid_core::source::opencode::DECODED_EVENTS.to_vec(),
};

pub(crate) const GROK: Target = Target {
    name: "grok",
    core_source: pixtuoid_core::source::grok::SOURCE_NAME,
    default_config_path: crate::install::grok::default_config_path,
    hook_command: crate::install::grok::hook_command,
    primary: Primary::Owned {
        render: crate::install::grok::render_hooks,
        installed_shim: crate::install::grok::installed_shim,
        holds_hooks: crate::install::grok::holds_hooks,
        removed: || Ok(crate::install::grok::REMOVED_STUB.to_owned()),
        verify_schema: crate::install::grok::verify_schema,
        retired: None,
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    presence_probe: crate::install::grok::detect_installed,
    own_step: None,
    // Hooks reload mid-session only on the user's `r` in its Hooks tab
    // (`crates/codegen/xai-grok-pager/docs/user-guide/10-hooks.md:609-611` @ 2bdd1d6).
    pickup: Pickup::NextStart,
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || crate::install::grok::GROK_EVENTS.to_vec(),
};

pub(crate) const CURSOR: Target = Target {
    name: "cursor",
    core_source: pixtuoid_core::source::cursor::SOURCE_NAME,
    default_config_path: crate::install::cursor::default_config_path,
    hook_command: crate::install::cursor::hook_command,
    primary: Primary::Config {
        merge_install: crate::install::cursor::merge_install,
        merge_uninstall: crate::install::cursor::merge_uninstall,
        verify_schema: crate::install::cursor::verify_schema,
        beside: None,
        #[cfg(test)]
        no_owned_route: "`~/.cursor/plugins/local` is the pre-publish test route, off by default on Enterprise, and a marketplace plugin is reviewed by hand (https://cursor.com/docs/plugins.md#test-plugins-locally)",
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    presence_probe: crate::install::cursor::detect_installed,
    own_step: None,
    pickup: Pickup::NextStart,
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || crate::install::cursor::CURSOR_EVENTS.to_vec(),
};

pub(crate) const HERMES: Target = Target {
    name: "hermes",
    core_source: pixtuoid_core::source::hermes::SOURCE_NAME,
    default_config_path: crate::install::hermes::default_config_path,
    hook_command: crate::install::hermes::hook_command,
    primary: Primary::Owned {
        render: crate::install::hermes::render_plugin,
        installed_shim: crate::install::hermes::installed_shim,
        holds_hooks: crate::install::hermes::holds_hooks,
        removed: || Ok(crate::install::hermes::REMOVED_STUB.to_owned()),
        verify_schema: crate::install::hermes::verify_schema,
        retired: None,
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    // The plugin is ours, so probe Hermes's own home dir instead.
    presence_probe: crate::install::hermes::detect_installed,
    own_step: None,
    pickup: Pickup::Plugin(&crate::install::hermes::HOST),
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || pixtuoid_core::source::hermes::DECODED_EVENTS.to_vec(),
};

pub(crate) const OPENCLAW: Target = Target {
    name: "openclaw",
    core_source: pixtuoid_core::source::openclaw::SOURCE_NAME,
    default_config_path: crate::install::openclaw::default_config_path,
    hook_command: crate::install::openclaw::hook_command,
    primary: Primary::Config {
        merge_install: crate::install::openclaw::merge_install,
        merge_uninstall: crate::install::openclaw::merge_uninstall,
        verify_schema: crate::install::openclaw::verify_schema,
        beside: Some(crate::install::openclaw::plugin_artifacts),
        #[cfg(test)]
        no_owned_route: "the conversation-hook grant is `plugins.entries.<id>.hooks.allowConversationAccess` in the user's config (https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/plugins/hooks.md?plain=1#L125-L126)",
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    // openclaw.json is created by OpenClaw itself; probe its own dir so
    // auto-detect fires whether or not we've installed.
    presence_probe: crate::install::openclaw::detect_installed,
    // A running gateway applies a config write unless reload mode is `off`, and a plugin
    // file only as a first install's (`openclaw::own_step`).
    own_step: Some(OwnStep::Written(crate::install::openclaw::own_step)),
    // A launch's refresh (`sources::converge_owned`) rewrites only the plugin dir, which
    // the gateway never watches: it loads edited plugin files at its next start or on
    // `openclaw plugins reload`
    // (https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/plugins/manage-plugins.md?plain=1#L302-L303).
    pickup: Pickup::NextStart,
    #[cfg(test)]
    registers: || {
        [
            crate::install::openclaw::OPENCLAW_EVENTS,
            crate::install::openclaw::OPENCLAW_VERDICT_EVENTS,
        ]
        .concat()
    },
    #[cfg(test)]
    consumes: crate::install::openclaw::OPENCLAW_VERDICT_EVENTS,
};

pub(crate) const JCODE: Target = Target {
    name: "jcode",
    core_source: pixtuoid_core::source::jcode::SOURCE_NAME,
    default_config_path: crate::install::jcode::default_config_path,
    hook_command: crate::install::jcode::hook_command,
    primary: Primary::Config {
        merge_install: crate::install::jcode::merge_install,
        merge_uninstall: crate::install::jcode::merge_uninstall,
        verify_schema: crate::install::jcode::verify_schema,
        beside: None,
        #[cfg(test)]
        no_owned_route: "hooks load only from `[hooks]` in `~/.jcode/config.toml` (`docs/HOOKS.md:11` @ v0.99.1)",
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    presence_probe: crate::install::jcode::detect_installed,
    own_step: None,
    // Each hook lookup reads a config it reloads once the file's mtime or length
    // changes (`crates/jcode-base/src/hooks.rs:230`, `crates/jcode-base/src/config.rs:323-343`,
    // `:416-418` @ v1.0.3).
    pickup: Pickup::Watches,
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || crate::install::jcode::JCODE_EVENTS.to_vec(),
};

pub(crate) const KIMI: Target = Target {
    name: "kimi",
    core_source: pixtuoid_core::source::kimi::SOURCE_NAME,
    default_config_path: crate::install::kimi::default_config_path,
    hook_command: crate::install::kimi::hook_command,
    primary: Primary::Config {
        merge_install: crate::install::kimi::merge_install,
        merge_uninstall: crate::install::kimi::merge_uninstall,
        verify_schema: crate::install::kimi::verify_schema,
        beside: None,
        #[cfg(test)]
        no_owned_route: "a plugin's hooks need `/plugins install`, a TUI command with no CLI form (`docs/en/customization/plugins.md:33,57` @ 2.4.1)",
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    // Kimi may not create config.toml until a provider is configured, so probe the
    // data root rather than the file we write.
    presence_probe: crate::install::kimi::detect_installed,
    own_step: None,
    // Its hooks runner indexes `[[hooks]]` once, and again only on a plugin reload, never
    // when config.toml reloads (`externalHooksRunnerService.ts:42-46` under
    // `packages/agent-core-v2/src/features/externalHooks/app/` @ 2.8.1).
    pickup: Pickup::NextStart,
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || crate::install::kimi::KIMI_EVENTS.to_vec(),
};

pub(crate) const DSH: Target = Target {
    name: "dsh",
    core_source: pixtuoid_core::source::dsh::SOURCE_NAME,
    default_config_path: crate::install::dsh::default_config_path,
    hook_command: crate::install::dsh::hook_command,
    primary: Primary::Config {
        merge_install: crate::install::dsh::merge_install,
        merge_uninstall: crate::install::dsh::merge_uninstall,
        verify_schema: crate::install::dsh::verify_schema,
        beside: Some(crate::install::dsh::plugin_artifacts),
        #[cfg(test)]
        no_owned_route: "a plugin reaches every profile only by a row in the one home patch file (`apps/cli/src/profile-boot.ts:68-73` @ dsh-v0.2.1-rc.5)",
    },
    // The plugin spawns the shim under Node by embedded path — no PATH.
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    presence_probe: crate::install::dsh::detect_installed,
    // Of the official profiles only `web` keeps `hmr`, which watches both user patch files
    // (`packages/boot/hmr/src/index.ts:385,406`); `acp-app`, `headless` and `sdk-app` disable
    // it in their `cordis.patch.yml`, and `sdk-minimal` lacks `base` (@ dsh-v0.2.2-rc.5).
    own_step: Some(OwnStep::Always(
        "running sessions must restart to load the plugin, except under the web profile",
    )),
    pickup: Pickup::NextStart,
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: crate::install::dsh::plugin_events,
};

pub(crate) const OMP: Target = Target {
    name: "omp",
    core_source: pixtuoid_core::source::omp::SOURCE_NAME,
    default_config_path: crate::install::omp::default_config_path,
    hook_command: crate::install::omp::hook_command,
    primary: Primary::Owned {
        render: crate::install::omp::render_extension,
        installed_shim: crate::install::verify::baked_shim,
        holds_hooks: crate::install::omp::holds_hooks,
        removed: || Ok(crate::install::omp::REMOVED_STUB.to_owned()),
        verify_schema: crate::install::omp::verify_schema,
        retired: None,
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    // A post-uninstall stub still exists, so detect on omp's own agent dir
    // rather than our file.
    presence_probe: crate::install::omp::detect_installed,
    own_step: None,
    // A session loads the extensions it discovers once, as it starts
    // (`packages/coding-agent/src/sdk.ts:3204-3208` @ v19.3.0).
    pickup: Pickup::NextStart,
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || pixtuoid_core::source::omp::DECODED_HOOK_EVENTS.to_vec(),
};

pub(crate) const ANTIGRAVITY: Target = Target {
    name: "antigravity",
    core_source: pixtuoid_core::source::antigravity::SOURCE_NAME,
    default_config_path: crate::install::antigravity::default_config_path,
    hook_command: crate::install::antigravity::hook_command,
    primary: Primary::Owned {
        render: crate::install::antigravity::render_hooks,
        installed_shim: crate::install::antigravity::installed_shim,
        holds_hooks: crate::install::antigravity::holds_hooks,
        removed: || Ok(crate::install::host_plugin::REMOVED_HOOKS.to_owned()),
        verify_schema: crate::install::antigravity::verify_schema,
        retired: None,
    },
    binary_strategy: BinaryStrategy::EmbedAbsolute,
    presence_probe: crate::install::antigravity::detect_installed,
    own_step: None,
    pickup: Pickup::Plugin(&crate::install::antigravity::HOST),
    #[cfg(test)]
    consumes: &[],
    #[cfg(test)]
    registers: || {
        crate::install::antigravity::AG_EVENTS
            .iter()
            .map(|&(name, _)| name)
            .collect()
    },
};

pub(crate) const TARGETS: &[&Target] = &[
    &CLAUDE,
    &CODEX,
    &REASONIX,
    &CODEWHALE,
    &OPENCODE,
    &CURSOR,
    &HERMES,
    &OPENCLAW,
    &GROK,
    &KIMI,
    &OMP,
    &DSH,
    &ANTIGRAVITY,
    &JCODE,
];

// No prod caller: prod joins on the source id via `by_source`. Kept for the
// target-registry tests; un-gate if prod ever needs it.
#[cfg(test)]
pub(crate) fn by_name(name: &str) -> Option<&'static Target> {
    TARGETS.iter().copied().find(|t| t.name == name)
}

/// The correct join for anything keyed on the source registry — `by_name` keys
/// on the CLI-facing `--target` name, which differs from the source id.
pub(crate) fn by_source(source_id: &str) -> Option<&'static Target> {
    TARGETS.iter().copied().find(|t| t.core_source == source_id)
}

/// Detection = the config FILE exists, not merely its parent dir: an empty
/// ~/.codex must NOT count as present.
pub(crate) fn config_present(path: &Path) -> bool {
    crate::install::io::resolve_symlink(path).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file pixtuoid writes into another CLI's tree, installed or as an
    /// uninstall leaves it, names the Sources panel's key in plain text, out
    /// of reach of `panels::keys`, so the pair is pinned here.
    #[test]
    fn every_file_naming_the_sources_panel_names_its_key() {
        let named = format!("press {}", crate::panels::keys::SOURCES);
        let mut checked = 0;
        for t in TARGETS {
            let Primary::Owned {
                render, removed, ..
            } = &t.primary
            else {
                continue;
            };
            let installed = render("pixtuoid-hook").expect("renders");
            let removed = removed().expect("renders");
            for text in [installed.as_str(), removed.as_str()] {
                if text.contains("Sources panel") {
                    assert!(text.contains(&named), "{}: {text}", t.name);
                    checked += 1;
                }
            }
        }
        assert!(checked > 0, "no file names the Sources panel");
    }

    #[test]
    fn by_name_resolves_claude_and_rejects_unknown() {
        assert_eq!(by_name("claude").unwrap().name, "claude");
        assert_eq!(by_name("codex").unwrap().name, "codex");
        assert_eq!(by_name("reasonix").unwrap().name, "reasonix");
        assert_eq!(by_name("codewhale").unwrap().name, "codewhale");
        assert_eq!(by_name("opencode").unwrap().name, "opencode");
        assert_eq!(by_name("cursor").unwrap().name, "cursor");
        assert_eq!(by_name("hermes").unwrap().name, "hermes");
        assert_eq!(by_name("openclaw").unwrap().name, "openclaw");
        assert_eq!(by_name("kimi").unwrap().name, "kimi");
        assert!(by_name("nope").is_none());
        assert!(by_name("all").is_none()); // "all" is a meta-value, not a Target
    }

    #[test]
    fn by_source_resolves_claude_via_core_source_not_name() {
        assert_eq!(by_source("claude-code").unwrap().name, "claude");
        assert!(by_name("claude-code").is_none());
        assert!(by_source("nope").is_none());
    }

    #[test]
    fn config_present_checks_file_existence() {
        let dir = tempfile::TempDir::new().unwrap();
        let p = dir.path().join("x.json");
        assert!(!config_present(&p));
        std::fs::write(&p, "{}").unwrap();
        assert!(config_present(&p));
    }

    #[test]
    fn every_target_names_a_registered_source() {
        use pixtuoid_core::source::registry;
        for t in TARGETS {
            assert!(
                registry::registered_source_names().any(|s| s == t.core_source),
                "install target {:?} names core_source {:?}, which is not a registered source \
                 (typo, or a renamed source) — fix the target or register the source",
                t.name,
                t.core_source
            );
        }
    }

    /// SECURITY.md names the CLIs pixtuoid installs as a plugin, in whose own
    /// config connect and disconnect sweep every hook running the shim, as text
    /// no build reaches.
    #[test]
    fn the_security_policy_names_each_plugin_cli() {
        let policy = crate::test_io::repo_prose("SECURITY.md");
        let section = crate::test_io::doc_section(&policy, "Hook installation");
        for t in TARGETS {
            let name = t.display_name();
            assert_eq!(
                section.contains(name),
                t.host().is_some(),
                "SECURITY.md's Hook installation must name {name} exactly when it is a plugin CLI"
            );
            assert!(
                t.host().is_none_or(|h| h.shim_hooks.is_some()),
                "{name} is a plugin CLI whose config connect and disconnect don't sweep, \
                 which SECURITY.md says they do"
            );
        }
    }

    // Derived from the registry, so no exemption list drifts.
    #[test]
    fn every_hook_bearing_source_has_an_install_target() {
        use pixtuoid_core::source::registry::{self, descriptor_for};
        for src in registry::registered_source_names() {
            let d = descriptor_for(src).expect("registered source must have a descriptor row");
            if d.is_hook_bearing() {
                assert!(
                    TARGETS.iter().any(|t| t.core_source == src),
                    "source {src:?} reaches pixtuoid over the hook socket but has no install \
                     target, so nothing ever sends on it. Add a Target in install/target.rs."
                );
            }
        }
    }

    #[test]
    fn every_hook_a_profiled_cli_forwards_is_fired_or_owed() {
        use std::collections::BTreeSet;
        for p in pixtuoid_core::harness::hermetic::PROFILES {
            // A CLI with no install target forwards no hook (copilot).
            let forwarded: BTreeSet<&str> = by_source(p.source)
                .map(|t| {
                    let mut hooks = (t.registers)();
                    hooks.retain(|h| !t.consumes.contains(h));
                    hooks
                })
                .unwrap_or_default()
                .into_iter()
                .collect();
            let accounted: BTreeSet<&str> = p
                .scenarios
                .iter()
                .flat_map(|s| s.expects.iter().copied())
                .chain(p.not_yet.iter().copied())
                .collect();
            assert_eq!(
                forwarded, accounted,
                "{}: a forwarded hook no scenario fires belongs in not_yet; \
                 an expected or not_yet hook the install never forwards is stale",
                p.source
            );
        }
    }

    /// A merge is the last resort, so each answers CONTRIBUTING's "Where can hooks
    /// live?" where an author can't skip it and a reviewer can check the cite.
    #[test]
    fn every_merge_cites_why_no_owned_route_runs_unattended() {
        for t in TARGETS {
            if let Primary::Config { no_owned_route, .. } = t.primary {
                assert!(
                    no_owned_route.contains("https://") || no_owned_route.contains(" @ "),
                    "{}: no_owned_route needs an upstream cite, `path:line @ version` or a URL",
                    t.name
                );
            }
        }
    }

    #[test]
    fn target_core_sources_are_unique() {
        use std::collections::HashSet;
        let set: HashSet<&str> = TARGETS.iter().map(|t| t.core_source).collect();
        assert_eq!(
            set.len(),
            TARGETS.len(),
            "two install targets claim the same core_source — one source, double hooks"
        );
    }
}
