pub(crate) mod antigravity;
pub(crate) mod claude;
pub(crate) mod codewhale;
pub(crate) mod codex;
pub(crate) mod grok;
pub(crate) mod hermes;
mod hook_cmd;
pub(crate) mod host_plugin;
pub(crate) mod io;
pub(crate) mod jcode;
pub(crate) mod kimi;
pub(crate) use io::owner_only_create;
pub(crate) mod dsh;
pub(crate) mod merge;
pub(crate) mod omp;
pub(crate) mod openclaw;
pub(crate) mod opencode;
pub(crate) mod reasonix;
pub(crate) mod target;
pub(crate) use target::TARGETS;
pub(crate) mod verify;

use std::path::PathBuf;

use anyhow::{Context, Result, bail};

use target::{BinaryStrategy, Primary, Target};

/// The idempotency sentinel stamped on every hook entry pixtuoid merges into a
/// shared config — those targets key install/uninstall/detect on this, not the
/// command shape. A plugin's own file is ours whole and carries none, and a host's
/// own config is cleaned by command ([`target::HostRegistration::shim_hooks`]).
pub(crate) const SENTINEL_KEY: &str = "_pixtuoid";

/// A primary [`installed_primary`] found installed, the one [`verify_target`]
/// verifies: verify would report an uninstalled config as "broken".
#[derive(Debug)]
pub(crate) struct InstalledPrimary(PathBuf);

/// The primary `t`'s pixtuoid hooks are installed in, `None` when they aren't. Errs
/// toward INCLUDED wherever it cannot tell: an UNREADABLE config counts as installed,
/// because we cannot look and so must not claim otherwise; a merged config that reads
/// but cannot be PARSED falls back to the marker probe (`config_mentions_us`); and an
/// owned primary no format reads counts as installed ([`target::Primary::uninstall`]).
pub(crate) fn installed_primary(
    t: &'static Target,
    config: Option<PathBuf>,
) -> Option<InstalledPrimary> {
    let path = primary_path(t, config).ok()?;
    let installed = match io::read_config(&path) {
        Ok(c) => t
            .primary
            .uninstall(&c)
            .map(|o| o.changed)
            .unwrap_or_else(|_| config_mentions_us(&c)),
        Err(_) => true,
    };
    installed.then_some(InstalledPrimary(path))
}

/// Whether `t`'s config currently bears pixtuoid hooks ([`installed_primary`]):
/// whether its source is connected (`sources::connected`).
pub(crate) fn has_hooks(t: &'static Target, config: Option<PathBuf>) -> bool {
    installed_primary(t, config).is_some()
}

const PLUGIN_MENTION: &str = "pixtuoid";

/// The fallback when a config cannot be PARSED for a real answer — without it, a
/// never-connected OpenClaw user with a comment in their legal-JSON5 config was reported
/// hooks-INSTALLED and then verified BROKEN. Lowercased for `kimi`, whose marker is the
/// UPPERCASE `PIXTUOID_SOURCE=kimi`; upstream lowercases an OpenClaw plugin id
/// before it compares one too ([`openclaw::policy_id`] cites it).
fn config_mentions_us(content: &str) -> bool {
    content.to_ascii_lowercase().contains(PLUGIN_MENTION)
}

/// Verify that `primary` is structurally SOUND (the silent-dead check) — read-only,
/// false-positive-free. Returns the primary's per-source verify verdict PLUS what
/// this (the only I/O) layer adds: the shim-on-disk checks and, for an install
/// with an issue a connect repairs, whether that connect would run.
pub(crate) fn verify_target(
    t: &'static Target,
    primary: &InstalledPrimary,
) -> verify::SchemaVerifyResult {
    use verify::ShimRef;
    let path = primary.0.as_path();
    let content = match io::read_config(path) {
        Ok(c) => c,
        // A connect reads it the same way, so only the user can repair it.
        Err(e) => {
            return verify::SchemaVerifyResult {
                by_hand: vec![unreadable(path, &e)],
                ..Default::default()
            };
        }
    };
    let parse = (t.primary.verify())(&content);
    // The content's own, apart from what this layer adds: a merge refusing the
    // content explains every one of them.
    let mut content_issues = parse.issues;
    let mut issues = Vec::new();
    let mut by_hand = parse.by_hand;
    let mut notes = parse.notes;
    let mut shims = vec![parse.shim.clone()];
    match parse.shim {
        ShimRef::Absolute(p) => check_shim_binary(&p, &mut issues),
        ShimRef::BareName => {
            // A doctor-process PATH miss is NOT proof the CLI can't resolve the bare
            // `pixtuoid-hook` → soft note only.
            if io::hook_on_path().is_none() {
                notes.push(
                    "pixtuoid-hook not on this process's PATH (the CLI's PATH may differ)".into(),
                );
            }
        }
        ShimRef::Unknown => {}
    }
    let name = t.display_name();
    if let Primary::Config {
        beside: Some(render),
        ..
    } = t.primary
    {
        verify_beside(render, &mut issues, &mut notes, &mut shims);
    }
    // SOFT, not hard: a novel-but-valid command shape lands here, and the genuine
    // no-hooks case is already a HARD issue from the primary's verify. A beside
    // file that bakes the shim answers for a config that carries none.
    if shims.iter().all(|s| *s == ShimRef::Unknown) {
        notes.push("could not read the shim path from the managed hook command".into());
    }
    let owned = (t.primary.owned_files())
        .and_then(|files| verify_owned_drift(t, files, path, &mut issues, &mut notes));
    if let Some(host) = t.host() {
        match (host.is_registered)() {
            // A launch re-copies nothing from files that give back no shim (`converge`).
            Ok(true) => match (host.copy())
                .filter(|_| !matches!(owned, Some(OwnedState::Unknown)))
                .map(|c| (c.stale)(path))
            {
                Some(Ok(true)) => issues.push(format!("{name} runs an older copy of the plugin")),
                Some(Err(e)) => notes.push(format!(
                    "could not compare {name}'s copy of the plugin with pixtuoid's: {e:#}"
                )),
                Some(Ok(false)) | None => {}
            },
            Ok(false) => issues.push(format!(
                "the pixtuoid plugin is not installed and enabled in {name}"
            )),
            Err(e) => notes.push(format!(
                "could not ask {name} which plugins are enabled: {e:#}"
            )),
        }
    }
    // A connect repairs only where it runs, so the connect itself says where it
    // wouldn't: every check it makes before it locks the config, then, for a
    // config it merges into, the merge, which only reads. An owned file it
    // writes whole.
    if !(content_issues.is_empty() && issues.is_empty()) {
        let env_hook = pixtuoid_core::platform::path_env(io::HOOK_OVERRIDE_ENV);
        let refused = match connect_preflight(t, Some(path.to_path_buf()), env_hook) {
            Err(e) => Some(e),
            Ok(pre) => match t.primary {
                Primary::Config { merge_install, .. } => merge_install(&content, &pre.hook_cmd)
                    .err()
                    .inspect(|_| content_issues.clear()),
                Primary::Owned { .. } => None,
            },
        };
        if let Some(e) = refused {
            by_hand.push(format!(
                "a connect fails: {}",
                crate::strip_first_line(&format!("{e:#}"))
            ));
        }
    }
    content_issues.extend(issues);
    verify::SchemaVerifyResult {
        issues: content_issues,
        by_hand,
        notes,
        shims,
    }
}

/// `path` read failing, as one line.
fn unreadable(path: &std::path::Path, e: &anyhow::Error) -> String {
    format!(
        "config unreadable: {} ({}); fix it by hand",
        crate::display_path(path),
        crate::strip_first_line(&e.root_cause().to_string())
    )
}

/// What a connect of `t` writes, once every check it makes before it locks the
/// config passes.
struct Preflight {
    /// Its primary.
    path: PathBuf,
    hook_cmd: String,
    /// Whether the [`io::HOOK_OVERRIDE_ENV`] override chose its shim.
    explicit_hook: bool,
    /// A config primary's files beside it, rendered.
    beside: Vec<(PathBuf, String)>,
}

/// Every check a connect of `t` at `config` makes before it locks and reads the
/// config, in one place so verify asks what the connect asks. A config primary's
/// merge over that content is the one check after the lock, which verify runs
/// itself.
fn connect_preflight(
    t: &Target,
    config: Option<PathBuf>,
    env_hook: Option<PathBuf>,
) -> Result<Preflight> {
    let path = write_path(t, config)?;
    let (binary, explicit_hook) =
        resolve_hook_binary_from(t.binary_strategy, env_hook, io::default_hook_binary)?;
    let hook_cmd = (t.hook_command)(&binary, explicit_hook)?;
    let beside = match t.primary {
        Primary::Config {
            beside: Some(render),
            ..
        } => render(&hook_cmd)?,
        Primary::Config { beside: None, .. } | Primary::Owned { .. } => Vec::new(),
    };
    for (p, _) in &beside {
        refuse_relative(p)?;
    }
    // Before the lock creates the first file: failing after it leaves a plugin root
    // no manifest names, which no disconnect removes.
    if let Some(host) = t.host() {
        host.cli.require()?;
        // So a config of the CLI's own that the strip can't parse fails the connect
        // before the CLI registers anything and before any file lands.
        check_cli_config(host.shim_hooks.as_ref())?;
    }
    Ok(Preflight {
        path,
        hook_cmd,
        explicit_hook,
        beside,
    })
}

/// The silent-dead class `verify_schema` is blind to — the config merge reads clean while
/// the plugin FILES beside it that the gateway loads (the OpenClaw plugin DIR) are missing. INVARIANT
/// (#387): a NEW code-shipping path in `install_target` MUST gain a check here, UNLESS the
/// file IS that target's owned primary — its `verify` covers it instead (the opencode
/// plugin and the omp bridge extension are that shape).
fn verify_beside(
    render: target::RenderBeside,
    issues: &mut Vec<String>,
    notes: &mut Vec<String>,
    shims: &mut Vec<verify::ShimRef>,
) {
    // A placeholder hook arg yields the real install locations WITHOUT resolving the
    // binary: a read-only check must not hard-error just because it isn't locatable.
    let arts = match render(io::HOOK_BIN) {
        Ok(arts) => arts,
        Err(e) => {
            notes.push(format!("could not resolve plugin artifact paths: {e}"));
            return;
        }
    };
    let mut missing: Vec<PathBuf> = Vec::new();
    // Pinned by `verify_target_hard_flags_a_missing_beside_file_for_every_beside_target`.
    for (p, intended) in arts {
        if !p.exists() {
            missing.push(p);
            continue;
        }
        let Ok(installed) = io::read_config(&p) else {
            notes.push(format!("could not read {}", crate::display_path(&p)));
            continue;
        };
        shims.extend(check_beside_shim(&p, &installed, &intended, issues));
    }
    issues.extend(missing_artifact_issue(&missing));
}

/// Stat the shim path a beside file bakes, and return it: existence misses a shim that
/// MOVED — a green doctor over a plugin whose every forward fails.
fn check_beside_shim(
    p: &std::path::Path,
    installed: &str,
    intended: &str,
    issues: &mut Vec<String>,
) -> Option<verify::ShimRef> {
    if !intended.contains(verify::BAKED_HOOK_MARKER) {
        return None;
    }
    // HARD, as an owned primary's unreadable `HOOK_PATH` is: no shim reads back, so
    // a launch cannot re-render it and the plugin forwards nothing.
    let Some(baked) = verify::baked_hook_path(installed) else {
        issues.push(format!(
            "could not read the baked shim path from {}",
            crate::display_path(p)
        ));
        return None;
    };
    check_shim_binary(&baked, issues);
    Some(verify::ShimRef::Absolute(baked))
}

/// The shim a connect that embeds its path would bake here
/// ([`resolve_hook_binary_from`]).
pub(crate) fn located_shim() -> Result<PathBuf> {
    resolve_hook_binary_from(
        BinaryStrategy::EmbedAbsolute,
        pixtuoid_core::platform::path_env(io::HOOK_OVERRIDE_ENV),
        io::default_hook_binary,
    )
    .map(|(shim, _)| shim)
}

/// `shim`, about to run as `source`'s hook.
pub(crate) fn shim_command(shim: &std::path::Path, source: &str) -> std::process::Command {
    let mut command = std::process::Command::new(shim);
    command.args([hook_cmd::SOURCE_FLAG.trim(), source]);
    command
}

/// The HARD issue for owned files that differ from this binary's render, and the state
/// it read, `None` when it couldn't. Each launch rewrites them ([`converge`]), so the
/// boot warning shows it only when that failed. A missing file is the primary's read or
/// [`verify_beside`]'s to report, and a gone shim [`check_shim_binary`]'s, so the render
/// bakes the shim the files name, gone or not.
fn verify_owned_drift(
    t: &Target,
    files: target::OwnedFiles,
    primary: &std::path::Path,
    issues: &mut Vec<String>,
    notes: &mut Vec<String>,
) -> Option<OwnedState> {
    let state = match owned_state(files, t.hook_command, primary, std::convert::identity) {
        Ok(state) => state,
        Err(e) => {
            notes.push(format!(
                "could not compare the plugin files with this pixtuoid's: {e:#}"
            ));
            return None;
        }
    };
    if let OwnedState::Differs(stale) = &state {
        let present: Vec<String> = stale
            .iter()
            .filter(|(p, _)| p.exists())
            .map(|(p, _)| crate::display_path(p))
            .collect();
        if !present.is_empty() {
            issues.push(format!(
                "{} differs from the plugin this pixtuoid ships",
                present.join(", ")
            ));
        }
    }
    Some(state)
}

/// How a target's owned files on disk compare with this binary's render of them.
#[derive(Debug)]
pub(crate) enum OwnedState {
    Current,
    /// Each file that differs or is missing, with what this binary renders for it.
    Differs(Vec<(PathBuf, String)>),
    /// No shim to bake: the first file is gone or gives none back, so only a reconnect
    /// knows which, or nothing is at the one it names and [`located_shim`] finds none.
    Unknown,
}

/// Compare `files` byte for byte with this binary's render, baked with what `bake` makes
/// of the shim they name.
pub(crate) fn owned_state(
    files: target::OwnedFiles,
    hook_command: target::HookCommand,
    primary: &std::path::Path,
    bake: fn(verify::ShimRef) -> verify::ShimRef,
) -> Result<OwnedState> {
    let located = files.render(primary, io::HOOK_BIN)?;
    let Some((entry, _)) = located.first() else {
        return Ok(OwnedState::Unknown);
    };
    let shim = bake(files.installed_shim(&io::read_config(entry)?));
    let Some(hook) = rehook(hook_command, &shim)? else {
        return Ok(OwnedState::Unknown);
    };
    let differs: Vec<_> = files
        .render(primary, &hook)?
        .into_iter()
        .filter(|(p, want)| io::read_config(p).map_or(true, |on_disk| on_disk != *want))
        .collect();
    Ok(if differs.is_empty() {
        OwnedState::Current
    } else {
        OwnedState::Differs(differs)
    })
}

/// The shim to bake into files that bake `installed`: that one while it is there, so a
/// build run from elsewhere (a worktree) never re-points a real plugin at its own, else
/// the one [`located_shim`] finds, since no hook runs from a path nothing is at.
fn shim_to_bake(installed: verify::ShimRef) -> verify::ShimRef {
    match installed {
        verify::ShimRef::Absolute(p) if shim_is_gone(&p) => (located_shim().ok())
            // `PIXTUOID_HOOK` may name nothing either.
            .filter(|p| !shim_is_gone(p))
            .map_or(verify::ShimRef::Unknown, verify::ShimRef::Absolute),
        kept => kept,
    }
}

/// Whether no program is at `shim`: nothing, a folder, or a path no file can have, as a
/// name the platform refuses or one under a file. A path that only can't be read isn't
/// gone.
fn shim_is_gone(shim: &std::path::Path) -> bool {
    use std::io::ErrorKind::{InvalidFilename, NotADirectory, NotFound};
    match std::fs::metadata(shim) {
        Ok(there) => there.is_dir(),
        Err(e) => matches!(e.kind(), NotFound | InvalidFilename | NotADirectory),
    }
}

/// What a convergence did to a target's owned files.
#[derive(Debug, Default)]
pub(crate) struct Converged {
    /// Each file it rewrote, with the content it replaced.
    pub(crate) rewritten: Vec<(PathBuf, String)>,
    /// Each file it could not write, the others still converged.
    pub(crate) failed: Vec<(PathBuf, anyhow::Error)>,
}

/// Rewrite each of `t`'s owned files that differs from this binary's render. Nothing
/// else: a config merge or a host registration is a consent only `connect` asks for,
/// so [`converge_files`] is never handed either. `None` on [`OwnedState::Unknown`]:
/// the caller then neither re-copies these files to the CLI nor reloads them into it.
pub(crate) fn converge(t: &Target, config: Option<PathBuf>) -> Result<Option<Converged>> {
    let Some(files) = t.primary.owned_files() else {
        return Ok(Some(Converged::default()));
    };
    let primary = write_path(t, config)?;
    converge_files(files, t.hook_command, &primary)
}

fn converge_files(
    files: target::OwnedFiles,
    hook_command: target::HookCommand,
    primary: &std::path::Path,
) -> Result<Option<Converged>> {
    let mut done = Converged::default();
    let state = || owned_state(files, hook_command, primary, shim_to_bake);
    let stale = match state()? {
        OwnedState::Differs(stale) => stale,
        OwnedState::Current => return Ok(Some(done)),
        OwnedState::Unknown => return Ok(None),
    };
    for (p, _) in stale {
        // Re-derived under the lock: a concurrent connect may have re-pointed the shim.
        let wrote = write_owned_file(&p, || {
            Ok(match state()? {
                OwnedState::Differs(now) => now.into_iter().find(|(q, _)| *q == p).map(|(_, w)| w),
                OwnedState::Current | OwnedState::Unknown => None,
            })
        });
        match wrote {
            Ok(Some(replaced)) => done.rewritten.push((p, replaced)),
            Ok(None) => {}
            Err(e) => done.failed.push((p, e)),
        }
    }
    Ok(Some(done))
}

/// Put each file a convergence rewrote back to the content it replaced, which a
/// CLI that never loaded the rewrite still runs, so the next convergence redoes it.
pub(crate) fn put_back(rewritten: &[(PathBuf, String)]) -> Result<()> {
    for (p, replaced) in rewritten {
        io::lock_config(p)?.restore((!replaced.is_empty()).then_some(replaced.as_str()))?;
    }
    Ok(())
}

/// The hook command this binary writes for `shim`: a path is embedded, as a connect
/// embeds an explicit one, and a PATH-resolved bare name stays bare, while the
/// command's shape is this binary's.
fn rehook(hook_command: target::HookCommand, shim: &verify::ShimRef) -> Result<Option<String>> {
    Ok(match shim {
        verify::ShimRef::Absolute(p) => Some(hook_command(p, true)?),
        verify::ShimRef::BareName => Some(hook_command(std::path::Path::new(io::HOOK_BIN), false)?),
        verify::ShimRef::Unknown => None,
    })
}

/// The HARD issue(s) for missing code artifacts, collapsed when they share a
/// directory — the whole plugin dir being gone is ONE fact, and listing every
/// absolute path overran the Sources panel's detail line into a marquee crawl.
fn missing_artifact_issue(missing: &[PathBuf]) -> Vec<String> {
    let [first, rest @ ..] = missing else {
        return Vec::new();
    };
    if let Some(dir) = first.parent()
        && !rest.is_empty()
        && rest.iter().all(|p| p.parent() == Some(dir))
    {
        let names: Vec<String> = missing
            .iter()
            .filter_map(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        return vec![format!(
            "{} plugin artifacts missing from {}: {}",
            missing.len(),
            crate::display_path(dir),
            crate::strip_control_chars(&names.join(", "))
        )];
    }
    missing
        .iter()
        .map(|p| format!("plugin artifact missing: {}", crate::display_path(p)))
        .collect()
}

/// Stat one resolved shim path — the ONE check shared by an embedded hook command
/// and a code artifact's baked `HOOK_PATH`, so the two can't report a moved binary
/// differently.
pub(crate) fn check_shim_binary(p: &std::path::Path, issues: &mut Vec<String>) {
    let shown = crate::display_path(p);
    if shim_is_gone(p) {
        issues.push(format!("shim binary missing: {shown}"));
    } else if let Err(e) = std::fs::metadata(p) {
        issues.push(format!("shim binary unreadable: {shown} ({e})"));
    } else if !is_executable(p) {
        issues.push(format!("shim binary not executable: {shown}"));
    }
}

#[cfg(unix)]
fn is_executable(p: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(p: &std::path::Path) -> bool {
    // Windows has no executable bit; the caller already confirmed existence.
    p.exists()
}

/// A Windows drive-relative path (`C:foo.exe` — a drive prefix but no root).
/// `is_relative()` is true for it, yet `cwd.join` replaces NOTHING (std: a
/// path with a prefix replaces self in its entirety), so the absolutization
/// arm would silently no-op and embed a command that resolves against the
/// hook-spawner's per-drive cwd.
fn is_drive_relative(p: &std::path::Path) -> bool {
    !p.has_root() && matches!(p.components().next(), Some(std::path::Component::Prefix(_)))
}

/// An EXPLICIT path gets EMBEDDED into the config, where a relative path would
/// resolve against the CLI's cwd at hook time and hooks would never fire.
fn absolute_hook_override(p: PathBuf) -> Result<PathBuf> {
    let origin = io::HOOK_OVERRIDE_ENV;
    if is_drive_relative(&p) {
        bail!(
            "{origin} {} is drive-relative (a drive prefix with no root, like C:foo.exe) \
             and would resolve against a per-drive cwd at hook time; pass an absolute path",
            crate::display_path(&p)
        );
    }
    if !p.is_relative() {
        return Ok(p);
    }
    // Plain join, not canonicalize: on Windows that yields a \\?\ path, which another
    // program may not take (<https://doc.rust-lang.org/std/fs/fn.canonicalize.html>).
    // A failed cwd query must NOT fall back to embedding the relative path — that
    // re-creates the never-fires bug absolutization exists to prevent.
    let cwd = std::env::current_dir().with_context(|| {
        format!(
            "{origin} is relative and the current directory is unreadable; pass an absolute path"
        )
    })?;
    Ok(cwd.join(&p))
}

/// The [`io::HOOK_OVERRIDE_ENV`] override always wins, and the returned bool reports
/// that, so `install_target` EMBEDS it rather than discarding the user's choice for a
/// bare PATH-resolved name. A `locate` failure is fatal only for targets that EMBED the
/// path (`BinaryStrategy::EmbedAbsolute`); the bare-name/PATH ones fall back to it so a
/// fresh-machine install still succeeds.
fn resolve_hook_binary_from(
    strategy: BinaryStrategy,
    env_hook: Option<PathBuf>,
    locate: impl FnOnce() -> Result<PathBuf>,
) -> Result<(PathBuf, bool)> {
    if let Some(p) = env_hook {
        let origin = io::HOOK_OVERRIDE_ENV;
        let p = absolute_hook_override(p)?;
        if shim_is_gone(&p) {
            // tracing, not println!: install runs under the TUI alt-screen, where a stdout
            // write corrupts the frame. `?` escapes — `connect`/`setup` route to RAW stderr.
            tracing::warn!(
                %origin,
                path = ?p,
                "hook binary does not exist yet; connect again once it does"
            );
        }
        return Ok((p, true));
    }
    match locate() {
        Ok(p) => Ok((p, false)),
        Err(e) if strategy == BinaryStrategy::EmbedAbsolute => Err(e),
        Err(_) => Ok((PathBuf::from(io::HOOK_BIN), false)),
    }
}

#[derive(Debug)]
pub(crate) enum InstallOutcome {
    Installed,
    AlreadyUpToDate,
}

#[derive(Debug)]
pub(crate) struct InstallReport {
    pub outcome: InstallOutcome,
    /// True when the bare `pixtuoid-hook` isn't on PATH (Claude/Unix, no explicit
    /// hook).
    pub path_warning: bool,
    /// [`Target::step_after`] this connect.
    pub step: Option<&'static str>,
}

/// The primary file `t` addresses: `config`, else the target's default.
fn primary_path(t: &Target, config: Option<PathBuf>) -> Result<PathBuf> {
    config.map(Ok).unwrap_or_else(|| (t.default_config_path)())
}

/// [`primary_path`] for a write, which [`refuse_relative`] gates, with the home a
/// host's own commands write.
fn write_path(t: &Target, config: Option<PathBuf>) -> Result<PathBuf> {
    let path = primary_path(t, config)?;
    refuse_relative(&path)?;
    if let Some(host) = t.host() {
        refuse_relative(&(host.home)()?)?;
    }
    Ok(path)
}

/// Refuse a write to a relative `path`: a CLI refuses a relative home override, or
/// resolves it against the directory it starts in, which pixtuoid can't know.
fn refuse_relative(path: &std::path::Path) -> Result<()> {
    anyhow::ensure!(
        path.is_absolute(),
        "{} is relative, which the agent CLI refuses or resolves against the \
         directory it starts in, unknown to pixtuoid: set its home override to an \
         absolute path",
        path.display()
    );
    Ok(())
}

/// Install pixtuoid hooks into `t`'s config, returning a structured report.
pub(crate) fn install_target(t: &Target, config: Option<PathBuf>) -> Result<InstallReport> {
    install_target_from(
        t,
        config,
        pixtuoid_core::platform::path_env(io::HOOK_OVERRIDE_ENV),
    )
}

/// [`install_target`] with its [`io::HOOK_OVERRIDE_ENV`] read injected. The ConfigLock
/// round (read→merge→write) is the load-bearing write authority (invariant #4) and
/// stays intact here; it serializes pixtuoid only against pixtuoid, since the agent CLI
/// itself cannot honor this lock. Reads and writes go through the guard's PINNED
/// resolution — re-resolving `path` splits the round across two files on a symlink retarget.
fn install_target_from(
    t: &Target,
    config: Option<PathBuf>,
    env_hook: Option<PathBuf>,
) -> Result<InstallReport> {
    let Preflight {
        path,
        hook_cmd,
        explicit_hook,
        beside,
    } = connect_preflight(t, config, env_hook)?;
    // Lost-update TOCTOU: two concurrent pixtuoid runs would otherwise interleave
    // read(A)→write(B)→write(A), and A's rename clobbers B's change.
    let lock = io::lock_config(&path)?;
    let content = lock.read()?;
    let prior = target::config_present(&path).then(|| content.clone());
    let outcome = match t.primary {
        // Merge FIRST so a present-but-malformed config bails BEFORE we touch the
        // filesystem — else the owned files land on disk as orphans registered
        // nowhere (partial install).
        Primary::Config { merge_install, .. } => merge_install(&content, &hook_cmd)
            .with_context(|| format!("processing {}", path.display()))?,
        Primary::Owned { render, .. } => {
            let rendered =
                render(&hook_cmd).with_context(|| format!("processing {}", path.display()))?;
            target::MergeOutcome {
                changed: content != rendered,
                content: rendered,
            }
        }
    };
    let plugin = write_beside(&beside)?;
    // Independent of whether the content changed — a no-op re-install on a box without
    // pixtuoid-hook on PATH would otherwise warn nothing. Skipped for an embedded path.
    let path_warning = t.binary_strategy == BinaryStrategy::BareNameOnPath
        && !explicit_hook
        && io::hook_on_path().is_none();
    if outcome.changed {
        lock.write_atomic(&outcome.content)?;
    }
    // After the hooks file is written, so the plugin never registers empty, and
    // still under its lock, so a failed registration puts back the hooks file this
    // call wrote: the hooks ARE the connected fact (`has_hooks`), and a plugin that
    // never registered fires none of the new ones.
    if let Some(host) = t.host() {
        if let Err(e) = (host.register)(&path) {
            if outcome.changed
                && let Err(undo) = lock.restore(prior.as_deref())
            {
                return Err(e.context(format!("the hooks it wrote stay in place: {undo:#}")));
            }
            return Err(e);
        }
        // After the registration, so a failed one keeps the old hook and the CLI is
        // never left with neither, and re-read, as the registration may write this
        // same file.
        strip_cli_config(host.shim_hooks.as_ref())?;
    }
    Ok(InstallReport {
        outcome: if outcome.changed {
            InstallOutcome::Installed
        } else {
            InstallOutcome::AlreadyUpToDate
        },
        path_warning,
        step: t.step_after(&outcome.content, outcome.changed, plugin),
    })
}

/// Fail where [`strip_cli_config`] would on a config it can't parse, writing nothing.
fn check_cli_config(config: Option<&target::CliConfig>) -> Result<()> {
    let Some(config) = config else {
        return Ok(());
    };
    strip_needed(config.strip, &(config.path)()?).map(drop)
}

/// Whether it removed anything from `config`, a config of the CLI's own.
fn strip_cli_config(config: Option<&target::CliConfig>) -> Result<bool> {
    let Some(config) = config else {
        return Ok(false);
    };
    let path = (config.path)()?;
    // The CLI's own config resolves from its home, not the primary a test passes.
    #[cfg(test)]
    assert!(
        path.starts_with(std::env::temp_dir()),
        "a test is about to strip {} — point the CLI's home at a TempDir first",
        path.display()
    );
    strip_managed(config.strip, &path)
}

/// Remove the entries `uninstall` recognizes from `path` under its lock; whether
/// it rewrote. Never rewrites on a semantic no-op.
fn strip_managed(
    uninstall: impl Fn(&str) -> Result<target::MergeOutcome> + Copy,
    path: &std::path::Path,
) -> Result<bool> {
    if !strip_needed(uninstall, path)? {
        return Ok(false);
    }
    let lock = io::lock_config(path)?;
    // Re-derived under the lock, which a concurrent pixtuoid may have held.
    let outcome = strip_outcome(uninstall, path, &lock.read()?)?;
    if !outcome.changed {
        return Ok(false);
    }
    lock.write_atomic(&outcome.content)?;
    Ok(true)
}

/// Whether `uninstall` would change `path`, read without its lock: `lock_config`
/// creates the parent dir and a `.lock` sidecar, and materializing ~/.reasonix on a
/// no-op would flip that target's presence probe.
fn strip_needed(
    uninstall: impl Fn(&str) -> Result<target::MergeOutcome>,
    path: &std::path::Path,
) -> Result<bool> {
    if !target::config_present(path) {
        return Ok(false);
    }
    let content = io::read_config(path).map_err(|e| anyhow::anyhow!(unreadable(path, &e)))?;
    Ok(strip_outcome(uninstall, path, &content)?.changed)
}

/// `uninstall` over `content`, read from `path`. Its `changed` is semantic: a byte
/// compare would falsely fire on hand formatting.
fn strip_outcome(
    uninstall: impl Fn(&str) -> Result<target::MergeOutcome>,
    path: &std::path::Path,
    content: &str,
) -> Result<target::MergeOutcome> {
    uninstall(content).with_context(|| crate::display_path(path))
}

/// Write each of `files` that differs on disk. Called before the primary's
/// WRITE so a re-install refreshes them even when the merge is a no-op, which heals a
/// deleted or tampered plugin file. Each file is its own lock target, disjoint from the
/// primary's lock the caller holds and taken in a consistent primary→file order, so no
/// self-deadlock.
fn write_beside(files: &[(PathBuf, String)]) -> Result<target::PluginWrite> {
    let mut plugin = target::PluginWrite::default();
    for (p, c) in files {
        if let Some(was) = write_owned_file(p, || Ok(Some(c.clone())))? {
            plugin.written = true;
            // A file it creates reads as empty.
            plugin.replaced |= !was.is_empty();
        }
    }
    Ok(plugin)
}

/// Rewrite `t`'s retired stub, where it sits byte-exact, to what a disconnect now
/// leaves; whether it did. A missing file is left missing.
pub(crate) fn heal_retired_stub(t: &Target, config: Option<PathBuf>) -> Result<bool> {
    let Primary::Owned {
        retired: Some(was),
        removed,
        ..
    } = t.primary
    else {
        return Ok(false);
    };
    let path = primary_path(t, config)?;
    // Checked before the lock, which would create its file beside a CLI the
    // user may not have.
    if io::read_config(&path)? != was {
        return Ok(false);
    }
    write_owned_file(&path, || {
        (io::read_config(&path)? == was).then(removed).transpose()
    })
    .map(|replaced| replaced.is_some())
}

/// Write `want()` to `p` under `p`'s own lock when the file holds anything else, and
/// return what it replaced. `want` runs under the lock, so a caller can re-derive
/// the content there; `None` leaves the file alone.
fn write_owned_file(
    p: &std::path::Path,
    want: impl FnOnce() -> Result<Option<String>>,
) -> Result<Option<String>> {
    refuse_relative(p)?;
    // A real write here would be invisible: CI has no such dir, and the shim exits
    // 0 by invariant #5, so nothing downstream would report it.
    #[cfg(test)]
    assert!(
        p.starts_with(std::env::temp_dir()),
        "a test is about to write {} outside the temp dir — redirect the target's \
         own state resolver (OpenClaw: OPENCLAW_STATE_DIR) at a TempDir first",
        p.display()
    );
    let lock = io::lock_config(p)?;
    let Some(want) = want()? else {
        return Ok(None);
    };
    let replaced = lock.read()?;
    if replaced == want {
        return Ok(None);
    }
    // Atomic (temp-in-dir → fsync → rename), NOT a plain `fs::write`: a torn write
    // leaves a half-rendered plugin the gateway then fails to load.
    lock.write_atomic(&want)?;
    Ok(Some(replaced))
}

#[derive(Debug)]
pub(crate) enum UninstallOutcome {
    Removed,
    NothingToRemove,
}

#[derive(Debug)]
pub(crate) struct UninstallReport {
    pub outcome: UninstallOutcome,
    /// The host CLI that couldn't be reached to deregister its plugin, which stays
    /// registered.
    pub plugin_left_registered: Option<io::HostCli>,
}

/// Remove pixtuoid hooks from `t`'s config, returning a structured report. Same
/// lock scope as `install_target`, and never rewrites on a semantic no-op.
pub(crate) fn uninstall_target(t: &Target, config: Option<PathBuf>) -> Result<UninstallReport> {
    let path = write_path(t, config)?;
    // As a connect does, so a config of the CLI's own the strip can't parse leaves the
    // plugin both registered and whole.
    if let Some(host) = t.host() {
        check_cli_config(host.shim_hooks.as_ref())?;
    }
    let mut removed = strip_managed(|c| t.primary.uninstall(c), &path)?;
    // Before the deregister, as neither strip needs the CLI: a failing deregister
    // leaves a registered plugin whose hooks are gone, or whose copy fires into a
    // disconnected source, which drops the events.
    if let Some(host) = t.host() {
        removed |= strip_cli_config(host.shim_hooks.as_ref())?;
    }
    let plugin_left_registered = match t.host() {
        Some(host) => match (host.unregister)(&path)? {
            target::Unregistered::Removed => {
                removed = true;
                None
            }
            target::Unregistered::Absent => None,
            target::Unregistered::Unreachable => Some(host.cli),
        },
        None => None,
    };
    Ok(UninstallReport {
        outcome: if removed {
            UninstallOutcome::Removed
        } else {
            UninstallOutcome::NothingToRemove
        },
        plugin_left_registered,
    })
}

/// Deleting a registered event ships GREEN — cargo-mutants does not mutate slice
/// initializers and nothing else asserts the SET, which is how both of #929's headline
/// registration fixes could be silently removed. Update a pin deliberately when its
/// roster changes.
#[cfg(test)]
pub(crate) fn assert_event_roster<T: Ord + std::fmt::Debug + Copy>(
    name: &str,
    actual: &[T],
    expected: &[T],
) {
    use std::collections::BTreeSet;
    assert_eq!(
        actual.iter().copied().collect::<BTreeSet<_>>(),
        expected.iter().copied().collect::<BTreeSet<_>>(),
        "{name} membership changed — a registered event that vanishes is a \
         shipping bug no other test can see."
    );
}

#[cfg(test)]
mod contract;
#[cfg(test)]
pub(crate) mod tests;
