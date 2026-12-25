//! The source-control CORE: detect / connect / disconnect / reconcile, TUI-free.
//!
//! A source is connected by ONE fact, [`is_on`]'s. The mutating ops here change
//! that fact, and a running instance's live `ConnectedSources` only through
//! [`refresh_gate`]; otherwise it reflects the change on its next launch.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::Result;
use pixtuoid_core::remote::{Changed, Outcome};
#[cfg(feature = "serve")]
use pixtuoid_core::remote::{SourceRow, SourceState};
use pixtuoid_core::source::manager::SourceDeath;
use pixtuoid_core::source::registry;

use crate::config;
use crate::install::verify::{Repair, SchemaVerifyResult};
use crate::install::{
    self, InstallOutcome, InstallReport, UninstallOutcome, UninstallReport,
    target::{
        HostRegistration, Pickup, PluginCopy, PluginReload, PluginWrite, Refresh, Target, by_source,
    },
};
use crate::runtime::ConnectedSources;

/// The wire-facing outcome token — a CLOSED set, published in the JSON schema
/// as an `enum` so the generated Raycast type is a string-literal UNION.
/// Widening it is a wire change under the `OutcomeRow` handshake rule below,
/// not a free extension: an installed store copy won't match a new token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub(crate) enum WireOutcome {
    Connected,
    Disconnected,
    NoOp,
    Failed,
}

impl WireOutcome {
    pub(crate) fn token(self) -> &'static str {
        match self {
            WireOutcome::Connected => "connected",
            WireOutcome::Disconnected => "disconnected",
            WireOutcome::NoOp => "no_op",
            WireOutcome::Failed => "failed",
        }
    }
}

/// The same tokens on a device's wire, which
/// `wire_outcomes_are_a_devices_outcomes` pins.
impl From<WireOutcome> for Outcome {
    fn from(outcome: WireOutcome) -> Self {
        match outcome {
            WireOutcome::Connected => Outcome::Connected,
            WireOutcome::Disconnected => Outcome::Disconnected,
            WireOutcome::NoOp => Outcome::NoOp,
            WireOutcome::Failed => Outcome::Failed,
        }
    }
}

impl std::fmt::Display for WireOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.token())
    }
}

/// One `{id, outcome, message?}` row of the `--json` batch envelope
/// `connect`/`disconnect`/`sources set` print.
///
/// Treat this wire as PUBLISHED: installed Raycast store copies parse it
/// independently of the binary's version, so a further shape change needs a
/// version handshake, never another flag-day edit. The token spelling is pinned
/// by `wire_outcome_tokens_are_stable_and_round_trip`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
// `deny_unknown_fields` ⇒ `additionalProperties: false` (rationale on `SourceStatus`).
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub(crate) struct OutcomeRow {
    /// The registry source id the outcome applies to (e.g. `codex`).
    pub id: String,
    /// The bare machine token; human text rides in `message`.
    pub outcome: WireOutcome,
    /// Human-readable detail, present exactly when the outcome carries any
    /// (`failed`) and OMITTED rather than `null` otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl OutcomeRow {
    /// `done`'s row. A failure's reason is control-char-stripped HERE, where the
    /// untrusted value enters the row: it folds another CLI's config content
    /// verbatim (a failed `connect codewhale` embeds the RAW offending source
    /// line) and `sources_cli::text_lines` prints it to a real terminal (R0615-06).
    pub(crate) fn new(id: &str, done: &Result<Made>) -> Self {
        let (outcome, message) = match done {
            Ok(made) => (made.outcome(), None),
            Err(e) => (
                WireOutcome::Failed,
                Some(crate::strip_control_chars(
                    &crate::install::io::failure_reason(e),
                )),
            ),
        };
        OutcomeRow {
            id: id.to_owned(),
            outcome,
            message,
        }
    }
}

/// The STABLE `pixtuoid sources --json` wire contract the Raycast extension
/// parses. Deliberately a flat DTO, NOT the internal `ConnectionRow` (whose
/// shape is a UI concern free to change).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
// `deny_unknown_fields` ⇒ `additionalProperties: false`, so the generated TS type
// has no index signature and a consumer typo is a `tsc` error.
#[cfg_attr(test, derive(schemars::JsonSchema), schemars(deny_unknown_fields))]
pub(crate) struct SourceStatus {
    pub id: String,
    pub display_name: String,
    pub connected: bool,
    pub cli_present: bool,
    /// The source's worst issue as one line, then the command to run next, where there
    /// is one, or `null` if none was found: a broken install or decode drift, set for
    /// a source connected in config, its CLI present or not.
    // Generates `health?: string | null`. Do NOT add `schemars(required)` to force
    // it required: that STRIPS the `| null` → the WRONG `health: string`, and the
    // wire CAN be null. Optional is a harmless superset; nullable is load-bearing.
    pub health: Option<String>,
}

/// Resolve a user-supplied id to the registry id, or a clear error — the CLI
/// surface takes arbitrary input.
///
/// # Errors
///
/// If `id` is not a registered source name.
pub(crate) fn registered_id(id: &str) -> Result<&'static str> {
    registry::registered_source_names()
        .find(|s| *s == id)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "unknown source '{id}' (known: {})",
                registry::registered_source_names()
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

/// `FlagOnly` for a flag-only source.
#[derive(Debug)]
pub(crate) enum ConnectOutcome {
    FlagOnly,
    Installed(InstallReport),
}

#[derive(Debug)]
pub(crate) enum DisconnectOutcome {
    FlagOnly,
    Uninstalled(UninstallReport),
}

/// Whether each registered source is connected, by [`is_on`].
pub(crate) fn connected(app: &config::AppConfig) -> HashSet<String> {
    connected_with(app, installed_hooks)
}

/// [`connected`] with the hook read injected.
fn connected_with(
    app: &config::AppConfig,
    hooked: impl Fn(&str) -> Option<bool>,
) -> HashSet<String> {
    registry::registered_source_names()
        .filter(|sid| is_on(app, sid, &hooked))
        .map(String::from)
        .collect()
}

/// Whether `sid`'s hooks are installed; `None` for a flag-only source.
fn installed_hooks(sid: &str) -> Option<bool> {
    by_source(sid).map(|t| install::has_hooks(t, None))
}

/// The one fact for `sid`: `hooked(sid)`, else its `[sources]` flag.
fn is_on(app: &config::AppConfig, sid: &str, hooked: impl Fn(&str) -> Option<bool>) -> bool {
    hooked(sid).unwrap_or(app.sources.get(sid) == Some(&true))
}

/// Rewrite every target's retired stub ([`install::heal_retired_stub`]), connected
/// or not, then bring every connected source's owned plugin files to this build
/// ([`install::converge`]), the copy a CLI runs to those files, and a CLI that can
/// be told to reload them, and return the targets whose CLI still has a newer
/// plugin to load: at its next start, or, where a reload failed, by a reconnect.
/// A failure leaves the install for the boot warning and doctor to report, and the
/// next launch retries it.
pub(crate) fn converge_owned(connected: &HashSet<String>) -> Vec<&'static Target> {
    converge_owned_with(
        install::TARGETS,
        connected,
        |t| install::heal_retired_stub(t, None),
        |t| install::converge(t, None),
    )
}

/// [`converge_owned`] over `targets`, with the heal and the convergence injected.
fn converge_owned_with(
    targets: &[&'static Target],
    connected: &HashSet<String>,
    heal: impl Fn(&'static Target) -> Result<bool>,
    converge: impl Fn(&'static Target) -> Result<Option<install::Converged>>,
) -> Vec<&'static Target> {
    let mut refreshed = Vec::new();
    for t in targets.iter().copied() {
        match heal(t) {
            Ok(true) => tracing::info!(cli = t.name, "rewrote a stub an older pixtuoid left"),
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(cli = t.name, error = ?e, "could not rewrite a stub an older pixtuoid left");
            }
        }
        if !connected.contains(t.core_source) {
            continue;
        }
        let done = match converge(t) {
            Ok(Some(done)) => done,
            Ok(None) => continue,
            Err(e) => {
                tracing::warn!(cli = t.name, error = ?e, "could not refresh the plugin to this build");
                continue;
            }
        };
        for (path, _) in &done.rewritten {
            tracing::info!(cli = t.name, path = ?path, "refreshed a plugin file to this build");
        }
        for (path, error) in &done.failed {
            tracing::warn!(cli = t.name, path = ?path, error = ?error, "could not refresh a plugin file to this build");
        }
        let rewrote = !done.rewritten.is_empty();
        let loads_new = match t.pickup {
            Pickup::NextStart => rewrote,
            Pickup::Watches => false,
            Pickup::Plugin(host) => match &host.refresh {
                Refresh::NextStart => rewrote,
                Refresh::Recopy(copy) => recopy(host, copy, t).unwrap_or_else(|e| {
                    tracing::warn!(cli = t.name, error = ?e, "could not re-copy the plugin to this build");
                    false
                }),
                Refresh::Reload(reload) => {
                    let failed = reload_failed(host, reload, rewrote, t);
                    // The disk then says what the CLI runs, so the next launch rewrites
                    // and reloads again.
                    if failed && let Err(e) = install::put_back(&done.rewritten) {
                        tracing::warn!(cli = t.name, error = ?e, "could not put back the plugin its CLI still runs");
                    }
                    rewrote && failed
                }
            },
        };
        if loads_new {
            refreshed.push(t);
        }
    }
    refreshed
}

/// Re-copy `t`'s plugin when the copy its CLI runs differs from the owned files, and
/// say whether it did. A disabled plugin stays as the user left it.
fn recopy(host: &HostRegistration, copy: &PluginCopy, t: &Target) -> Result<bool> {
    if !(host.is_registered)()? || !(copy.stale)(&(t.default_config_path)()?)? {
        return Ok(false);
    }
    (copy.recopy)()?;
    Ok(true)
}

/// Run `reload` to load `t`'s plugin into its running CLI when it was rewritten or
/// an earlier reload left it off, and say whether that failed, leaving the CLI on the
/// old one. A plugin the user disabled stays as they left it.
fn reload_failed(
    host: &HostRegistration,
    reload: &PluginReload,
    rewrote: bool,
    t: &Target,
) -> bool {
    let reloaded = (reload.pending)()
        .and_then(|pending| Ok(pending || (rewrote && (host.is_registered)()?)))
        .and_then(|due| if due { (reload.reload)() } else { Ok(()) });
    if let Err(e) = &reloaded {
        tracing::warn!(cli = t.name, error = ?e, "could not reload the plugin into its CLI");
    }
    reloaded.is_err()
}

/// The line a launch prints for a target [`converge_owned`] returned: its CLI now
/// has a newer plugin to load, a reconnect worded as `reconnect`.
pub(crate) fn refreshed_notice(t: &Target, reconnect: &str) -> String {
    let primary = (t.default_config_path)()
        .and_then(|path| install::io::read_config(&path))
        .unwrap_or_default();
    refreshed_notice_over(t, &primary, reconnect)
}

/// [`refreshed_notice`] over `primary`, the primary as the launch left it.
fn refreshed_notice_over(t: &Target, primary: &str, reconnect: &str) -> String {
    let name = t.display_name();
    // A launch rewrites only pixtuoid's own files, never a merged config, so no merge
    // changed one.
    let refreshed = PluginWrite {
        written: true,
        replaced: true,
    };
    let step = t.step_after(primary, false, refreshed).map_or_else(
        // A failed reload, which a connect runs again: `converge_owned` returns no
        // target that watches its files.
        || format!("{reconnect} to load it"),
        str::to_owned,
    );
    format!("pixtuoid: refreshed the {name} plugin to this build — {step}")
}

/// Onboarding opens when nothing is connected — unless the config failed to
/// load, which means "previously configured": every write its apply makes
/// would be refused by `update_config`.
pub(crate) fn is_first_run(connected: &HashSet<String>, load_degraded: bool) -> bool {
    !load_degraded && connected.is_empty()
}

/// [`connected`] for one source, as the live gate re-reads it after a change.
pub(crate) fn is_connected(cfg: &Path, sid: &str) -> bool {
    is_on(&config::load(cfg, &mut Vec::new()), sid, installed_hooks)
}

/// Rewrite `[sources]` whole, as the flags [`is_on`] reads once `sid`'s `change`
/// applies, so a key no reader looks at never outlives a change.
/// A `change` goes in before any hook write, so a config `update_config` refuses
/// stops the op with nothing to undo.
fn write_flags(cfg: &Path, sid: &str, change: Option<bool>) -> Result<()> {
    let keep: Vec<&str> = registry::registered_source_names()
        .filter(|s| by_source(s).is_none())
        .collect();
    config::save_flag_sources(cfg, &keep, change.map(|on| (sid, on)))
}

/// Connect a source: install its hooks, or turn on a flag-only source's flag;
/// what that did, which every surface that connects one words.
///
/// **Honors the explicit id — it does NOT gate on CLI presence.** Unlike the
/// in-TUI panel (which renders an absent CLI as `NoCli` and refuses the toggle),
/// this installs for any registered id even if that CLI isn't installed yet —
/// pre-provisioning for automation/onboarding where the caller stated intent. A
/// plugin-host source is the exception: it registers through its CLI, which must
/// be on PATH.
///
/// # Errors
///
/// If `id` is not a registered source, rewriting `[sources]` fails, or the hook install fails.
pub(crate) fn connect(cfg: &Path, id: &str) -> Result<Made> {
    let sid = registered_id(id)?;
    connect_target(cfg, sid, by_source(sid)).map(|done| connected_change(sid, done))
}

/// The core of [`connect`], with `target` passed EXPLICITLY so tests can inject
/// a deterministic-fail fake.
fn connect_target(
    cfg: &Path,
    sid: &'static str,
    target: Option<&Target>,
) -> Result<ConnectOutcome> {
    write_flags(cfg, sid, target.is_none().then_some(true))?;
    let Some(t) = target else {
        return Ok(ConnectOutcome::FlagOnly);
    };
    let installed = install::install_target(t, None)?;
    Ok(ConnectOutcome::Installed(installed))
}

/// [`connect`]'s disconnect: uninstall its hooks, or turn off a flag-only
/// source's flag.
///
/// # Errors
///
/// If `id` is not a registered source, rewriting `[sources]` fails, or the hook removal fails.
pub(crate) fn disconnect(cfg: &Path, id: &str) -> Result<Made> {
    let sid = registered_id(id)?;
    disconnect_target(cfg, sid, by_source(sid)).map(|done| disconnected_change(sid, done))
}

fn disconnect_target(
    cfg: &Path,
    sid: &'static str,
    target: Option<&Target>,
) -> Result<DisconnectOutcome> {
    write_flags(cfg, sid, Some(false))?;
    Ok(match target {
        Some(t) => DisconnectOutcome::Uninstalled(install::uninstall_target(t, None)?),
        None => DisconnectOutcome::FlagOnly,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Action {
    Connect,
    Disconnect,
    NoOp,
    /// Wanted and connected, its install broken in a way a connect leaves: that
    /// break, which only the user's edit repairs.
    ByHand(String),
}

/// One source of a batch and its change: what it did, or why it failed.
pub(crate) type SourceChange = (&'static str, Result<Made>);

pub(crate) use made::Made;

/// Its own module, so nothing else in `sources` can write a [`Made`] whose two
/// halves disagree.
mod made {
    use super::{Changed, WireOutcome};

    /// A change this build made: the closed token it is reported under, held
    /// from where it is made, since [`Changed`]'s outcome is open to a newer
    /// server's.
    #[derive(Debug, PartialEq, Eq)]
    pub(crate) struct Made {
        outcome: WireOutcome,
        changed: Changed,
    }

    impl Made {
        /// [`Changed::new`], with `outcome` as its token.
        pub(crate) fn new(
            sid: &'static str,
            on: bool,
            outcome: WireOutcome,
            hook_off_path: bool,
            step: Option<&'static str>,
            plugin_left: Option<&'static str>,
        ) -> Self {
            let changed = Changed::new(sid, on, outcome.into(), hook_off_path, step, plugin_left);
            Self { outcome, changed }
        }

        /// [`Changed::no_cli`], a no-op.
        #[cfg(feature = "serve")]
        pub(super) fn no_cli(sid: &'static str) -> Self {
            Self {
                outcome: WireOutcome::NoOp,
                changed: Changed::no_cli(sid),
            }
        }

        /// [`Changed::failed`], the one shape a failed device change takes.
        #[cfg(feature = "serve")]
        pub(super) fn failed(sid: &'static str, on: bool, by_hand: bool) -> Self {
            Self {
                outcome: WireOutcome::Failed,
                changed: Changed::failed(sid, on, by_hand),
            }
        }

        pub(crate) fn outcome(&self) -> WireOutcome {
            self.outcome
        }

        pub(crate) fn changed(&self) -> &Changed {
            &self.changed
        }

        #[cfg(feature = "serve")]
        pub(super) fn into_changed(self) -> Changed {
            self.changed
        }
    }
}

/// What wanting a source connected, or not, asks of it: a connected source whose
/// install is broken is not the connection wanted, so wanting it connects it again
/// when that repairs it. `broken` reads the install, so it is asked only of a
/// wanted, connected source, the one case it decides.
fn plan(
    want: bool,
    connected: bool,
    broken: impl FnOnce() -> Option<SchemaVerifyResult>,
) -> Action {
    match (want, connected) {
        (true, false) => Action::Connect,
        (true, true) => broken().map_or(Action::NoOp, |install| match install.repair() {
            Repair::Reconnect => Action::Connect,
            Repair::ByHand => Action::ByHand(install.broken_summary()),
        }),
        (false, true) => Action::Disconnect,
        (false, false) => Action::NoOp,
    }
}

/// [`plan`] of every source from the CURRENT connected-set to the DESIRED one,
/// its only I/O `broken`'s — the declarative "connected set = exactly these"
/// semantics `sources set` needs. Ids outside the source registry are ignored
/// here; the I/O wrapper validates them up front so an unknown id is a loud
/// error, not a silent drop.
pub(crate) fn plan_reconcile(
    current: &HashSet<String>,
    desired: &HashSet<String>,
    broken: impl Fn(&str) -> Option<SchemaVerifyResult>,
) -> Vec<(&'static str, Action)> {
    registry::registered_source_names()
        .map(|sid| {
            let action = plan(desired.contains(sid), current.contains(sid), || broken(sid));
            (sid, action)
        })
        .collect()
}

/// `sid`'s install, when broken, by the verdict doctor and the Sources panel show.
fn broken_install(sid: &str) -> Option<SchemaVerifyResult> {
    let diag = crate::doctor::diagnose(sid, "", None);
    diag.broken_install()?;
    diag.install
}

/// Declarative apply: make the connected set EXACTLY `desired`, reporting each
/// source (a failed item doesn't abort the batch).
pub(crate) fn reconcile_to(cfg: &Path, desired: &HashSet<String>) -> Vec<SourceChange> {
    reconcile_from(
        cfg,
        &connected(&config::load(cfg, &mut Vec::new())),
        desired,
    )
}

/// [`reconcile_to`] from an injected `current`.
fn reconcile_from(
    cfg: &Path,
    current: &HashSet<String>,
    desired: &HashSet<String>,
) -> Vec<SourceChange> {
    plan_reconcile(current, desired, broken_install)
        .into_iter()
        .map(|(sid, action)| {
            let done = match action {
                Action::Connect => connect(cfg, sid),
                Action::Disconnect => disconnect(cfg, sid),
                Action::NoOp => Ok(unchanged(sid, desired.contains(sid))),
                Action::ByHand(why) => Err(anyhow::Error::msg(why)),
            };
            (sid, done)
        })
        .collect()
}

/// A change of `sid` to `on` that had nothing to do.
fn unchanged(sid: &'static str, on: bool) -> Made {
    Made::new(sid, on, WireOutcome::NoOp, false, None, None)
}

/// Re-read `source_id`'s connection into the live gate after a change, whatever its
/// outcome: a failed install or uninstall can still have moved the hooks.
pub(crate) fn refresh_gate(config_path: &Path, connected: &ConnectedSources, source_id: &str) {
    connected.set(source_id, is_connected(config_path, source_id));
}

/// [`connect`] `sid` and re-read the live gate, as the Sources panel and a
/// paired device change a running instance's sources.
///
/// # Errors
///
/// If the connect fails, its reason.
pub(crate) fn connect_source(
    cfg: &Path,
    connected: &ConnectedSources,
    sid: &'static str,
) -> Result<Made> {
    let done = connect(cfg, sid);
    refresh_gate(cfg, connected, sid);
    done
}

/// Both install outcomes read as connected, the flag flip being the real action;
/// matched whole, so a new one must be ruled on here.
fn connected_change(sid: &'static str, done: ConnectOutcome) -> Made {
    let (hook_off_path, step) = match done {
        ConnectOutcome::Installed(InstallReport {
            outcome: InstallOutcome::Installed | InstallOutcome::AlreadyUpToDate,
            path_warning,
            step,
        }) => (path_warning, step),
        ConnectOutcome::FlagOnly => (false, None),
    };
    Made::new(sid, true, WireOutcome::Connected, hook_off_path, step, None)
}

/// [`connect_source`]'s disconnect.
///
/// # Errors
///
/// If the disconnect fails, its reason.
pub(crate) fn disconnect_source(
    cfg: &Path,
    connected: &ConnectedSources,
    sid: &'static str,
) -> Result<Made> {
    let done = disconnect(cfg, sid);
    refresh_gate(cfg, connected, sid);
    done
}

/// [`connected_change`]'s disconnect.
fn disconnected_change(sid: &'static str, done: DisconnectOutcome) -> Made {
    let plugin_left = match done {
        DisconnectOutcome::Uninstalled(UninstallReport {
            outcome: UninstallOutcome::Removed | UninstallOutcome::NothingToRemove,
            plugin_left_registered,
        }) => plugin_left_registered.map(|cli| cli.command),
        DisconnectOutcome::FlagOnly => None,
    };
    Made::new(
        sid,
        false,
        WireOutcome::Disconnected,
        false,
        None,
        plugin_left,
    )
}

/// What the Sources panel's
/// [`keys::SOURCE_TOGGLE`](crate::panels::keys::SOURCE_TOGGLE) does to a source in
/// a [`ConnState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ToggleIntent {
    /// It is connected, so it disconnects; the panel asks first.
    Disconnect,
    Connect,
    /// Absent CLI that was never connected — an inert "not detected" hint.
    Hint,
}

/// The load-bearing arm is `NoCli { connected: true }` → `Disconnect`: a source whose
/// CLI vanished is still disconnectable, since its hooks live in the config, not in the
/// missing binary.
pub(crate) fn toggle_intent(state: ConnState) -> ToggleIntent {
    match state {
        ConnState::Connected | ConnState::NoCli { connected: true } => ToggleIntent::Disconnect,
        ConnState::Disconnected => ToggleIntent::Connect,
        ConnState::NoCli { connected: false } => ToggleIntent::Hint,
    }
}

/// A paired device's change of `source` to `on`, [`plan`]ned as `sources set` plans
/// one, save that it connects no CLI this machine lacks, as the Sources panel
/// doesn't, made and audited for the device `who`: what it did, or `None` for a
/// source this build doesn't know.
#[cfg(feature = "serve")]
pub(crate) fn device_change(
    cfg: &Path,
    connected: &ConnectedSources,
    who: &str,
    source: &str,
    on: bool,
) -> Option<Changed> {
    device_change_with(cfg, connected, who, source, on, by_source)
}

/// [`device_change`] with the lookup of the target whose CLI it looks for injected.
#[cfg(feature = "serve")]
fn device_change_with(
    cfg: &Path,
    connected: &ConnectedSources,
    who: &str,
    source: &str,
    on: bool,
    target_of: impl Fn(&str) -> Option<&'static Target>,
) -> Option<Changed> {
    let Ok(sid) = registered_id(source) else {
        tracing::info!(device = ?who, source = ?source, on, outcome = %"unsupported", "a device changed a source");
        return None;
    };
    let made = change_from(cfg, connected, sid, on, || cli_present(target_of(sid)));
    let outcome = made.outcome();
    tracing::info!(device = ?who, source = ?source, on, outcome = %outcome, "a device changed a source");
    Some(made.into_changed())
}

/// [`device_change`] of `sid`, whose CLI `present` says this machine has.
#[cfg(feature = "serve")]
fn change_from(
    cfg: &Path,
    connected: &ConnectedSources,
    sid: &'static str,
    on: bool,
    present: impl FnOnce() -> bool,
) -> Made {
    // No key or device connects a CLI this machine lacks.
    if on && !present() {
        return Made::no_cli(sid);
    }
    // Each arm decides what the device's line points at, so a later variant
    // can't inherit the wrong half's command.
    let (done, by_hand) = match plan(on, connected.is_connected(sid), || broken_install(sid)) {
        Action::Connect => (connect_source(cfg, connected, sid), false),
        Action::Disconnect => (disconnect_source(cfg, connected, sid), false),
        Action::NoOp => return unchanged(sid, on),
        Action::ByHand(why) => (Err(anyhow::Error::msg(why)), true),
    };
    done.unwrap_or_else(|e| {
        tracing::warn!(source = sid, error = ?e, "a device's change failed");
        Made::failed(sid, on, by_hand)
    })
}

/// Connect each of `ids` — onboarding's confirm and `setup --yes`. Nothing is
/// connected on a first run, so an id left out needs no change.
pub(crate) fn connect_each(cfg: &Path, ids: &[&'static str]) -> Vec<SourceChange> {
    ids.iter().map(|&sid| (sid, connect(cfg, sid))).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnState {
    Connected,
    Disconnected,
    /// A target-bearing CLI that isn't installed on this machine. Carries
    /// whether its hooks are installed, because a connected-but-absent source is
    /// still disconnectable — its hooks live in the config, not the missing
    /// binary — so the toggle needs the bit the `NoCli` display hides.
    NoCli {
        connected: bool,
    },
}

/// One row = one agent CLI (the union of registry sources + install targets).
#[derive(Debug, Clone)]
pub struct ConnectionRow {
    /// The core source id — joined to an install target via `Target.core_source`.
    pub source_id: &'static str,
    /// 2-char badge id (`cc`/`cx`/…), from the source descriptor.
    pub label_prefix: &'static str,
    pub display_name: &'static str,
    pub state: ConnState,
    /// The config the hooks live in; `None` for no-target (JSONL-only) rows.
    pub config_path: Option<PathBuf>,
    /// `None` ⇒ connect/disconnect is a flag-only flip (no hooks to write).
    pub target: Option<&'static Target>,
    /// Cached health: a connected source's worst issue, its CLI present or not;
    /// `None` for a disconnected one.
    pub health: Option<Health>,
}

/// What [`row_health`] found wrong with a connected source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Health {
    /// Its [`broken_summary`](crate::doctor::SourceDiagnostics::broken_summary),
    /// and what repairs it.
    Broken { summary: String, repair: Repair },
    /// Its decode drift events.
    Drift(u64),
}

/// What a surface prescribes for a [`Health`], each in its own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Remedy {
    Reconnect,
    /// `pixtuoid doctor`, which reads what drifted from the log.
    Doctor,
}

impl Health {
    /// The one decision of what every surface prescribes for a source in `state`.
    pub(crate) fn remedy(&self, state: ConnState) -> Option<Remedy> {
        match self {
            Self::Broken {
                repair: Repair::Reconnect,
                ..
            } if state == ConnState::Connected => Some(Remedy::Reconnect),
            // No key or device connects a CLI this machine lacks, and a by-hand
            // issue names its own fix.
            Self::Broken { .. } => None,
            Self::Drift(_) => Some(Remedy::Doctor),
        }
    }

    /// As one line: the defect, then its [`remedy`](Self::remedy), a reconnect
    /// worded as `reconnect`, the surface's own way to it.
    pub(crate) fn line(&self, state: ConnState, reconnect: &str) -> String {
        let defect = match self {
            Self::Broken { summary, .. } => format!("⚠ {summary}"),
            Self::Drift(n) => format!("⚠ {n} decode drift"),
        };
        match self.remedy(state) {
            Some(Remedy::Reconnect) => format!("{defect} — {reconnect}"),
            Some(Remedy::Doctor) => format!("{defect} — run `pixtuoid doctor`"),
            None => defect,
        }
    }
}

impl ConnectionRow {
    /// Its health as one [`line`](Health::line).
    pub(crate) fn health_line(&self, reconnect: &str) -> Option<String> {
        Some(self.health.as_ref()?.line(self.state, reconnect))
    }
}

/// The reconnect of `ids` as a CLI surface words it: [`connect`] reinstalls each.
pub(crate) fn connect_command(ids: &[&str]) -> String {
    format!("run `pixtuoid connect {}`", ids.join(" "))
}

/// Per-target filesystem facts, injected so `build_rows_from` is pure. `Some`
/// exactly when the row has an install target.
#[derive(Debug, Clone)]
pub(crate) struct RowFacts {
    pub present: bool,
    pub config_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub(crate) struct RowInput {
    pub source: &'static registry::SourceDescriptor,
    pub target: Option<&'static Target>,
    pub facts: Option<RowFacts>,
    pub connected: bool,
    pub health: Option<Health>,
}

/// Whether `target`'s CLI is on this machine, which a source with no install
/// target has none to miss.
pub(crate) fn cli_present(target: Option<&Target>) -> bool {
    target.is_none_or(|t| (t.presence_probe)())
}

/// A row's state: an absent CLI's before its connection.
pub(crate) fn conn_state(no_cli: bool, connected: bool) -> ConnState {
    if no_cli {
        ConnState::NoCli { connected }
    } else if connected {
        ConnState::Connected
    } else {
        ConnState::Disconnected
    }
}

/// A source's worst diagnostic, as its Sources row shows it: install-broken
/// (hooks can't fire) outranks decode drift.
pub(crate) fn row_health(d: &crate::doctor::SourceDiagnostics) -> Option<Health> {
    if let (Some(summary), Some(install)) = (d.broken_summary(), d.broken_install()) {
        return Some(Health::Broken {
            summary,
            repair: install.repair(),
        });
    }
    let n = d.drift.total();
    (n > 0).then_some(Health::Drift(n))
}

pub(crate) fn build_rows_from(inputs: Vec<RowInput>) -> Vec<ConnectionRow> {
    inputs
        .into_iter()
        .map(|input| {
            let no_cli = matches!(
                (&input.target, &input.facts),
                (Some(_), Some(f)) if !f.present
            );
            let state = conn_state(no_cli, input.connected);
            ConnectionRow {
                source_id: input.source.name,
                label_prefix: input.source.label_prefix,
                display_name: input.source.display_name,
                state,
                config_path: input.facts.and_then(|f| f.config_path),
                target: input.target,
                health: input.health,
            }
        })
        .collect()
}

/// The rows as `connected` alone has them, read from no file: what the Sources
/// panel opens on until [`build_rows`], whose reads (a `diagnose` can run a
/// CLI) run off its loop, lands.
pub(crate) fn placeholder_rows(connected: &HashSet<String>) -> Vec<ConnectionRow> {
    build_rows_from(
        registry::REGISTRY
            .iter()
            .map(|d| RowInput {
                source: d,
                target: by_source(d.name),
                facts: None,
                connected: connected.contains(d.name),
                health: None,
            })
            .collect(),
    )
}

/// Performs FS reads AND, for connected rows, the health rollup
/// (`doctor::diagnose`). `log` is the warn-floor log text.
pub(crate) fn build_rows(connected: &HashSet<String>, log: &str) -> Vec<ConnectionRow> {
    let inputs = pixtuoid_core::source::registry::REGISTRY
        .iter()
        .map(|d| {
            // Join on the SOURCE id via `core_source`, NOT `by_name`: Claude's
            // target is "claude" but its source is "claude-code".
            let target = by_source(d.name);
            let present = cli_present(target);
            let facts = target.map(|t| RowFacts {
                present,
                config_path: (t.default_config_path)().ok(),
            });
            let connected = connected.contains(d.name);
            RowInput {
                source: d,
                target,
                facts,
                connected,
                health: connected
                    .then(|| row_health(&crate::doctor::diagnose(d.name, log, None)))
                    .flatten(),
            }
        })
        .collect();
    build_rows_from(inputs)
}

/// The wire `connected` is deliberately PRESENT-AND-BOUND (`state == Connected`),
/// NOT [`ConnState::NoCli`]'s own `connected`, which stays `true` for a
/// connected-but-absent source. Changing it is a `--json`
/// contract change needing `gen-contract`.
fn status_from_row(r: &ConnectionRow) -> SourceStatus {
    SourceStatus {
        id: r.source_id.to_string(),
        display_name: r.display_name.to_string(),
        connected: matches!(r.state, ConnState::Connected),
        cli_present: !matches!(r.state, ConnState::NoCli { .. }),
        health: r.health_line(&connect_command(&[r.source_id])),
    }
}

/// Whether `source_id`'s own transport is among `deaths`.
pub(crate) fn died(source_id: &str, deaths: &[SourceDeath]) -> bool {
    deaths.iter().any(|death| death.source == source_id)
}

/// What a paired device learns of `row`, not [`SourceStatus`], which can't tell
/// a connected absent CLI from a disconnected one. No `..`: a field added to
/// [`ConnectionRow`] must be ruled in or out here.
#[cfg(feature = "serve")]
fn device_row(row: &ConnectionRow, deaths: &[SourceDeath], drifted: &[&str]) -> SourceRow {
    let ConnectionRow {
        source_id,
        label_prefix,
        display_name,
        state,
        config_path: _,
        target: _,
        health,
    } = row;
    let state = match *state {
        ConnState::Connected => SourceState::Connected,
        ConnState::Disconnected => SourceState::Disconnected,
        ConnState::NoCli { connected } => SourceState::NoCli { connected },
    };
    let attention = health.is_some() || died(source_id, deaths) || drifted.contains(label_prefix);
    SourceRow::new(source_id, display_name, state, attention)
}

/// [`device_row`] for every source: its `attention` is a connected source's
/// broken install, or a decoder that drifted or a watcher that died in this
/// server's run, of which `drift` and `deaths` keep the record. `serve` keeps
/// no run log, so `build_rows` reads none.
#[cfg(feature = "serve")]
pub(crate) fn device_rows(
    connected: &HashSet<String>,
    deaths: &[SourceDeath],
    drift: &crate::doctor::DriftSeen,
) -> Vec<SourceRow> {
    const NO_LOG: &str = "";
    let drifted = drift.prefixes();
    build_rows(connected, NO_LOG)
        .iter()
        .map(|row| device_row(row, deaths, &drifted))
        .collect()
}

pub(crate) fn status(cfg: &Path, log: &str) -> Vec<SourceStatus> {
    let connected = connected(&config::load(cfg, &mut Vec::new()));
    build_rows(&connected, log)
        .iter()
        .map(status_from_row)
        .collect()
}

/// Which agent CLIs are installed on this machine (target-bearing + probed
/// present) — the "offer to connect these" set for first-run onboarding.
pub(crate) fn detect_sources() -> Vec<&'static registry::SourceDescriptor> {
    registry::REGISTRY
        .iter()
        .filter(|d| by_source(d.name).is_some_and(|t| (t.presence_probe)()))
        .collect()
}

/// [`detect_sources`]'s ids.
pub(crate) fn detect() -> Vec<&'static str> {
    detect_sources().into_iter().map(|d| d.name).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::target::RESTART_STEP;
    use std::collections::HashSet;

    /// A Sources row shows its source's worst diagnostic: an install that can't
    /// fire hooks outranks decode drift, and a soft note shows nothing.
    #[test]
    fn row_health_shows_the_worst_diagnostic() {
        use crate::doctor::{LogScanResult, SourceDiagnostics};
        use crate::install::verify::SchemaVerifyResult;
        let health = |install, drift| row_health(&SourceDiagnostics { install, drift });
        let sound = || Some(SchemaVerifyResult::default());
        let drifted = |missing_field| LogScanResult {
            missing_field,
            ..Default::default()
        };
        let broken = Some(SchemaVerifyResult {
            issues: vec!["shim binary missing: /x".into()],
            ..Default::default()
        });
        assert_eq!(
            health(broken, drifted(2)),
            Some(Health::Broken {
                summary: "install broken: shim binary missing: /x".into(),
                repair: Repair::Reconnect
            }),
            "install-broken must win"
        );
        let refused = Some(SchemaVerifyResult {
            issues: vec!["shim binary missing: /x".into()],
            by_hand: vec!["config.toml no longer parses as TOML; fix it by hand".into()],
            ..Default::default()
        });
        assert_eq!(
            health(refused, LogScanResult::default()),
            Some(Health::Broken {
                summary: "install broken: shim binary missing: /x; config.toml no longer \
                          parses as TOML; fix it by hand"
                    .into(),
                repair: Repair::ByHand
            }),
            "a by-hand fix comes before any connect"
        );
        let by_hand = Some(SchemaVerifyResult {
            by_hand: vec!["config unreadable: /x (denied); fix it by hand".into()],
            ..Default::default()
        });
        assert_eq!(
            health(by_hand, LogScanResult::default()),
            Some(Health::Broken {
                summary: "install broken: config unreadable: /x (denied); fix it by hand".into(),
                repair: Repair::ByHand
            })
        );
        assert_eq!(health(sound(), drifted(3)), Some(Health::Drift(3)));
        let noted = Some(SchemaVerifyResult {
            notes: vec!["pixtuoid-hook not on PATH".into()],
            ..Default::default()
        });
        for (install, why) in [
            (sound(), "healthy"),
            (noted, "a soft note"),
            (None, "unchecked"),
        ] {
            assert_eq!(health(install, LogScanResult::default()), None, "{why}");
        }
    }

    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    static REFRESHES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static STALE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static STALE_ERRS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// A host that runs a copy, with the enabled and stale states the test sets.
    static COPYING_HOST: HostRegistration = HostRegistration {
        cli: crate::install::target::CLAUDE.host().unwrap().cli,
        register: |_| Ok(()),
        unregister: |_| Ok(crate::install::target::Unregistered::Absent),
        is_registered: || Ok(ENABLED.load(std::sync::atomic::Ordering::SeqCst)),
        home: || Ok(std::env::temp_dir()),
        refresh: Refresh::Recopy(PluginCopy {
            stale: |_| {
                use std::sync::atomic::Ordering::SeqCst;
                if STALE_ERRS.load(SeqCst) {
                    anyhow::bail!("the copy could not be read");
                }
                Ok(STALE.load(SeqCst))
            },
            recopy: || {
                REFRESHES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
        }),
        shim_hooks: None,
    };

    /// Each launch re-copies a stale copy of files that give back their shim, so a
    /// re-copy that failed, or waited for the user to re-enable the plugin, lands later.
    #[test]
    fn a_launch_re_copies_a_stale_copy_only_while_enabled() {
        use std::sync::atomic::Ordering::SeqCst;
        let t = Target {
            pickup: Pickup::Plugin(&COPYING_HOST),
            ..crate::install::target::CLAUDE
        };
        let copy = COPYING_HOST.copy().unwrap();
        REFRESHES.store(0, SeqCst);
        for (enabled, stale, recopied) in [
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            ENABLED.store(enabled, SeqCst);
            STALE.store(stale, SeqCst);
            assert_eq!(
                recopy(&COPYING_HOST, copy, &t).unwrap(),
                recopied,
                "enabled {enabled}, stale {stale}"
            );
        }
        assert_eq!(REFRESHES.load(SeqCst), 1);
    }

    static COPYING: Target = Target {
        pickup: Pickup::Plugin(&COPYING_HOST),
        ..crate::install::target::CLAUDE
    };

    /// A host that runs a copy is announced only when a launch re-copied it: a
    /// rewrite of a disabled plugin's files, or a re-copy that failed, has nothing
    /// new for the CLI to load.
    #[test]
    fn a_launch_announces_a_copying_host_only_when_it_re_copied() {
        use std::sync::atomic::Ordering::SeqCst;
        let connected = set(&["claude-code"]);
        let rewrote = || {
            Ok(Some(install::Converged {
                rewritten: vec![(PathBuf::from("/x/hooks.json"), String::new())],
                failed: Vec::new(),
            }))
        };
        for (enabled, stale, errs, announced) in [
            (false, true, false, false),
            (true, true, false, true),
            (true, false, false, false),
            (true, true, true, false),
        ] {
            ENABLED.store(enabled, SeqCst);
            STALE.store(stale, SeqCst);
            STALE_ERRS.store(errs, SeqCst);
            let refreshed =
                converge_owned_with(&[&COPYING], &connected, |_| Ok(false), |_| rewrote());
            assert_eq!(
                !refreshed.is_empty(),
                announced,
                "enabled {enabled}, stale {stale}, errs {errs}"
            );
        }
    }

    static RELOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static RELOAD_FAILS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static PENDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// A host that loads the files in place and keeps what it loaded until told.
    static RELOADING_HOST: HostRegistration = HostRegistration {
        cli: crate::install::target::HERMES.host().unwrap().cli,
        register: |_| Ok(()),
        unregister: |_| Ok(crate::install::target::Unregistered::Absent),
        is_registered: || Ok(ENABLED.load(std::sync::atomic::Ordering::SeqCst)),
        home: || Ok(std::env::temp_dir()),
        refresh: Refresh::Reload(PluginReload {
            pending: || Ok(PENDING.load(std::sync::atomic::Ordering::SeqCst)),
            reload: || {
                use std::sync::atomic::Ordering::SeqCst;
                if RELOAD_FAILS.load(SeqCst) {
                    anyhow::bail!("no gateway answered");
                }
                RELOADS.fetch_add(1, SeqCst);
                Ok(())
            },
        }),
        shim_hooks: None,
    };

    static RELOADING: Target = Target {
        pickup: Pickup::Plugin(&RELOADING_HOST),
        ..crate::install::target::HERMES
    };

    /// A restart of the CLI would reattach to the process that still holds the old
    /// plugin, so a launch loads the rewrite itself, and announces only a rewrite
    /// it could not load.
    #[test]
    fn a_launch_reloads_a_rewritten_plugin_where_the_cli_can_be_told() {
        use std::sync::atomic::Ordering::SeqCst;
        let connected = set(&["hermes"]);
        let dir = tempfile::TempDir::new().unwrap();
        let plugin = dir.path().join("__init__.py");
        for (enabled, pending, fails, rewrote, reloads, announced) in [
            (true, false, false, true, 1, false),
            (true, false, true, true, 0, true),
            (false, false, false, true, 0, false),
            (true, false, false, false, 0, false),
            (false, true, false, false, 1, false),
            (false, true, true, false, 0, false),
        ] {
            ENABLED.store(enabled, SeqCst);
            PENDING.store(pending, SeqCst);
            RELOAD_FAILS.store(fails, SeqCst);
            RELOADS.store(0, SeqCst);
            let refreshed = converge_owned_with(
                &[&RELOADING],
                &connected,
                |_| Ok(false),
                |_| {
                    Ok(Some(install::Converged {
                        rewritten: if rewrote {
                            vec![(plugin.clone(), "old".to_owned())]
                        } else {
                            Vec::new()
                        },
                        failed: Vec::new(),
                    }))
                },
            );
            let case =
                format!("enabled {enabled}, pending {pending}, fails {fails}, rewrote {rewrote}");
            assert_eq!(RELOADS.load(SeqCst), reloads, "{case}");
            assert_eq!(!refreshed.is_empty(), announced, "{case}");
        }
    }

    /// A failed reload leaves the CLI on the old plugin, and the rewrite on disk
    /// would hide that from every later launch.
    #[test]
    fn a_failed_reload_puts_the_old_plugin_back_so_the_next_launch_retries() {
        use std::sync::atomic::Ordering::SeqCst;
        let dir = tempfile::TempDir::new().unwrap();
        let plugin = dir.path().join("__init__.py");
        std::fs::write(&plugin, "old").unwrap();
        // Converges the plugin to this build's "new".
        let converge = |_: &'static Target| -> Result<Option<install::Converged>> {
            let prior = std::fs::read_to_string(&plugin)?;
            if prior == "new" {
                return Ok(Some(install::Converged::default()));
            }
            std::fs::write(&plugin, "new")?;
            Ok(Some(install::Converged {
                rewritten: vec![(plugin.clone(), prior)],
                failed: Vec::new(),
            }))
        };
        let connected = set(&["hermes"]);
        let launch = || converge_owned_with(&[&RELOADING], &connected, |_| Ok(false), converge);
        ENABLED.store(true, SeqCst);
        RELOADS.store(0, SeqCst);
        RELOAD_FAILS.store(true, SeqCst);
        assert_eq!(launch().len(), 1, "a failed reload is announced");
        assert_eq!(std::fs::read_to_string(&plugin).unwrap(), "old");
        RELOAD_FAILS.store(false, SeqCst);
        assert!(launch().is_empty());
        assert_eq!(RELOADS.load(SeqCst), 1, "the next launch reloads");
        assert_eq!(std::fs::read_to_string(&plugin).unwrap(), "new");
    }

    #[test]
    fn converge_owned_reaches_only_connected_targets_and_survives_a_failure() {
        // TARGETS order: claude fails first, so a stop-at-first-error loop would never
        // reach opencode; omp only fails files, so it rewrote nothing to announce;
        // opencode reloads its plugin itself, so its rewrite needs no notice.
        let seen = std::cell::RefCell::new(Vec::new());
        let connected = set(&["opencode", "omp", "dsh", "claude-code"]);
        let refreshed = converge_owned_with(
            install::TARGETS,
            &connected,
            |_| Ok(false),
            |t| {
                seen.borrow_mut().push(t.name);
                match t.name {
                    "claude" => Err(anyhow::anyhow!("no home")),
                    "opencode" | "dsh" => Ok(Some(install::Converged {
                        rewritten: vec![(PathBuf::from("/x/pixtuoid.ts"), String::new())],
                        failed: Vec::new(),
                    })),
                    "omp" => Ok(Some(install::Converged {
                        rewritten: Vec::new(),
                        failed: vec![(
                            PathBuf::from("/x/pixtuoid.ts"),
                            anyhow::anyhow!("could not lock"),
                        )],
                    })),
                    _ => Ok(Some(install::Converged::default())),
                }
            },
        );
        assert_eq!(
            refreshed.iter().map(|t| t.name).collect::<Vec<_>>(),
            ["dsh"]
        );
        assert_eq!(seen.into_inner(), ["claude", "opencode", "omp", "dsh"]);
    }

    /// `f` over a Codex install whose owned hooks file is torn in half, a primary
    /// that reads connected and broken, under the fake plugin hosts in the dir it
    /// is handed.
    fn with_a_torn_codex(f: impl FnOnce(&Path)) {
        let t = &crate::install::target::CODEX;
        crate::install::tests::with_fake_hosts(|fake| {
            let config = tempfile::TempDir::new().unwrap();
            let hook = std::env::current_exe().unwrap();
            temp_env::with_vars(
                [
                    ("XDG_CONFIG_HOME", Some(config.path())),
                    // A launch heals OpenCode's retired stub too, whose path this
                    // variable outranks.
                    ("OPENCODE_CONFIG_DIR", None),
                    (install::io::HOOK_OVERRIDE_ENV, Some(hook.as_path())),
                ],
                || {
                    install::install_target(t, None).unwrap();
                    let hooks = (t.default_config_path)().unwrap();
                    let whole = std::fs::read_to_string(&hooks).unwrap();
                    let half = whole.lines().count() / 2;
                    let torn: String = whole
                        .lines()
                        .take(half)
                        .map(|l| l.to_owned() + "\n")
                        .collect();
                    std::fs::write(&hooks, torn).unwrap();
                    f(fake);
                },
            );
        });
    }

    /// A primary that gives back no shim leaves only a reconnect to know what to
    /// bake, so a launch copies none of it over the copy the CLI runs.
    #[test]
    fn a_launch_refreshes_no_copy_of_a_primary_that_gives_back_no_shim() {
        let t = &crate::install::target::CODEX;
        with_a_torn_codex(|fake| {
            let refreshed = converge_owned(&set(&[t.core_source]));
            assert!(
                refreshed.is_empty(),
                "{:?}",
                refreshed.iter().map(|t| t.name).collect::<Vec<_>>()
            );
            let calls = std::fs::read_to_string(fake.join("calls.log")).unwrap();
            assert_eq!(calls.matches("codex plugin add").count(), 1, "{calls}");
        });
    }

    /// `sources set` of a source that reads connected but whose install is broken
    /// reconnects it, which repairs it.
    #[test]
    fn reconcile_reconnects_a_wanted_source_whose_install_is_broken() {
        let codex = crate::install::target::CODEX.core_source;
        let broken = || crate::doctor::diagnose(codex, "", None).is_broken();
        with_a_torn_codex(|_| {
            assert!(broken(), "the torn install is broken");
            let dir = tempfile::tempdir().unwrap();
            let cfg = dir.path().join("config.toml");
            let wanted = set(&[codex]);
            let outcomes: std::collections::HashMap<_, _> = reconcile_from(&cfg, &wanted, &wanted)
                .into_iter()
                .map(|(id, done)| (id, done.unwrap().outcome()))
                .collect();
            assert_eq!(outcomes[codex], WireOutcome::Connected);
            assert!(!broken(), "the reconnect repaired it");
        });
    }

    /// A connect can't repair what the user must fix by hand, so `sources set` and a
    /// device run none and fail the change, `sources set` saying what to fix.
    #[test]
    fn a_by_hand_break_fails_a_wanted_change_without_a_connect() {
        let t = &crate::install::target::CODEWHALE;
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let cfg = dir.path().join("pixtuoid.toml");
        let hook = std::env::current_exe().unwrap();
        temp_env::with_vars(
            [
                ("CODEWHALE_CONFIG_PATH", Some(config.as_path())),
                (install::io::HOOK_OVERRIDE_ENV, Some(hook.as_path())),
            ],
            || {
                install::install_target(t, None).unwrap();
                let off = std::fs::read_to_string(&config)
                    .unwrap()
                    .replace("enabled = true", "enabled = false");
                std::fs::write(&config, &off).unwrap();
                let summary = crate::doctor::diagnose(t.core_source, "", None)
                    .broken_summary()
                    .unwrap();

                let wanted = set(&[t.core_source]);
                let set_to: std::collections::HashMap<_, _> =
                    reconcile_from(&cfg, &wanted, &wanted).into_iter().collect();
                let e = set_to[t.core_source].as_ref().unwrap_err();
                assert_eq!(e.to_string(), summary);
                #[cfg(feature = "serve")]
                {
                    let live = ConnectedSources::new(wanted.clone());
                    let made = change_from(&cfg, &live, t.core_source, true, || true);
                    assert_eq!(made.outcome(), WireOutcome::Failed);
                    // A refused change, so the device is sent to the verdict
                    // and not to a connect that would report success.
                    let line = made.changed().line(t.display_name());
                    assert!(line.contains("`pixtuoid doctor`"), "{line}");
                }
                assert_eq!(std::fs::read_to_string(&config).unwrap(), off);
            },
        );
    }

    /// A device that wants connected a source whose install is broken reconnects
    /// it, and once repaired, a retry changes nothing more.
    #[cfg(feature = "serve")]
    #[test]
    fn a_device_reconnects_a_source_whose_install_is_broken() {
        let codex = crate::install::target::CODEX.core_source;
        with_a_torn_codex(|_| {
            let dir = tempfile::tempdir().unwrap();
            let cfg = dir.path().join("config.toml");
            let live = ConnectedSources::new(set(&[codex]));
            let repaired = device_change(&cfg, &live, "dev", codex, true).unwrap();
            assert_eq!(repaired.outcome(), Outcome::Connected);
            assert!(!crate::doctor::diagnose(codex, "", None).is_broken());
            let again = device_change(&cfg, &live, "dev", codex, true).unwrap();
            assert_eq!(again.outcome(), Outcome::NoOp);
        });
    }

    /// A host whose next start loads the rewritten plugin is told to restart.
    #[test]
    fn a_launch_announces_a_host_that_loads_its_plugin_at_next_start() {
        let refreshed = converge_owned_with(
            &[&crate::install::target::CLAUDE],
            &set(&["claude-code"]),
            |_| Ok(false),
            |_| {
                Ok(Some(install::Converged {
                    rewritten: vec![(PathBuf::from("/x/hooks.json"), String::new())],
                    failed: Vec::new(),
                }))
            },
        );
        let [claude] = refreshed.as_slice() else {
            panic!("{:?}", refreshed.iter().map(|t| t.name).collect::<Vec<_>>());
        };
        let notice = refreshed_notice_over(claude, "", "reconnect it");
        assert!(notice.ends_with(RESTART_STEP), "{notice}");
    }

    /// The heal's whole population is the disconnected: a stub is what a
    /// disconnect left.
    #[test]
    fn a_launch_heals_every_target_connected_or_not() {
        let healed = std::cell::RefCell::new(Vec::new());
        let refreshed = converge_owned_with(
            install::TARGETS,
            &HashSet::new(),
            |t| {
                healed.borrow_mut().push(t.name);
                Ok(false)
            },
            |_| panic!("nothing is connected, so nothing converges"),
        );
        assert!(refreshed.is_empty());
        assert_eq!(
            healed.into_inner(),
            install::TARGETS.iter().map(|t| t.name).collect::<Vec<_>>()
        );
    }

    /// A launch replaces OpenClaw's plugin files and leaves its config, so a gateway that
    /// applied the config needs the reload that re-reads a plugin it has.
    #[test]
    fn a_refreshed_notice_names_the_step_that_loads_the_plugin() {
        const RECONNECT: &str = "reconnect it";
        let notice = |id| refreshed_notice_over(by_source(id).unwrap(), "{}", RECONNECT);
        let openclaw = notice("openclaw");
        let reload = format!(
            "openclaw plugins reload {}",
            crate::install::openclaw::PLUGIN_ID
        );
        assert!(
            openclaw.contains("OpenClaw") && openclaw.contains(&reload),
            "{openclaw}"
        );
        let hermes = notice("hermes");
        assert!(
            hermes.contains("Hermes Agent") && hermes.ends_with(&format!("{RECONNECT} to load it")),
            "{hermes}"
        );
        let claude = notice("claude-code");
        assert!(
            claude.contains("Claude Code") && claude.ends_with(RESTART_STEP),
            "{claude}"
        );
    }

    /// An OpenClaw config whose gateway applies no change until restarted.
    const RELOAD_OFF: &str = r#"{"gateway":{"reload":{"mode":"off"}}}"#;

    #[test]
    fn a_refreshed_notice_reads_the_primary_the_launch_left() {
        let state = tempfile::tempdir().expect("tempdir");
        temp_env::with_vars(
            [
                ("OPENCLAW_STATE_DIR", Some(state.path())),
                ("OPENCLAW_CONFIG_PATH", None),
            ],
            || {
                let openclaw = &crate::install::target::OPENCLAW;
                let config = (openclaw.default_config_path)().expect("a state dir");
                std::fs::write(&config, RELOAD_OFF).expect("write the config");
                let notice = refreshed_notice(openclaw, "reconnect it");
                assert!(notice.contains("openclaw gateway restart"), "{notice}");
            },
        );
    }

    #[test]
    fn only_codex_dsh_and_openclaw_name_a_step_of_their_own() {
        let step = |id| by_source(id).and_then(Target::step);
        let dsh = step("dsh").expect("dsh needs a restart step");
        assert!(
            dsh.contains("restart") && dsh.contains("web") && dsh.contains("first connect"),
            "web hot-reloads the patch a first connect writes, never the plugin file — got {dsh:?}"
        );

        let codex = step("codex").expect("codex needs a trust step");
        assert!(
            codex.contains("Hooks need review"),
            "untrusted hooks never run, so the step names Codex's own prompt — got {codex:?}"
        );
        for t in install::TARGETS {
            let Some(own) = t.own_step.and_then(crate::install::target::OwnStep::always) else {
                continue;
            };
            let own = own.to_lowercase();
            for name in [t.name, t.display_name()] {
                assert!(
                    !own.contains(&name.to_lowercase()),
                    "{}'s own step contains {name:?}, ignoring case — got {own:?}",
                    t.name
                );
            }
        }

        // OpenClaw's reads the config a connect wrote, which
        // `an_openclaw_connect_names_the_restart_only_when_its_gateway_never_reloads` pins.
        for id in pixtuoid_core::source::registry::registered_source_names() {
            if id == "codex" || id == "dsh" || id == "openclaw" {
                continue;
            }
            assert!(
                by_source(id).and_then(|t| t.own_step).is_none(),
                "{id} names a step of its own (`own_step`) — if that is intended, \
                 assert it here"
            );
        }
        assert!(step("not-a-source").is_none());
    }

    /// A device cuts the text it reads, so a step longer than that cap loses its
    /// end there.
    #[cfg(feature = "serve")]
    #[test]
    fn every_targets_step_reaches_a_device_whole() {
        use pixtuoid_core::remote::Answer;
        let replaced = PluginWrite {
            written: true,
            replaced: true,
        };
        let mut cut = Vec::new();
        for t in install::TARGETS {
            // OpenClaw words one step per config, the others one for any.
            for primary in ["{}", RELOAD_OFF] {
                let Some(step) = t.step_after(primary, false, replaced) else {
                    continue;
                };
                let report = InstallReport {
                    outcome: InstallOutcome::Installed,
                    path_warning: false,
                    step: Some(step),
                };
                let made = connected_change(t.core_source, ConnectOutcome::Installed(report));
                let line = serde_json::to_string(&Answer::Changed(made.into_changed())).unwrap();
                let Some(Answer::Changed(read)) = Answer::from_line(line.as_bytes()) else {
                    panic!("a change's answer: {line}");
                };
                if read.notes() != [step] {
                    cut.push((t.name, read.notes()));
                }
            }
        }
        assert!(cut.is_empty(), "{cut:#?}");
    }

    #[test]
    fn status_from_row_connected_is_present_and_bound_not_persisted_intent() {
        let row = |state| ConnectionRow {
            source_id: "claude-code",
            label_prefix: "cc",
            display_name: "Claude Code",
            state,
            config_path: None,
            target: None,
            health: None,
        };
        let connected = status_from_row(&row(ConnState::Connected));
        assert!(connected.connected, "Connected → wire connected:true");
        assert!(connected.cli_present, "Connected → present");

        let nocli_intent_on = status_from_row(&row(ConnState::NoCli { connected: true }));
        assert!(
            !nocli_intent_on.connected,
            "NoCli persisted-intent true must NOT leak as wire connected (present-and-bound is false)"
        );
        assert!(!nocli_intent_on.cli_present, "an absent CLI is not present");
    }

    /// What each surface prescribes, by the one decision.
    #[test]
    fn a_health_prescribes_by_its_repair_and_its_row_state() {
        let broken = |repair| Health::Broken {
            summary: "install broken: x".into(),
            repair,
        };
        let absent = ConnState::NoCli { connected: true };
        for (health, state, remedy) in [
            (
                broken(Repair::Reconnect),
                ConnState::Connected,
                Some(Remedy::Reconnect),
            ),
            (broken(Repair::Reconnect), absent, None),
            (broken(Repair::ByHand), ConnState::Connected, None),
            (Health::Drift(3), ConnState::Connected, Some(Remedy::Doctor)),
        ] {
            assert_eq!(health.remedy(state), remedy, "{health:?} in {state:?}");
        }
    }

    /// A remedy names a command the CLI runs as a connect of those ids.
    #[test]
    fn the_connect_command_parses_as_a_connect_of_its_ids() {
        use clap::Parser;
        let said = connect_command(&["grok", "openclaw"]);
        let argv = said
            .strip_prefix("run `")
            .and_then(|s| s.strip_suffix('`'))
            .expect("one quoted command");
        let cli = crate::cli::Cli::try_parse_from(argv.split(' ')).expect("the CLI parses it");
        assert!(
            matches!(&cli.cmd, Some(crate::cli::Cmd::Connect { sources, .. }) if sources.ids == ["grok", "openclaw"]),
            "{said}"
        );
    }

    /// The `--json` `health` a consumer shows is each health with the remedy that
    /// repairs it.
    #[test]
    fn status_from_row_publishes_each_health_with_its_remedy() {
        let broken = || Health::Broken {
            summary: "install broken: shim binary missing: /x".into(),
            repair: Repair::Reconnect,
        };
        for (state, health, line) in [
            (
                ConnState::Connected,
                Health::Broken {
                    summary: "install broken: x; fix it by hand".into(),
                    repair: Repair::ByHand,
                },
                "\u{26a0} install broken: x; fix it by hand",
            ),
            (
                ConnState::Connected,
                broken(),
                "\u{26a0} install broken: shim binary missing: /x \u{2014} run `pixtuoid connect \
                 codex`",
            ),
            (
                ConnState::NoCli { connected: true },
                broken(),
                "\u{26a0} install broken: shim binary missing: /x",
            ),
            (
                ConnState::Connected,
                Health::Drift(3),
                "\u{26a0} 3 decode drift \u{2014} run `pixtuoid doctor`",
            ),
        ] {
            let row = ConnectionRow {
                source_id: "codex",
                label_prefix: "cx",
                display_name: "Codex CLI",
                state,
                config_path: None,
                target: None,
                health: Some(health),
            };
            assert_eq!(status_from_row(&row).health.as_deref(), Some(line));
        }
    }

    #[cfg(feature = "serve")]
    fn plain_row(state: ConnState) -> ConnectionRow {
        ConnectionRow {
            source_id: "claude-code",
            label_prefix: "cc",
            display_name: "Claude Code",
            state,
            config_path: None,
            target: None,
            health: None,
        }
    }

    #[cfg(feature = "serve")]
    #[test]
    fn a_devices_row_keeps_the_state_a_disconnect_turns_on() {
        for (state, wire) in [
            (ConnState::Connected, SourceState::Connected),
            (ConnState::Disconnected, SourceState::Disconnected),
            (
                ConnState::NoCli { connected: true },
                SourceState::NoCli { connected: true },
            ),
            (
                ConnState::NoCli { connected: false },
                SourceState::NoCli { connected: false },
            ),
        ] {
            let device = device_row(&plain_row(state), &[], &[]);
            assert_eq!(device.state(), wire);
            assert_eq!(device.id(), "claude-code");
            assert_eq!(device.display_name(), "Claude Code");
        }
    }

    #[cfg(feature = "serve")]
    #[test]
    fn a_devices_row_needs_attention_for_a_health_line_a_death_or_drift() {
        let death = [SourceDeath::new("claude-code", "boom")];
        let another_death = [SourceDeath::new("codex", "boom")];
        for (health, deaths, drifted, attention) in [
            (None, &[][..], &[][..], false),
            (
                Some(Health::Broken {
                    summary: "install broken".to_owned(),
                    repair: crate::install::verify::Repair::Reconnect,
                }),
                &[],
                &[],
                true,
            ),
            (None, &death, &[], true),
            (None, &another_death, &[], false),
            (None, &[], &["cc"], true),
            (None, &[], &["cx"], false),
        ] {
            let row = ConnectionRow {
                health,
                ..plain_row(ConnState::Connected)
            };
            let flagged = device_row(&row, deaths, drifted).attention();
            assert_eq!(flagged, attention, "{deaths:?} {drifted:?}");
        }
    }

    /// Nothing is connected, so no row reads the machine for a health line.
    #[cfg(feature = "serve")]
    #[test]
    fn this_runs_drift_and_deaths_mark_only_their_own_sources() {
        use tracing_subscriber::layer::SubscriberExt;
        let drift = crate::doctor::DriftSeen::default();
        tracing::subscriber::with_default(
            tracing_subscriber::registry().with(drift.layer()),
            || pixtuoid_core::source::drift::unknown_event("kimi", "NewHook"),
        );
        let deaths = [SourceDeath::new("codex", "boom")];
        let rows = device_rows(&HashSet::new(), &deaths, &drift);
        let mut marked: Vec<_> = (rows.iter())
            .filter(|row| row.attention())
            .map(SourceRow::id)
            .collect();
        marked.sort_unstable();
        assert_eq!(marked, ["codex", "kimi"]);
    }

    /// `health` can quote another CLI's config, and `config_path` is the user's.
    #[cfg(feature = "serve")]
    #[test]
    fn neither_a_path_nor_a_health_line_reaches_a_device() {
        use pixtuoid_core::remote::Answer;
        const SENTINEL: &str = "/Users/someone/.sentinel/settings.json";
        let row = ConnectionRow {
            config_path: Some(PathBuf::from(SENTINEL)),
            health: Some(Health::Broken {
                summary: format!("install broken: {SENTINEL}"),
                repair: crate::install::verify::Repair::Reconnect,
            }),
            ..plain_row(ConnState::Connected)
        };
        let rows = vec![device_row(&row, &[], &[])];
        let line = serde_json::to_string(&Answer::Sources { rows }).unwrap();
        assert!(line.contains(r#""attention":true"#), "{line}");
        assert!(!line.contains("sentinel"), "{line}");
    }

    /// Both install outcomes read as connected: the flag flip is the real action.
    #[test]
    fn a_connects_report_rides_its_line() {
        use crate::install::{InstallOutcome, InstallReport};
        let line = |outcome, path_warning, step| {
            let report = InstallReport {
                outcome,
                path_warning,
                step,
            };
            connected_change("openclaw", ConnectOutcome::Installed(report))
                .changed()
                .line("OpenClaw")
        };
        let plain = "\u{2713} OpenClaw connected";
        assert_eq!(line(InstallOutcome::Installed, false, None), plain);
        assert_eq!(line(InstallOutcome::AlreadyUpToDate, false, None), plain);
        let noted = line(InstallOutcome::Installed, true, None);
        let hook = crate::install::io::HOOK_BIN;
        assert!(noted.contains(&format!("{hook} not on PATH")), "{noted}");
        let stepped = line(
            InstallOutcome::Installed,
            false,
            Some("restart the gateway"),
        );
        assert_eq!(stepped, format!("{plain} \u{b7} restart the gateway"));
        let flag = connected_change("copilot", ConnectOutcome::FlagOnly)
            .changed()
            .line("Copilot CLI");
        assert_eq!(flag, "\u{2713} Copilot CLI connected");
    }

    #[test]
    fn a_disconnects_report_rides_its_line() {
        use crate::install::{UninstallOutcome, UninstallReport};
        let line = |outcome, plugin_left_registered| {
            let report = UninstallReport {
                outcome,
                plugin_left_registered,
            };
            disconnected_change("codex", DisconnectOutcome::Uninstalled(report))
                .changed()
                .line("Codex")
        };
        let plain = "\u{2713} Codex disconnected";
        assert_eq!(line(UninstallOutcome::Removed, None), plain);
        assert_eq!(line(UninstallOutcome::NothingToRemove, None), plain);
        let codex = crate::install::target::CODEX.host().map(|h| h.cli);
        let stranded = line(UninstallOutcome::Removed, codex);
        assert!(
            stranded.contains("plugin left registered (codex not on PATH)"),
            "the CLI it could not reach, by name: {stranded}"
        );
    }

    #[test]
    fn toggle_intent_covers_the_four_arms() {
        assert_eq!(
            toggle_intent(ConnState::Connected),
            ToggleIntent::Disconnect
        );
        assert_eq!(
            toggle_intent(ConnState::Disconnected),
            ToggleIntent::Connect
        );
        assert_eq!(
            toggle_intent(ConnState::NoCli { connected: true }),
            ToggleIntent::Disconnect
        );
        assert_eq!(
            toggle_intent(ConnState::NoCli { connected: false }),
            ToggleIntent::Hint
        );
    }

    /// A device reads the tokens the `--json` contract publishes.
    #[test]
    fn wire_outcomes_are_a_devices_outcomes() {
        for outcome in [
            WireOutcome::Connected,
            WireOutcome::Disconnected,
            WireOutcome::NoOp,
            WireOutcome::Failed,
        ] {
            let device = serde_json::to_value(Outcome::from(outcome)).unwrap();
            assert_eq!(device, serde_json::json!(outcome.token()));
        }
    }

    #[cfg(feature = "serve")]
    #[test]
    fn a_devices_change_applies_and_the_live_gate_follows() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        let connected = ConnectedSources::default();

        let on = device_change(&cfg, &connected, "dev", "copilot", true).unwrap();
        assert_eq!(on.outcome(), Outcome::Connected);
        assert!(connected.is_connected("copilot"));
        assert!(is_connected(&cfg, "copilot"));

        let again = device_change(&cfg, &connected, "dev", "copilot", true).unwrap();
        assert_eq!(again.outcome(), Outcome::NoOp, "a retry changes nothing");

        let off = device_change(&cfg, &connected, "dev", "copilot", false).unwrap();
        assert_eq!(off.outcome(), Outcome::Disconnected);
        assert!(!connected.is_connected("copilot"));
        assert!(!is_connected(&cfg, "copilot"));

        assert_eq!(
            device_change(&cfg, &connected, "dev", "no-such-cli", true),
            None
        );
    }

    /// The panel's rules and words: no absent CLI connects, and one still
    /// connected can disconnect.
    #[cfg(feature = "serve")]
    #[test]
    fn a_device_cant_connect_a_missing_cli_but_can_disconnect_one() {
        const ABSENT: Target = Target {
            presence_probe: || false,
            ..FAIL_TARGET
        };
        const PRESENT: Target = Target {
            presence_probe: || true,
            ..FAIL_TARGET
        };
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        let connected = ConnectedSources::default();
        // Copilot is flag-only: a fake lends it a probe, never an install.
        let change = |target: &'static Target, on| {
            device_change_with(&cfg, &connected, "dev", "copilot", on, |_| Some(target)).unwrap()
        };

        let refused = change(&ABSENT, true);
        assert_eq!(refused.outcome(), Outcome::NoOp);
        let line = refused.line("Copilot CLI");
        assert_eq!(line, "Copilot CLI not detected on this machine");
        assert!(!cfg.exists(), "nothing was written");
        assert!(!connected.is_connected("copilot"));

        assert_eq!(change(&PRESENT, true).outcome(), Outcome::Connected);
        assert!(is_connected(&cfg, "copilot"));

        let refused = change(&ABSENT, true);
        assert_eq!(refused.line("Copilot CLI"), line, "connected, as the panel");
        assert!(connected.is_connected("copilot"));

        assert_eq!(change(&ABSENT, false).outcome(), Outcome::Disconnected);
        assert!(!is_connected(&cfg, "copilot"));
    }

    /// A failure's reason can quote a path or another CLI's config, so the line
    /// names the command that reproduces it instead.
    #[cfg(feature = "serve")]
    #[test]
    fn a_failed_changes_reason_never_reaches_the_wire() {
        use pixtuoid_core::remote::Answer;
        let dir = tempfile::tempdir().unwrap();
        // A config that isn't TOML refuses the write, naming its path.
        let cfg = dir.path().join("sentinel-dir").join("config.toml");
        std::fs::create_dir_all(cfg.parent().unwrap()).unwrap();
        std::fs::write(&cfg, "not = [valid").unwrap();
        let connected = ConnectedSources::default();
        let reason = connect_source(&cfg, &connected, "copilot").unwrap_err();
        assert!(format!("{reason:#}").contains("sentinel"), "{reason:#}");

        let failed = device_change(&cfg, &connected, "dev", "copilot", true).unwrap();
        assert_eq!(failed.outcome(), Outcome::Failed);
        let said = failed.line("Copilot CLI");
        assert!(said.contains("`pixtuoid connect copilot`"), "{said}");
        let line = serde_json::to_string(&Answer::Changed(failed)).unwrap();
        assert!(!line.contains("sentinel"), "{line}");
    }

    /// On every path a change takes, its token is the answer's outcome.
    #[cfg(feature = "serve")]
    #[test]
    fn a_devices_change_is_audited_field_by_field() {
        const ABSENT: Target = Target {
            presence_probe: || false,
            ..FAIL_TARGET
        };
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        // A config that isn't TOML refuses the write.
        let broken = dir.path().join("broken.toml");
        std::fs::write(&broken, "not = [valid").unwrap();
        let connected = ConnectedSources::default();
        let asks = [
            (&cfg, "copilot", true, Some(&ABSENT)),
            (&cfg, "copilot", true, None),
            (&cfg, "copilot", true, None),
            (&cfg, "copilot", false, None),
            (&broken, "copilot", true, None),
            (&cfg, "no-such-cli", false, None),
        ];
        let mut answers = Vec::new();
        let out = crate::test_capture::capture(|| {
            for (cfg, source, on, target) in asks {
                let target_of = |sid: &str| target.or_else(|| by_source(sid));
                let answer = device_change_with(cfg, &connected, "a1b2c3d4", source, on, target_of);
                answers.push(answer);
            }
        });
        let outcomes: Vec<_> = answers.iter().flatten().map(Changed::outcome).collect();
        use Outcome::{Connected, Disconnected, Failed, NoOp};
        assert_eq!(outcomes, [NoOp, Connected, NoOp, Disconnected, Failed]);

        let lines: Vec<&str> = out
            .lines()
            .filter(|line| line.contains("a device changed a source"))
            .collect();
        assert_eq!(lines.len(), asks.len(), "{out}");
        for ((line, (_, source, on, _)), answer) in lines.iter().zip(asks).zip(&answers) {
            let token = answer
                .as_ref()
                .map_or(serde_json::json!("unsupported"), |c| {
                    serde_json::to_value(c.outcome()).unwrap()
                });
            let token = token.as_str().unwrap();
            for field in [
                "device=\"a1b2c3d4\"".to_owned(),
                format!("source=\"{source}\""),
                format!("on={on}"),
                format!("outcome={token}"),
            ] {
                assert!(line.contains(&field), "{field} not in {line}");
            }
        }
    }

    #[test]
    fn registered_id_accepts_known_rejects_unknown() {
        assert_eq!(registered_id("antigravity").unwrap(), "antigravity");
        let err = registered_id("not-a-source").unwrap_err().to_string();
        assert!(err.contains("unknown source 'not-a-source'"), "{err}");
        assert!(err.contains("antigravity"), "lists known sources: {err}");
    }

    fn flags(pairs: &[(&str, bool)]) -> config::AppConfig {
        config::AppConfig {
            sources: pairs.iter().map(|&(k, v)| (k.to_string(), v)).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_hook_source_is_connected_by_its_hooks_and_never_by_its_flag() {
        let app = flags(&[
            ("antigravity", true),
            ("claude-code", true),
            ("codex", false),
        ]);
        let hooked = |sid: &str| match sid {
            "codex" => Some(true),
            "copilot" => None,
            _ => Some(false),
        };
        assert_eq!(connected_with(&app, hooked), set(&["codex"]));
        let every: HashSet<String> = registry::registered_source_names()
            .map(String::from)
            .collect();
        assert_eq!(
            connected_with(&app, |_| Some(true)),
            every,
            "every registered source, only those"
        );
    }

    #[test]
    fn first_run_is_nothing_connected_over_a_config_that_loaded() {
        assert!(is_first_run(&HashSet::new(), false));
        assert!(!is_first_run(&set(&["codex"]), false));
        assert!(
            !is_first_run(&HashSet::new(), true),
            "a degraded config was configured"
        );
    }

    #[test]
    fn a_flag_only_source_is_connected_by_its_flag() {
        let hooked = |sid: &str| (sid != "copilot").then_some(false);
        assert_eq!(
            connected_with(&flags(&[("copilot", true)]), hooked),
            set(&["copilot"])
        );
        assert!(connected_with(&flags(&[("copilot", false)]), hooked).is_empty());
    }

    #[test]
    fn a_change_rewrites_sources_as_exactly_the_flag_only_sources_that_are_on() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(
            &cfg,
            "theme = \"x\"\n[sources]\nantigravity = true\nclaude-code = true\ncodex = false\n",
        )
        .unwrap();
        connect(&cfg, "copilot").unwrap();
        let app = config::load(&cfg, &mut Vec::new());
        assert_eq!(app.sources, flags(&[("copilot", true)]).sources);
        assert_eq!(
            app.theme.as_deref(),
            Some("x"),
            "only [sources] is rewritten"
        );

        disconnect(&cfg, "copilot").unwrap();
        let raw = std::fs::read_to_string(&cfg).unwrap();
        assert!(
            !raw.contains("[sources]"),
            "an all-off table is dropped: {raw}"
        );
    }

    #[test]
    fn a_failed_install_leaves_no_flag_behind() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        // A registered hook-bearing id, so a flag written for it would persist.
        std::fs::write(&cfg, "[sources]\ncodex = true\n").unwrap();
        let err = connect_target(&cfg, "codex", Some(&FAIL_TARGET)).unwrap_err();
        assert!(err.to_string().contains("forced install failure"), "{err}");
        let app = config::load(&cfg, &mut Vec::new());
        assert!(app.sources.is_empty(), "{:?}", app.sources);
    }

    #[test]
    fn a_failed_hook_removal_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        assert!(disconnect_target(&cfg, "rollbacktest", Some(&FAIL_TARGET)).is_err());
    }

    #[test]
    fn a_change_over_a_malformed_config_touches_no_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        std::fs::write(&cfg, "not = [valid").unwrap();
        // FAIL_TARGET's install and uninstall would name themselves; the table
        // write must stop either first.
        let err = connect_target(&cfg, "rollbacktest", Some(&FAIL_TARGET)).unwrap_err();
        assert!(!err.to_string().contains("forced install failure"), "{err}");
        let err = disconnect_target(&cfg, "rollbacktest", Some(&FAIL_TARGET)).unwrap_err();
        assert!(!err.to_string().contains("forced install failure"), "{err}");
    }

    #[test]
    fn connect_each_connects_only_the_ids_it_is_given() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        let outcomes: Vec<_> = connect_each(&cfg, &["copilot"])
            .into_iter()
            .map(|(id, done)| (id, done.unwrap().outcome()))
            .collect();
        assert_eq!(outcomes, [("copilot", WireOutcome::Connected)]);
        let app = config::load(&cfg, &mut Vec::new());
        assert_eq!(app.sources, flags(&[("copilot", true)]).sources);
    }

    #[test]
    fn connect_then_disconnect_a_no_target_source_persists_the_flag() {
        // Copilot has no install target → a pure flag flip, so this touches no
        // real agent config and mutates no env.
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");

        assert_eq!(
            connect(&cfg, "copilot").unwrap(),
            Made::new("copilot", true, WireOutcome::Connected, false, None, None)
        );
        let app = config::load(&cfg, &mut Vec::new());
        assert_eq!(
            app.sources.get("copilot"),
            Some(&true),
            "flag persisted true"
        );

        assert_eq!(
            disconnect(&cfg, "copilot").unwrap(),
            Made::new(
                "copilot",
                false,
                WireOutcome::Disconnected,
                false,
                None,
                None
            )
        );
        let app = config::load(&cfg, &mut Vec::new());
        assert_eq!(app.sources.get("copilot"), None, "an off flag is not kept");
    }

    // Its `default_config_path` errs, so `install_target` bails before any FS —
    // a deterministic, cross-platform install failure.
    const FAIL_TARGET: Target = Target {
        name: "rollbacktest",
        core_source: "rollbacktest",
        default_config_path: || Err(anyhow::anyhow!("forced install failure")),
        hook_command: |_, _| Ok(String::new()),
        primary: crate::install::target::Primary::Config {
            merge_install: |c, _| {
                Ok(crate::install::target::MergeOutcome {
                    content: c.to_string(),
                    changed: false,
                })
            },
            merge_uninstall: |c| {
                Ok(crate::install::target::MergeOutcome {
                    content: c.to_string(),
                    changed: false,
                })
            },
            verify_schema: |_| crate::install::verify::SchemaParse::broken("test fake"),
            beside: None,
            no_owned_route: "",
        },
        binary_strategy: crate::install::target::BinaryStrategy::EmbedAbsolute,
        presence_probe: || false,
        own_step: None,
        pickup: Pickup::NextStart,
        registers: Vec::new,
    };

    #[test]
    fn connect_rejects_an_unknown_source_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        assert!(connect(&cfg, "bogus").is_err());
        assert!(
            !cfg.exists(),
            "a rejected id must not create/write the config"
        );
    }

    #[test]
    fn plan_reconcile_is_declarative_and_idempotent() {
        let current = set(&["claude-code", "codex"]);
        let desired = set(&["claude-code", "kimi"]);
        let sound = |_: &str| None;
        let plan: std::collections::HashMap<_, _> = plan_reconcile(&current, &desired, sound)
            .into_iter()
            .collect();
        assert_eq!(plan["codex"], Action::Disconnect, "in current, not desired");
        assert_eq!(plan["kimi"], Action::Connect, "in desired, not current");
        assert_eq!(plan["claude-code"], Action::NoOp, "in both");
        assert_eq!(plan["antigravity"], Action::NoOp);

        let steady = plan_reconcile(&desired, &desired, sound);
        assert!(
            steady.iter().all(|(_, a)| *a == Action::NoOp),
            "matching state ⇒ no changes"
        );
    }

    /// A broken install decides only a source wanted and connected, so that is
    /// the only one whose install is read.
    #[test]
    fn plan_reconcile_reconnects_only_a_wanted_broken_source() {
        let current = set(&["claude-code", "codex"]);
        let desired = set(&["claude-code", "kimi"]);
        let asked = std::cell::RefCell::new(Vec::new());
        let broken = |sid: &str| {
            asked.borrow_mut().push(sid.to_owned());
            Some(SchemaVerifyResult {
                issues: vec!["shim binary missing".into()],
                ..Default::default()
            })
        };
        let plan: std::collections::HashMap<_, _> = plan_reconcile(&current, &desired, broken)
            .into_iter()
            .collect();
        assert_eq!(plan["claude-code"], Action::Connect, "wanted and broken");
        assert_eq!(plan["codex"], Action::Disconnect, "broken, not wanted");
        assert_eq!(plan["kimi"], Action::Connect);
        assert_eq!(plan["antigravity"], Action::NoOp);
        assert_eq!(asked.into_inner(), ["claude-code"]);
    }

    #[test]
    fn wire_outcome_tokens_are_stable_and_round_trip() {
        for (outcome, token) in [
            (WireOutcome::Connected, "connected"),
            (WireOutcome::Disconnected, "disconnected"),
            (WireOutcome::NoOp, "no_op"),
            (WireOutcome::Failed, "failed"),
        ] {
            assert_eq!(outcome.token(), token);
            let read: Outcome = serde_json::from_value(serde_json::json!(token)).unwrap();
            assert_eq!(read, Outcome::from(outcome), "a device reads {token} back");
        }
    }

    /// A step never rides the envelope, whose `message` means failure.
    #[test]
    fn outcome_row_json_shape_is_the_raycast_contract() {
        let made = Made::new(
            "codex",
            true,
            WireOutcome::Connected,
            false,
            Some("restart it"),
            None,
        );
        assert_eq!(
            serde_json::to_string(&OutcomeRow::new("codex", &Ok(made))).unwrap(),
            r#"{"id":"codex","outcome":"connected"}"#
        );
        let failed = OutcomeRow::new("kimi", &Err(anyhow::anyhow!("boom")));
        assert_eq!(
            serde_json::to_string(&failed).unwrap(),
            r#"{"id":"kimi","outcome":"failed","message":"boom"}"#
        );
    }

    #[test]
    fn outcome_row_message_is_control_char_stripped_at_the_authority() {
        let row = OutcomeRow::new(
            "codex",
            &Err(anyhow::anyhow!("bad\u{1b}]0;PWNED\u{7}key\u{202e}txet")),
        );
        assert_eq!(row.message.as_deref(), Some("bad]0;PWNEDkeytxet"));

        let clean = "processing /home/u/.codex/config.toml: not valid TOML";
        assert_eq!(
            OutcomeRow::new("codex", &Err(anyhow::anyhow!(clean)))
                .message
                .as_deref(),
            Some(clean)
        );
    }

    /// The command can be run again, so a busy config's row says it works.
    #[test]
    fn outcome_row_tells_a_busy_configs_asker_to_retry() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = tmp.path().join("config.toml");
        let _held = crate::install::io::lock_config(&cfg).unwrap();
        let busy = crate::install::io::lock_config(&cfg).unwrap_err();
        let row = OutcomeRow::new("codex", &Err(busy));
        let message = row.message.unwrap_or_default();
        assert!(
            message.ends_with("; try again once it finishes"),
            "{message}"
        );
    }

    /// A schema IS its committed contract. `just gen-contract` rewrites it and
    /// the Raycast types generated from it.
    fn assert_contract(schema: &schemars::Schema, file: &str) {
        let generated = serde_json::to_string_pretty(schema).unwrap() + "\n";
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../integrations/raycast/contract")
            .join(file);
        let committed = snapbox::Data::read_from(&path, Some(snapbox::data::DataFormat::Text));
        snapbox::assert_data_eq!(generated, committed.raw());
    }

    #[test]
    fn outcome_row_schema_matches_the_committed_contract() {
        assert_contract(
            &schemars::schema_for!(OutcomeRow),
            "outcome-row.schema.json",
        );
    }

    #[test]
    fn source_status_schema_matches_the_committed_contract() {
        assert_contract(
            &schemars::schema_for!(SourceStatus),
            "source-status.schema.json",
        );
    }

    #[test]
    fn reconcile_disconnects_the_complement_and_noops_the_rest() {
        // The injected current set keeps this off the machine's real hooks.
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.toml");
        connect(&cfg, "copilot").unwrap();

        let outcomes: std::collections::HashMap<_, _> =
            reconcile_from(&cfg, &set(&["copilot"]), &HashSet::new())
                .into_iter()
                .map(|(id, done)| (id, done.unwrap().outcome()))
                .collect();

        assert_eq!(outcomes["copilot"], WireOutcome::Disconnected);
        assert_eq!(
            outcomes["codex"],
            WireOutcome::NoOp,
            "not connected → no change"
        );
        let app = config::load(&cfg, &mut Vec::new());
        assert!(app.sources.is_empty(), "{:?}", app.sources);
    }
}
