use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};

/// [`pixtuoid_core::platform::path_env`] that ALSO requires an ABSOLUTE path — for XDG base-dir reads
/// (`XDG_CONFIG_HOME`/`XDG_STATE_HOME`): the XDG spec says a relative path
/// should be considered invalid and ignored (<https://specifications.freedesktop.org/basedir/0.8/#basics>), and an empty
/// variable takes its default (<https://specifications.freedesktop.org/basedir/0.8/#variables>); else config/log/pack
/// land CWD-relative, silently bypassing `~/.config`. NOT for user-chosen paths like `PIXTUOID_LOG`, which
/// may legitimately be relative.
pub(crate) fn nonempty_abs_env(name: &str) -> Option<PathBuf> {
    pixtuoid_core::platform::path_env(name).filter(|v| v.is_absolute())
}

/// Normalize a config-location env override: TRIM it, and — when `home` is
/// `Some` — expand a leading `~`, `~/`, or `~\` against `home` (OpenClaw's
/// `^~(?=$|[/\\])` anchor: `~foo` is NOT a home prefix). With `home: None` (no
/// home resolved) a `~` stays literal, for the caller to refuse as relative.
///
/// Returns a [`PathBuf`], NOT a `String`: comparisons stay STRUCTURAL
/// (component-wise), never byte-wise on a `/`-vs-`\` string.
pub(crate) fn expand_tilde(value: &Path, home: Option<&Path>) -> PathBuf {
    // Trim as TEXT only where the value is text: a path that is not UTF-8 is
    // taken verbatim rather than dropped — the bytes ARE the path.
    let v = value.to_str().map_or(value, |s| Path::new(s.trim()));
    let Some(home) = home else {
        return v.to_path_buf();
    };
    if v == Path::new("~") {
        return home.to_path_buf();
    }
    if let Ok(rest) = v.strip_prefix("~") {
        return home.join(rest);
    }
    // `~\rest` is ONE component on unix, so the component strip above misses the
    // Windows form a CLI may have written; only a UTF-8 value can carry it.
    match v.to_str().and_then(|s| s.strip_prefix(r"~\")) {
        Some(rest) => home.join(rest),
        None => v.to_path_buf(),
    }
}

/// Apply owner-only permissions to a file this binary is about to CREATE — the
/// race-free half, because the mode binds at creation and leaves no window in
/// which a co-located user can `open()` the artifact. Inert on Windows, where
/// ACLs inherit from the directory.
pub(crate) fn owner_only_create(opts: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts
}

pub(crate) const HOOK_OVERRIDE_ENV: &str = "PIXTUOID_HOOK";

/// The error for "no home resolves", shared by every home-anchored target.
/// `vars` is each variable that alone gives that target's resolver a home, so
/// setting any one of them is a remedy.
pub(crate) fn home_unset(what: &str, vars: &str) -> anyhow::Error {
    anyhow!("cannot resolve {what} ({vars} unset); set one")
}

/// Each of a target's home inputs, the [`home_unset`] list, set alone to a
/// directory with the rest unset, is enough for `resolve` to resolve under it:
/// none is a variable the resolver never reads or can't use alone.
#[cfg(test)]
pub(crate) fn assert_each_home_input_resolves_alone(
    inputs: &[&str],
    resolve: impl Fn() -> Option<PathBuf>,
) {
    let dir = tempfile::TempDir::new().unwrap();
    for input in inputs {
        let vars: Vec<_> = inputs
            .iter()
            .map(|v| (*v, (v == input).then_some(dir.path())))
            .collect();
        temp_env::with_vars(vars, || {
            assert!(
                resolve().is_some_and(|p| p.starts_with(dir.path())),
                "{input} alone"
            );
        });
    }
}

/// The remedy for a shim that isn't where we looked. It names [`HOOK_OVERRIDE_ENV`],
/// not the `--hook-path` flag it once did: clap refuses that one, so the remedy was
/// itself an error.
pub(crate) const SHIM_LOCATE_REMEDY: &str = "install pixtuoid-hook the same way you installed \
     pixtuoid (`cargo install pixtuoid-hook` for cargo; every other channel ships both) or point \
     PIXTUOID_HOOK at an absolute path to the shim";

/// The shim's binary name, which a bare-name hook command resolves on PATH.
pub(crate) const HOOK_BIN: &str = "pixtuoid-hook";

/// AUTO-locate `pixtuoid-hook`: PATH, then a sibling of the running exe — both
/// arms return absolute, verified-existing paths. The [`HOOK_OVERRIDE_ENV`]
/// override is deliberately NOT read here: [`super::resolve_hook_binary_from`] absolutizes it
/// first, since a relative value embedded into a Codex/Reasonix config would
/// silently never fire from another cwd.
pub(crate) fn default_hook_binary() -> Result<PathBuf> {
    default_hook_binary_from(
        || which::which(HOOK_BIN).ok(),
        std::env::consts::EXE_EXTENSION,
        running_exe_dir,
    )
}

/// The resolution ORDER itself, with every environment read injected so both
/// platforms' resolution is drivable on any host — a truth table for
/// [`path_hit_is_native`] pins the predicate, not its use.
///
/// `exe_dir` stays LAZY: `current_exe()` must not be consulted — nor its failure
/// propagated — when the PATH arm already answered.
fn default_hook_binary_from(
    lookup: impl FnOnce() -> Option<PathBuf>,
    exe_extension: &str,
    exe_dir: impl FnOnce() -> Result<PathBuf>,
) -> Result<PathBuf> {
    if let Some(p) = lookup().filter(|p| path_hit_is_native(p, exe_extension)) {
        return Ok(p);
    }
    let dir = exe_dir()?;
    let candidate = dir.join(hook_sibling_name());
    if candidate.exists() {
        return Ok(candidate);
    }
    Err(anyhow!(
        "could not locate pixtuoid-hook (not on PATH, and not beside the pixtuoid \
         binary at {}); {SHIM_LOCATE_REMEDY}",
        crate::display_path(&dir)
    ))
}

fn running_exe_dir() -> Result<PathBuf> {
    let exe = std::env::current_exe().context(
        "could not determine the running executable's path while locating pixtuoid-hook",
    )?;
    exe.parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| anyhow!("exe has no parent"))
}

/// Whether a PATH hit is a real native executable rather than a PATHEXT shim.
///
/// `which` is PATHEXT-aware on Windows, so `npm i -g pixtuoid` (which
/// materialises `pixtuoid-hook.cmd`, `.ps1` and an extensionless sh script in
/// the global bin dir) resolves to a NON-PE before the real `pixtuoid-hook.exe`
/// that the same install placed beside `pixtuoid.exe` — and a host that spawns
/// the embedded path WITHOUT a shell (an exec-form hook, a code plugin's `spawn`)
/// silently never runs it. Rejecting the shim lets the exe-sibling arm answer.
///
/// `exe_extension` is a parameter (fed [`std::env::consts::EXE_EXTENSION`]) so
/// both platforms' truth tables are testable on either host. It is `""` on Unix,
/// which has no PATHEXT — the filter is inert there.
fn path_hit_is_native(p: &Path, exe_extension: &str) -> bool {
    exe_extension.is_empty()
        || p.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(exe_extension))
}

/// The hook binary's filename next to the running exe: a spawn without a shell needs
/// the real PE name; PATHEXT is a shell behavior we must not rely on.
pub(crate) fn hook_sibling_name() -> String {
    format!("{HOOK_BIN}{}", std::env::consts::EXE_SUFFIX)
}

/// Make a rename onto `path` durable: [fsync(2)] on the file "does not
/// necessarily ensure that the entry in the directory containing the file has
/// also reached disk", so the parent is synced too. Windows has no directory
/// handle to flush here.
///
/// [fsync(2)]: https://man7.org/linux/man-pages/man2/fsync.2.html
fn sync_parent(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        File::open(parent)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// [`sync_parent`] after a rename that already put the new bytes in place: a
/// filesystem that refuses a directory fsync (some network and FUSE mounts)
/// must not turn a write that happened into a reported failure.
fn sync_parent_after_rename(path: &Path) {
    if let Err(e) = sync_parent(path) {
        tracing::warn!(error = %e, path = ?path, "written, but its directory could not be synced");
    }
}

/// Read a config's text, following symlinks; "" for a missing file. For a
/// locked read→merge→write round use [`ConfigLock::read`] instead, so the read
/// shares the guard's pinned resolution.
pub(crate) fn read_config(path: &Path) -> Result<String> {
    read_resolved(&resolve_symlink(path))
}

/// `target` must already be symlink-resolved (or be a plain path).
fn read_resolved(target: &Path) -> Result<String> {
    let text = match std::fs::read_to_string(target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        read => read.with_context(|| format!("reading {}", crate::display_path(target)))?,
    };
    // An editor's byte order mark, no start of a value to serde_json
    // (https://github.com/serde-rs/json/blob/v1.0.157/src/de.rs#L1573).
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

/// Rename `from` onto `to`, with a Windows-only bounded retry: `fs::rename` onto
/// a file another process holds open raises ERROR_SHARING_VIOLATION (os error
/// 32), so a bare rename can lose the write. Whether Claude Code holds
/// `settings.json` open is unverified. On Unix the rename succeeds atomically
/// even while a reader holds the old fd, so a single attempt is correct there.
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    return bounded_retry(|| std::fs::rename(from, to), std::thread::sleep);
    #[cfg(not(windows))]
    std::fs::rename(from, to)
}

#[cfg(any(windows, test))]
const RENAME_ATTEMPTS: u32 = 3;

/// An unmeasured guess at how long a holder keeps the file, as is [`RENAME_ATTEMPTS`].
#[cfg(any(windows, test))]
const RENAME_RETRY_SLEEP: Duration = Duration::from_millis(50);

/// [`rename_with_retry`]'s Windows loop, its rename and sleep injected so it runs
/// under test on every host.
#[cfg(any(windows, test))]
fn bounded_retry(
    mut rename: impl FnMut() -> std::io::Result<()>,
    mut sleep: impl FnMut(Duration),
) -> std::io::Result<()> {
    for _ in 1..RENAME_ATTEMPTS {
        if rename().is_ok() {
            return Ok(());
        }
        sleep(RENAME_RETRY_SLEEP);
    }
    rename()
}

/// Create `path` for writing with the config-dir hardening every atomic write
/// under `install/` shares. On Unix, `O_NOFOLLOW | O_EXCL`: a symlink an attacker
/// with config-dir write pre-plants at the tmp name is NOT followed (that would
/// clobber the link's target with our bytes), and the create owns a fresh inode
/// rather than an adopted one. A pre-existing tmp — our own crash residue, or a
/// hostile symlink O_NOFOLLOW rejected — is reclaimed ONCE (`remove_file` unlinks
/// the entry itself, never following a symlink; the retry stays hardened). The
/// final rename onto the RESOLVED target still follows that target's own symlink
/// (invariant #4) — only the distinct, attacker-controllable tmp is guarded.
fn create_hardened_tmp(path: &Path) -> Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    owner_only_create(&mut opts);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_EXCL);
    }
    match opts.open(path) {
        Ok(f) => Ok(f),
        #[cfg(unix)]
        Err(_) if path.symlink_metadata().is_ok() => {
            std::fs::remove_file(path)?;
            Ok(opts.open(path)?)
        }
        Err(e) => Err(e.into()),
    }
}

/// RAII guard over a config file's advisory lock, held for the guard's whole
/// lifetime so a caller can cover an entire read→merge→write round. The lock
/// FILE is deliberately never unlinked: unlock-then-unlink lets a waiter holding
/// the old inode and a newcomer creating a fresh one both "hold" the lock.
///
/// Residual: an external writer (Claude Code rewriting its own settings.json)
/// can't honor this lock — it only serializes pixtuoid against pixtuoid.
#[derive(Debug)]
pub(crate) struct ConfigLock {
    /// The symlink-resolved real target — writes go here, never the symlink.
    target: PathBuf,
    file: File,
}

/// Acquire the advisory lock for `path`'s config file, resolving symlinks first
/// (invariant #4) so the lock lives beside the REAL target. FAILs on contention
/// rather than blocking.
pub(crate) fn lock_config(path: &Path) -> Result<ConfigLock> {
    let target = resolve_symlink(path);
    create_parent(&target)?;
    let lock_path = target.with_added_extension("lock");
    let file = open_lock_sidecar(&lock_path)
        .with_context(|| format!("opening {}", crate::display_path(&lock_path)))?;
    match file.try_lock() {
        Ok(()) => Ok(ConfigLock { target, file }),
        Err(std::fs::TryLockError::WouldBlock) => Err(ConfigBusy(target).into()),
        Err(std::fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("could not lock {}", crate::display_path(&lock_path)))
        }
    }
}

/// [`lock_config`]'s contention: another pixtuoid holds the config's lock.
#[derive(Debug)]
pub(crate) struct ConfigBusy(PathBuf);

impl std::fmt::Display for ConfigBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "another pixtuoid is changing {}",
            crate::display_path(&self.0)
        )
    }
}

impl std::error::Error for ConfigBusy {}

/// `e`'s chain as the user who asked for the change reads it: after a
/// [`ConfigBusy`], that asking again works once the other pixtuoid finishes,
/// which a caller that retries on its own must not say. TOML's error text ends in
/// a line break, dropped here, as the Sources panel would paint it as a row.
pub(crate) fn failure_reason(e: &anyhow::Error) -> String {
    let retry = if e.downcast_ref::<ConfigBusy>().is_some() {
        "; try again once it finishes"
    } else {
        ""
    };
    format!("{}{retry}", format!("{e:#}").trim_end())
}

fn create_parent(target: &Path) -> Result<()> {
    match target.parent() {
        Some(dir) => std::fs::create_dir_all(dir)
            .with_context(|| format!("creating {}", crate::display_path(dir))),
        None => Ok(()),
    }
}

/// Open (creating) the advisory-lock sidecar: `O_NOFOLLOW` so a symlink
/// pre-planted at `<target>.lock` fails the open rather than making us flock an
/// arbitrary file, and an owner-only CREATE mode so a co-located user can't
/// open+flock it and wedge every install/uninstall AND every config save
/// (`flock(2)` grants an exclusive lock through a read-only descriptor,
/// <https://man7.org/linux/man-pages/man2/flock.2.html#DESCRIPTION>, so a
/// umask-default 0644 sidecar would be enough for them).
fn open_lock_sidecar(lock_path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).read(true).write(true).truncate(false);
    owner_only_create(&mut opts);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(lock_path)
}

impl ConfigLock {
    pub(crate) fn target(&self) -> &Path {
        &self.target
    }

    /// Read the locked config (missing → "") through the guard's PINNED
    /// resolution — never re-resolving the symlink. A concurrent symlink
    /// retarget (e.g. `stow --restow` mid-install) would otherwise split a
    /// locked round across two files — merge input from the NEW target, write
    /// onto the OLD — under a lock that excludes nobody at the new path.
    pub(crate) fn read(&self) -> Result<String> {
        read_resolved(&self.target)
    }

    /// Atomic write to the locked target: temp file beside it, fsync, then
    /// rename onto it. Writing through the guard (instead of re-calling
    /// `write_config_atomic`) is what avoids the same-process flock
    /// self-deadlock — a second open description on the same lock file
    /// conflicts even within one process.
    ///
    /// The temp is created 0600 on Unix and, when the target already exists,
    /// restated to the target's exact mode BEFORE any content is written — so a
    /// user-tightened settings.json (API keys) is never widened, and a fresh
    /// file defaults tight rather than umask-default.
    pub(crate) fn write_atomic(&self, contents: &str) -> Result<()> {
        let tmp = self.target.with_added_extension("tmp");
        let at_tmp = || format!("writing {}", crate::display_path(&tmp));
        {
            let mut f = create_hardened_tmp(&tmp).with_context(at_tmp)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perms = std::fs::metadata(&self.target)
                    .map(|m| m.permissions())
                    .unwrap_or_else(|_| std::fs::Permissions::from_mode(0o600));
                f.set_permissions(perms).with_context(at_tmp)?;
            }
            f.write_all(contents.as_bytes()).with_context(at_tmp)?;
            f.sync_all().with_context(at_tmp)?;
        }
        rename_with_retry(&tmp, &self.target)
            .with_context(|| format!("replacing {}", crate::display_path(&self.target)))?;
        sync_parent_after_rename(&self.target);
        Ok(())
    }

    /// Put the locked file back as an install found it: `prior`, or no file at all.
    pub(crate) fn restore(&self, prior: Option<&str>) -> Result<()> {
        match prior {
            Some(content) => {
                // A host's failed registration may have taken the file's dir with it.
                create_parent(&self.target)?;
                self.write_atomic(content)
            }
            None => match std::fs::remove_file(&self.target) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e)
                    .with_context(|| format!("removing {}", crate::display_path(&self.target))),
                _ => Ok(()),
            },
        }
    }
}

impl Drop for ConfigLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Atomic write that follows symlinks, advisory-locked for the duration of the
/// write only — a read→merge→write round must instead take [`lock_config`]
/// before the read and write via [`ConfigLock::write_atomic`].
pub(crate) fn write_config_atomic(path: &Path, contents: &str) -> Result<()> {
    lock_config(path)?.write_atomic(contents)
}

/// The agent CLI `name`, to run in `home` and never in the folder pixtuoid is typed
/// in, whose files a CLI can load: Bun, which runs an npm-installed omp
/// (<https://unpkg.com/@oh-my-pi/pi-coding-agent@19.8.14/dist/cli.js>),
/// runs the `preload` of a `bunfig.toml` there first
/// (<https://bun.com/docs/runtime/bunfig#preload>).
pub(crate) fn agent_cli(name: &str, home: &Path) -> which::Result<std::process::Command> {
    // Looked up here, since on Windows std adds no extension but `.exe`
    // (https://doc.rust-lang.org/1.100.1/std/process/struct.Command.html#method.new), and
    // npm installs a CLI as a `.cmd`
    // (https://github.com/npm/cmd-shim/blob/v9.0.2/lib/index.js#L1-L9). `which_in`
    // resolves a relative `PATH` entry from the folder it is given
    // (https://docs.rs/which/8.0.7/which/fn.which_in.html), so it gets the one the CLI runs in.
    let program = which::which_in(name, std::env::var_os("PATH"), home)?;
    let mut command = std::process::Command::new(program);
    command.current_dir(home);
    Ok(command)
}

/// A plugin host's own CLI, through which pixtuoid registers and removes its plugin.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HostCli {
    pub(crate) command: &'static str,
}

impl HostCli {
    /// The CLI to run ([`agent_cli`]), `None` when it is not on PATH.
    pub(crate) fn find(self) -> Result<Option<std::process::Command>> {
        let Self { command } = self;
        let home = pixtuoid_core::platform::user_home_opt().ok_or_else(|| {
            home_unset(
                &format!("the home folder to run `{command}` in"),
                pixtuoid_core::platform::USER_HOME_VAR,
            )
        })?;
        Ok(agent_cli(command, &home).ok())
    }

    /// [`Self::find`], or the error that names what to do about it.
    pub(crate) fn require(self) -> Result<std::process::Command> {
        let Self { command } = self;
        self.find()?.with_context(|| {
            format!(
                "`{command}` is not on PATH; pixtuoid installs its hooks as a plugin \
                 through it — put it on PATH"
            )
        })
    }

    /// Run it with `args` and return its stdout; a non-zero exit is the error, as
    /// is a run past [`HOST_CLI_LIMIT`], which kills it.
    pub(crate) fn run(self, args: &[&std::ffi::OsStr]) -> Result<String> {
        self.run_within(args, HOST_CLI_LIMIT)
    }

    /// [`Self::run`] under `limit`.
    pub(crate) fn run_within(self, args: &[&std::ffi::OsStr], limit: Duration) -> Result<String> {
        let Self { command, .. } = self;
        let mut invocation = self.require()?;
        let cli = PathBuf::from(invocation.get_program());
        // The real CLI would register and remove plugins in the developer's own
        // CLI — a test run once did.
        #[cfg(test)]
        assert!(
            cli.starts_with(std::env::temp_dir()),
            "a test is about to run the real {} — put a fake `{command}` first on PATH",
            cli.display()
        );
        let args_text: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
        let shown = crate::strip_control_chars(&args_text.join(" "));
        invocation.args(args);
        let out = output_within(invocation, limit)
            .with_context(|| format!("running {}", crate::display_path(&cli)))?
            .with_context(|| format!("`{command} {shown}` did not finish within {limit:?}"))?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(if out.stderr.is_empty() {
                &out.stdout
            } else {
                &out.stderr
            });
            return Err(anyhow!(
                "`{command} {shown}` failed: {}",
                crate::strip_lines(said.trim(), "\n")
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// How long a child that only answers a question or raises a window may run. Far
/// past the shim's own send bound, whose clock starts only once it runs, since a
/// first launch can stall in the OS before that.
pub(crate) const SHORT_RUN_LIMIT: Duration = Duration::from_secs(5);

/// How long each run of a host CLI may take in a change to its plugins: two of
/// Claude Code's own marketplace git timeouts, a refresh and the re-clone that
/// follows its failure (`CLAUDE_CODE_PLUGIN_GIT_TIMEOUT_MS`,
/// `CLAUDE_CODE_PLUGIN_KEEP_MARKETPLACE_ON_FAILURE`:
/// <https://code.claude.com/docs/en/env-vars>), so a slow network fails in its
/// own words first.
const HOST_CLI_LIMIT: Duration = Duration::from_secs(300);

/// A run polls `try_wait`, which answers an exit and never a stop, so a stopped
/// host CLI still meets the kill.
const EXIT_POLL: Duration = Duration::from_millis(20);

/// What `cmd` says, `None` when it doesn't run or finish within
/// [`SHORT_RUN_LIMIT`]. No stream of it is the terminal: a child that inherits
/// them paints into the TUI's alternate screen, where ratatui's diffed redraw
/// leaves it, and reads the TUI's keys.
#[cfg(unix)]
pub(crate) fn child_output(cmd: &str, args: &[&str]) -> Option<std::process::Output> {
    let mut command = std::process::Command::new(cmd);
    command.args(args);
    output_within(command, SHORT_RUN_LIMIT).ok()?
}

/// `command`'s output with stdin null, or `None` past `limit`. Past it, or on an
/// error, its process group (Unix) or Job Object (Windows) is killed: a launcher
/// can leave the hung work to a child of its own.
pub(crate) fn output_within(
    command: std::process::Command,
    limit: Duration,
) -> std::io::Result<Option<std::process::Output>> {
    use std::process::Stdio;
    let deadline = std::time::Instant::now() + limit;
    let mut command = process_wrap::std::CommandWrap::from(command);
    command
        .command_mut()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    command.wrap(process_wrap::std::ProcessGroup::leader());
    #[cfg(windows)]
    command.wrap(process_wrap::std::JobObject);
    let (child, _listed) =
        spawn_listed(|| Ok(std::sync::Arc::new(std::sync::Mutex::new(command.spawn()?))))?;
    // Killed before `_listed` drops, so no error unlists a running group.
    wait_out(&child, deadline).inspect_err(|_| {
        let _ = locked(&child).start_kill();
    })
}

/// `child`'s output, or `None` once `deadline` passes, which kills it.
fn wait_out(
    child: &Shared,
    deadline: std::time::Instant,
) -> std::io::Result<Option<std::process::Output>> {
    let (stdout, stderr) = {
        let mut child = locked(child);
        (drain(child.stdout().take())?, drain(child.stderr().take())?)
    };
    let status = loop {
        // The CLI's own exit, not its Job Object's, which waits on every helper
        // it leaves running
        // (<https://github.com/watchexec/process-wrap/blob/v11.0.0/src/std/job_object.rs#L212-L231>).
        if let Some(status) = locked(child).inner_mut().try_wait()? {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let mut child = locked(child);
            child.start_kill()?;
            // Reaped, so no zombie outlives the run. Not on Windows, where
            // `kill_running` shares this lock (`locked`).
            #[cfg(unix)]
            child.wait()?;
            return Ok(None);
        }
        std::thread::sleep(EXIT_POLL);
    };
    // A grandchild holding a pipe can keep it open past the child's exit.
    let left = || deadline.saturating_duration_since(std::time::Instant::now());
    match (stdout.recv_timeout(left()), stderr.recv_timeout(left())) {
        (Ok(stdout), Ok(stderr)) => Ok(Some(std::process::Output {
            status,
            stdout: stdout?,
            stderr: stderr?,
        })),
        _ => {
            // The group can have emptied since the wait ran out.
            let _ = locked(child).start_kill();
            Ok(None)
        }
    }
}

/// A host CLI's child, which its run and, on Windows, [`kill_running`] share.
type Shared = std::sync::Arc<std::sync::Mutex<Box<dyn process_wrap::std::ChildWrapper>>>;

/// How [`kill_running`] reaches `child`, which leads its group (Unix) or sits
/// in its Job Object (Windows).
fn handle_of(child: &Shared) -> KillHandle {
    #[cfg(unix)]
    {
        locked(child).id()
    }
    #[cfg(windows)]
    {
        std::sync::Arc::clone(child)
    }
}

/// `child`, locked: [`kill_running`] takes it on Windows too, where no holder may block.
fn locked(child: &Shared) -> std::sync::MutexGuard<'_, Box<dyn process_wrap::std::ChildWrapper>> {
    child
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How [`kill_running`] reaches a running CLI: its process group, which it
/// leads, and which a terminal's Ctrl-C never reaches, since INTR signals the
/// foreground group only
/// (<https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap11.html#tag_11_01_09>).
#[cfg(unix)]
type KillHandle = u32;

/// How [`kill_running`] reaches a running CLI: its child, whose kill
/// terminates its Job Object.
#[cfg(windows)]
type KillHandle = Shared;

/// The CLIs this process runs through [`spawn_listed`].
struct Running {
    handles: Vec<KillHandle>,
    /// Set by [`kill_running`]: the process is ending, and a CLI started past
    /// it would outlive it.
    closed: bool,
}

static RUNNING: std::sync::Mutex<Running> = std::sync::Mutex::new(Running {
    handles: Vec::new(),
    closed: false,
});

fn running() -> std::sync::MutexGuard<'static, Running> {
    RUNNING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The CLI `spawn` starts, listed in [`RUNNING`] for as long as the guard
/// lives; refused once [`kill_running`] has closed the list. Spawned under its
/// lock, so no CLI starts between the kill and the close.
fn spawn_listed(
    spawn: impl FnOnce() -> std::io::Result<Shared>,
) -> std::io::Result<(Shared, Listed)> {
    // Not on Windows, where the console's Ctrl-C reaches every process
    // attached to it, the CLI's included
    // (<https://learn.microsoft.com/en-us/windows/console/ctrl-c-and-ctrl-break-signals>).
    #[cfg(unix)]
    kill_running_on_quit();
    let mut running = running();
    if running.closed {
        return Err(std::io::Error::other("pixtuoid is quitting"));
    }
    let child = spawn()?;
    let handle = handle_of(&child);
    #[cfg(unix)]
    running.handles.push(handle);
    #[cfg(windows)]
    running.handles.push(std::sync::Arc::clone(&handle));
    Ok((child, Listed(handle)))
}

/// A CLI's place in [`RUNNING`].
struct Listed(KillHandle);

impl Drop for Listed {
    fn drop(&mut self) {
        #[cfg(unix)]
        running().handles.retain(|&group| group != self.0);
        #[cfg(windows)]
        running()
            .handles
            .retain(|child| !std::sync::Arc::ptr_eq(child, &self.0));
    }
}

/// Kill every [listed](spawn_listed) CLI and list no other: once this process
/// is gone, nothing holds one to its limit.
pub(crate) fn kill_running() {
    let mut running = running();
    running.closed = true;
    #[cfg(unix)]
    for group in running
        .handles
        .iter()
        .filter_map(|&group| rustix::process::Pid::from_raw(i32::try_from(group).ok()?))
    {
        let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
    }
    #[cfg(windows)]
    for child in &running.handles {
        let _ = locked(child).start_kill();
    }
}

/// From the first call on, a quit signal [kills every running group](kill_running),
/// then ends the process by its default disposition, unless a run
/// [armed its own quit](crate::runtime::QuitArms::is_owned): it re-raises after its
/// teardown, and a signal past its arms is absorbed. Called before a group's spawn:
/// a signal landing before the arm would end the process with the group left running.
#[cfg(unix)]
fn kill_running_on_quit() {
    static ARMED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    ARMED.get_or_init(|| {
        if let Err(e) = arm_kill_running_on_quit() {
            tracing::warn!(error = %e, "a quit will leave the CLIs this process runs running");
        }
    });
}

/// [`kill_running_on_quit`]'s listener: a thread on a runtime of its own,
/// whose signal driver its handlers register with.
#[cfg(unix)]
fn arm_kill_running_on_quit() -> std::io::Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let quit = {
        let _in = runtime.enter();
        crate::runtime::QuitArms::listener()
    };
    std::thread::Builder::new()
        .name("quit-kills-clis".into())
        .spawn(move || {
            let signal = runtime.block_on(quit.signalled());
            kill_running();
            if !crate::runtime::QuitArms::is_owned() {
                signal.reraise();
            }
        })?;
    Ok(())
}

/// What `pipe` holds, read to its end on a thread of its own, so neither pipe
/// fills while the other is read or the child is waited on.
fn drain(
    pipe: Option<impl Read + Send + 'static>,
) -> std::io::Result<std::sync::mpsc::Receiver<std::io::Result<Vec<u8>>>> {
    let (done, read) = std::sync::mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        let outcome = match pipe {
            Some(mut pipe) => pipe.read_to_end(&mut bytes).map(|_| bytes),
            None => Ok(bytes),
        };
        let _ = done.send(outcome);
    })?;
    Ok(read)
}

/// The path of the bare `pixtuoid-hook` under the first absolute PATH entry that
/// holds it. A bare-name target's hook config stores the name for portability and
/// the CLI spawns hooks via PATH, so with `None` an installed hook may silently
/// never fire.
pub(crate) fn hook_on_path() -> Option<PathBuf> {
    // A hook runs in its session's current directory, under `sh`
    // (https://code.claude.com/docs/en/hooks#hook-handler-fields), so a relative PATH
    // entry that holds the shim here names another folder there. `~/bin` counts as
    // one, since bash as `sh` doesn't expand it (item 17 of
    // https://tiswww.case.edu/php/chet/bash/POSIX), macOS's 3.2 aside
    // (https://github.com/apple-oss-distributions/bash/blob/bash-144/bash-3.2/findcmd.c#L457).
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .find_map(|dir| which::which_global(dir.join(HOOK_BIN)).ok())
}

/// Follow symlink chain to the final target, even if that target doesn't exist
/// yet (stow creates the link before the dotfiles repo is fully set up).
/// `canonicalize` fails on a dangling symlink, so we walk `read_link` manually.
pub(crate) fn resolve_symlink(path: &Path) -> PathBuf {
    let mut cur = path.to_path_buf();
    for _ in 0..32 {
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => match std::fs::read_link(&cur) {
                Ok(target) => {
                    cur = if target.is_relative() {
                        cur.parent().unwrap_or(Path::new(".")).join(&target)
                    } else {
                        target
                    };
                }
                Err(_) => return cur,
            },
            _ => return cur,
        }
    }
    cur
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[cfg(unix)]
    #[test]
    fn sync_parent_opens_the_real_parent() {
        let tmp = TempDir::new().unwrap();
        sync_parent(&tmp.path().join("settings.json")).unwrap();
        assert!(
            sync_parent(&tmp.path().join("gone").join("settings.json")).is_err(),
            "a missing parent must fail the sync, not skip it"
        );
    }

    #[test]
    fn a_windows_path_hit_must_be_a_real_pe_not_a_pathext_shim() {
        let win = |p: &str| path_hit_is_native(Path::new(p), "exe");
        assert!(win(r"C:\Users\me\bin\pixtuoid-hook.exe"));
        assert!(
            win(r"C:\Users\me\bin\pixtuoid-hook.EXE"),
            "PATHEXT is case-insensitive"
        );
        for shim in [
            r"C:\Users\me\AppData\Roaming\npm\pixtuoid-hook.cmd",
            r"C:\Users\me\AppData\Roaming\npm\pixtuoid-hook.ps1",
            r"C:\Users\me\AppData\Roaming\npm\pixtuoid-hook.bat",
            r"C:\Users\me\AppData\Roaming\npm\pixtuoid-hook",
        ] {
            assert!(
                !path_hit_is_native(Path::new(shim), "exe"),
                "{shim} is not a PE — exec-form spawning can't launch it"
            );
        }
        assert!(path_hit_is_native(
            Path::new("/usr/local/bin/pixtuoid-hook"),
            ""
        ));
        assert!(path_hit_is_native(Path::new("/opt/pixtuoid-hook.sh"), ""));
    }

    #[test]
    fn resolution_refuses_a_pathext_shim_and_falls_through_to_the_exe_sibling() {
        let dir = TempDir::new().unwrap();
        let sibling = dir.path().join(hook_sibling_name());
        std::fs::write(&sibling, "").unwrap();
        let shim = dir.path().join("npm").join("pixtuoid-hook.cmd");
        let exe_dir = || Ok(dir.path().to_path_buf());

        assert_eq!(
            default_hook_binary_from(|| Some(shim.clone()), "exe", exe_dir).unwrap(),
            sibling,
            "a PATHEXT shim must never outrank the exe sibling"
        );
        assert_eq!(
            default_hook_binary_from(|| Some(shim.clone()), "", exe_dir).unwrap(),
            shim,
            "the filter must not reject anything where there is no PATHEXT"
        );

        let empty = TempDir::new().unwrap();
        let e = default_hook_binary_from(|| None, "exe", || Ok(empty.path().to_path_buf()))
            .unwrap_err()
            .to_string();
        assert!(e.contains(HOOK_OVERRIDE_ENV), "got: {e}");
    }

    #[test]
    fn the_locate_refusal_quotes_the_exe_dir_without_terminal_unsafe_chars() {
        let dir = PathBuf::from("/no/such\x1b[2J\u{202E}dir");
        let e = default_hook_binary_from(|| None, "", || Ok(dir))
            .unwrap_err()
            .to_string();
        assert!(
            !e.chars()
                .any(pixtuoid_core::source::decoder::is_terminal_unsafe),
            "{e:?}"
        );
        assert!(e.contains("/no/such[2Jdir"), "{e:?}");
    }

    #[cfg(unix)]
    fn mode_of(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn a_fresh_lock_sidecar_is_created_owner_only() {
        let dir = TempDir::new().unwrap();
        let lock_path = dir.path().join("settings.json.lock");
        drop(open_lock_sidecar(&lock_path).unwrap());
        assert_eq!(
            mode_of(&lock_path),
            0o600,
            "a fresh lock sidecar must be owner-only from the open itself"
        );
    }

    #[test]
    fn the_shim_locate_remedy_names_an_escape_hatch_the_cli_accepts() {
        use clap::Parser;
        assert!(
            crate::cli::Cli::try_parse_from(["pixtuoid", "connect", "codex", "--hook-path", "/x"])
                .is_err(),
            "if --hook-path is ever re-added, revisit this remedy wording"
        );
        assert!(SHIM_LOCATE_REMEDY.contains(HOOK_OVERRIDE_ENV));
        assert!(!SHIM_LOCATE_REMEDY.contains("--hook-path"));
    }

    #[test]
    fn the_shim_locate_remedy_names_cargo_alone() {
        assert!(SHIM_LOCATE_REMEDY.contains(&format!("cargo install {HOOK_BIN}")));
        for channel in ["brew", "npm"] {
            assert!(
                !SHIM_LOCATE_REMEDY.contains(channel),
                "{channel}: every packaged install ships the shim; only cargo needs it named \
                 (docs/CONFIGURATION.md)"
            );
        }
    }

    #[test]
    fn expand_tilde_home_some_expands_leading_tilde_only() {
        let home = Path::new("/home/u");
        // Expected paths are built via `join`, never a hardcoded `/`: the
        // comparison must stay structural to hold on Windows too.
        assert_eq!(expand_tilde(Path::new("~"), Some(home)), home.to_path_buf());
        assert_eq!(
            expand_tilde(Path::new("~/claw"), Some(home)),
            home.join("claw")
        );
        assert_eq!(
            expand_tilde(Path::new(r"~\claw"), Some(home)),
            home.join("claw")
        );
        assert_eq!(
            expand_tilde(Path::new("  ~/claw  "), Some(home)),
            home.join("claw")
        );
        assert_eq!(
            expand_tilde(Path::new("~foo"), Some(home)),
            PathBuf::from("~foo")
        );
        assert_eq!(
            expand_tilde(Path::new("~user/p"), Some(home)),
            PathBuf::from("~user/p")
        );
        assert_eq!(
            expand_tilde(Path::new("rel/~/x"), Some(home)),
            PathBuf::from("rel/~/x")
        );
        assert_eq!(
            expand_tilde(Path::new("/abs/x"), Some(home)),
            PathBuf::from("/abs/x")
        );
    }

    #[test]
    fn expand_tilde_home_none_trims_only_never_expands() {
        assert_eq!(
            expand_tilde(Path::new("  /abs/x  "), None),
            PathBuf::from("/abs/x")
        );
        assert_eq!(
            expand_tilde(Path::new("~/claw"), None),
            PathBuf::from("~/claw")
        );
        assert_eq!(expand_tilde(Path::new("~"), None), PathBuf::from("~"));
    }

    #[test]
    fn nonempty_abs_env_requires_an_absolute_path() {
        const KEY: &str = "PIXTUOID_TEST_NONEMPTY_ABS_ENV";
        for unset in ["", "   ", "rel/x", "~/x"] {
            temp_env::with_var(KEY, Some(unset), || {
                assert_eq!(nonempty_abs_env(KEY), None, "{unset:?} must read as unset");
            });
        }
        // A leading-slash path is NOT absolute on Windows (no drive prefix).
        let abs = if cfg!(windows) { "C:/abs/x" } else { "/abs/x" };
        temp_env::with_var(KEY, Some(abs), || {
            assert_eq!(nonempty_abs_env(KEY), Some(PathBuf::from(abs)));
        });
        temp_env::with_var_unset(KEY, || {
            assert_eq!(nonempty_abs_env(KEY), None, "a missing var is unset");
        });
    }

    #[test]
    fn rename_with_retry_moves_file() {
        let dir = TempDir::new().unwrap();
        let from = dir.path().join("src.tmp");
        let to = dir.path().join("dst.json");
        std::fs::write(&from, "hello").unwrap();
        rename_with_retry(&from, &to).unwrap();
        assert!(!from.exists());
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "hello");
    }

    #[test]
    fn a_rename_retries_through_its_last_attempt_and_no_further() {
        for fails in [0, RENAME_ATTEMPTS - 1, RENAME_ATTEMPTS] {
            let tries = (fails + 1).min(RENAME_ATTEMPTS);
            let (mut calls, mut slept) = (0, Vec::new());
            let out = bounded_retry(
                || {
                    calls += 1;
                    if calls > fails {
                        Ok(())
                    } else {
                        Err(std::io::ErrorKind::PermissionDenied.into())
                    }
                },
                |pause| slept.push(pause),
            );
            assert_eq!(out.is_ok(), fails < RENAME_ATTEMPTS, "{fails} failures");
            assert_eq!(calls, tries, "{fails} failures");
            let pauses = usize::try_from(tries - 1).unwrap();
            assert_eq!(slept, vec![RENAME_RETRY_SLEEP; pauses], "{fails} failures");
        }
    }

    /// A bare "Permission denied" leaves the user guessing between the CLI's
    /// config, its lock and its temp file.
    #[test]
    fn each_failing_write_step_names_its_file() {
        let dir = TempDir::new().unwrap();
        let chain = |r: Result<()>| format!("{:#}", r.unwrap_err());
        let names = |err: &str, step: &str, p: &Path| {
            assert!(err.contains(&format!("{step} {}", p.display())), "{err}");
        };
        // A file where a directory must go, and directories where files must go.
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        let parent = file.join("sub");
        let err = chain(lock_config(&parent.join("c.json")).map(drop));
        names(&err, "creating", &parent);
        let locked = dir.path().join("locked.json");
        std::fs::create_dir(locked.with_added_extension("lock")).unwrap();
        let err = chain(lock_config(&locked).map(drop));
        names(&err, "opening", &locked.with_added_extension("lock"));
        let tmp = dir.path().join("tmp.json");
        std::fs::create_dir(tmp.with_added_extension("tmp")).unwrap();
        let err = chain(lock_config(&tmp).unwrap().write_atomic("{}"));
        names(&err, "writing", &tmp.with_added_extension("tmp"));
        let target = dir.path().join("dir.json");
        std::fs::create_dir_all(target.join("kept")).unwrap();
        let guard = lock_config(&target).unwrap();
        names(&chain(guard.read().map(drop)), "reading", &target);
        names(&chain(guard.write_atomic("{}")), "replacing", &target);
        names(&chain(guard.restore(None)), "removing", &target);
    }

    /// A host's failed registration may already have removed the file the undo removes.
    #[test]
    fn restoring_no_file_removes_it_and_accepts_one_already_gone() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("hooks.json");
        let guard = lock_config(&target).unwrap();
        guard.write_atomic("{}").unwrap();
        guard.restore(None).unwrap();
        assert!(!target.exists());
        guard.restore(None).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn lock_config_refuses_a_symlinked_lock_file() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("settings.json");
        std::fs::write(&target, "{}").unwrap();
        let lock_path = target.with_added_extension("lock");
        let decoy = dir.path().join("decoy");
        std::fs::write(&decoy, "x").unwrap();
        std::os::unix::fs::symlink(&decoy, &lock_path).unwrap();
        assert!(
            lock_config(&target).is_err(),
            "a symlinked <target>.lock must be refused, not followed"
        );
    }

    #[test]
    fn resolve_symlink_regular_file_returns_as_is() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("plain.json");
        std::fs::write(&file, "{}").unwrap();
        assert_eq!(resolve_symlink(&file), file);
    }

    #[test]
    fn resolve_symlink_nonexistent_returns_as_is() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("missing");
        assert_eq!(resolve_symlink(&path), path);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_symlink_follows_single_hop() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("real.json");
        std::fs::write(&target, "{}").unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(resolve_symlink(&link), target);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_symlink_follows_chain() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("real.json");
        std::fs::write(&target, "{}").unwrap();
        let mid = dir.path().join("mid.json");
        std::os::unix::fs::symlink(&target, &mid).unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&mid, &link).unwrap();
        assert_eq!(resolve_symlink(&link), target);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_symlink_dangling_returns_target() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("nonexistent.json");
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(resolve_symlink(&link), target);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_symlink_relative_target() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        let target = sub.join("real.json");
        std::fs::write(&target, "{}").unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(Path::new("sub/real.json"), &link).unwrap();
        let resolved = resolve_symlink(&link);
        assert_eq!(
            std::fs::canonicalize(&resolved).unwrap(),
            std::fs::canonicalize(&target).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_symlink_cycle_terminates_after_budget() {
        // A 2-node cycle a→b→a: lstat + readlink both succeed on every hop
        // without following, so only the hop budget stops the walk.
        let dir = TempDir::new().unwrap();
        let a = dir.path().join("a.link");
        let b = dir.path().join("b.link");
        std::os::unix::fs::symlink(&b, &a).unwrap();
        std::os::unix::fs::symlink(&a, &b).unwrap();
        let resolved = resolve_symlink(&a);
        assert!(resolved == a || resolved == b, "got {resolved:?}");
    }

    #[test]
    fn read_config_missing_returns_empty_string() {
        let dir = TempDir::new().unwrap();
        assert_eq!(read_config(&dir.path().join("nope.json")).unwrap(), "");
    }

    /// Only a missing file is an absent config.
    #[cfg(unix)]
    #[test]
    fn a_config_nobody_can_look_at_is_an_error() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, "").unwrap();
        let p = file.join("config.json");
        let err = read_config(&p).unwrap_err().to_string();
        assert_eq!(err, format!("reading {}", p.display()));
        assert!(crate::install::target::config_present(&p));
    }

    #[test]
    fn read_config_drops_a_byte_order_mark() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("bom.json");
        std::fs::write(&p, "\u{feff}{}").unwrap();
        assert_eq!(read_config(&p).unwrap(), "{}");
    }

    #[test]
    fn read_config_empty_file_returns_empty_string() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("empty.json");
        std::fs::write(&p, "").unwrap();
        assert_eq!(read_config(&p).unwrap(), "");
    }

    #[test]
    fn read_config_returns_the_files_text() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("c.toml");
        std::fs::write(&p, "a = 1\n").unwrap();
        assert_eq!(read_config(&p).unwrap(), "a = 1\n");
    }

    #[cfg(unix)]
    #[test]
    fn write_config_atomic_through_symlink_preserves_link() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("real.json");
        std::fs::write(&target, "{}").unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write_config_atomic(&link, "{\"a\":1}").unwrap();
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{\"a\":1}");
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_refuses_a_symlink_planted_at_the_tmp() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("settings.json");
        std::fs::write(&target, "{}").unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "PRECIOUS").unwrap();
        std::os::unix::fs::symlink(&victim, target.with_added_extension("tmp")).unwrap();

        lock_config(&target)
            .unwrap()
            .write_atomic("{\"hooks\":{}}")
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "PRECIOUS",
            "the planted symlink must not be followed — victim untouched"
        );
        assert!(
            std::fs::read_to_string(&target).unwrap().contains("hooks"),
            "the real target still receives the write (the .tmp symlink was reclaimed)"
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_atomic_refuses_a_hardlink_planted_at_the_tmp() {
        // O_NOFOLLOW ignores HARDLINKS — O_EXCL is what covers this one.
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("settings.json");
        std::fs::write(&target, "{}").unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "PRECIOUS").unwrap();
        std::fs::hard_link(&victim, target.with_added_extension("tmp")).unwrap();

        lock_config(&target)
            .unwrap()
            .write_atomic("{\"hooks\":{}}")
            .unwrap();

        assert_eq!(
            std::fs::read_to_string(&victim).unwrap(),
            "PRECIOUS",
            "O_EXCL must reclaim the hardlink, not write through it — victim untouched"
        );
    }

    #[test]
    fn lock_config_excludes_a_second_locker_until_dropped() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("settings.json");
        let guard = lock_config(&p).unwrap();
        let err = lock_config(&p).expect_err("a second lock on the same config must fail");
        assert!(err.downcast_ref::<ConfigBusy>().is_some(), "{err:#}");
        drop(guard);
        lock_config(&p).expect("the lock is released when the guard drops");
    }

    /// The lock's own error names only the contention; only a change the
    /// user asked for adds that asking again works, which a caller that
    /// retries on its own must not say.
    #[test]
    fn a_busy_config_names_its_holder_and_only_the_asker_hears_retry() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("settings.json");
        let _guard = lock_config(&p).unwrap();
        let err = lock_config(&p).unwrap_err();
        let busy = format!("another pixtuoid is changing {}", p.display());
        assert_eq!(format!("{err:#}"), busy);
        let err = err.context("saving");
        assert_eq!(
            failure_reason(&err),
            format!(
                "saving: another pixtuoid is changing {}; try again once it finishes",
                p.display()
            )
        );
        assert_eq!(failure_reason(&anyhow!("boom")), "boom");
    }

    #[test]
    fn write_atomic_under_a_held_guard_does_not_self_deadlock() {
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("settings.json");
        let guard = lock_config(&p).unwrap();
        guard.write_atomic("{\"a\":1}").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{\"a\":1}");
    }

    #[test]
    fn lock_config_creates_missing_parent_dir() {
        // Every other lock_config test pre-creates the parent (the TempDir root),
        // so this is the only one that fails if the create_dir_all is dropped.
        let dir = TempDir::new().unwrap();
        let parent = dir.path().join("sub/nested");
        assert!(!parent.exists(), "precondition: parent must not exist yet");
        let p = parent.join("settings.json");
        let _guard = lock_config(&p).expect("lock_config must create the missing parent");
        assert!(parent.is_dir(), "the missing parent chain was created");
    }

    #[cfg(unix)]
    #[test]
    fn lock_config_resolves_symlinks_to_the_real_target() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("real.json");
        std::fs::write(&target, "{}").unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let guard = lock_config(&link).unwrap();
        assert_eq!(guard.target(), target);
        assert!(dir.path().join("real.json.lock").exists());
        assert!(lock_config(&target).is_err(), "same lock via either path");
    }

    #[cfg(unix)]
    #[test]
    fn config_lock_read_pins_the_lock_time_resolution() {
        let dir = TempDir::new().unwrap();
        let old = dir.path().join("old.json");
        std::fs::write(&old, "old-content").unwrap();
        let new = dir.path().join("new.json");
        std::fs::write(&new, "new-content").unwrap();
        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&old, &link).unwrap();

        let guard = lock_config(&link).unwrap();
        // The concurrent retarget lands inside the locked round.
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&new, &link).unwrap();

        assert_eq!(
            guard.read().unwrap(),
            "old-content",
            "the read is pinned to the lock-time target"
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_config_atomic_preserves_target_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(&p, "{}").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();

        write_config_atomic(&p, "{\"a\":1}").unwrap();

        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o640,
            "a rewrite keeps the mode the user gave settings.json"
        );
    }

    #[cfg(unix)]
    #[test]
    fn write_config_atomic_creates_new_files_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("settings.json");

        write_config_atomic(&p, "{}").unwrap();

        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "settings.json can carry API keys — a fresh file defaults tight"
        );
    }

    /// Linux only: APFS refuses such a name
    /// (<https://developer.apple.com/library/archive/documentation/FileManagement/Conceptual/APFS_Guide/FAQ/FAQ.html>).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_config_under_a_home_that_is_not_utf8_is_written() {
        use std::os::unix::ffi::OsStrExt;
        let dir = TempDir::new().unwrap();
        let home = dir.path().join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
        std::fs::create_dir(&home).unwrap();
        let p = home.join("config.local.toml");
        write_config_atomic(&p, "a = 1").unwrap();
        assert_eq!(read_config(&p).unwrap(), "a = 1");
    }

    #[test]
    fn default_hook_binary_sibling_appends_exe_suffix() {
        // Pin the per-platform LITERAL; re-computing via EXE_SUFFIX would be
        // tautological.
        #[cfg(unix)]
        assert_eq!(hook_sibling_name(), "pixtuoid-hook");
        #[cfg(windows)]
        assert_eq!(hook_sibling_name(), "pixtuoid-hook.exe");
    }

    const FAKE: HostCli = HostCli {
        command: "pixtuoid-fake-cli",
    };

    /// [`FAKE`] first on PATH, as `unix` under `sh` or `windows` under `cmd`, run in
    /// a home of its own.
    fn with_fake<R>(unix: &str, windows: &str, f: impl FnOnce() -> R) -> R {
        let dir = TempDir::new().unwrap();
        let unix = format!("#!/bin/sh\n{unix}\n");
        let windows = format!("@echo off\r\n{windows}\r\n");
        let fake = [(FAKE.command, unix.as_str(), windows.as_str())];
        let path = crate::install::tests::fake_on_path(dir.path(), &fake);
        let home = dir.path().as_os_str();
        temp_env::with_vars(
            [
                ("PATH", Some(path.as_os_str())),
                ("HOME", Some(home)),
                ("USERPROFILE", Some(home)),
            ],
            f,
        )
    }

    /// Past the limit's own wait, room for a loaded machine to spawn and kill.
    const SLACK: Duration = Duration::from_secs(4);
    const LIMIT: Duration = Duration::from_secs(1);
    /// How long a fake hangs: past the limit and its slack, so a run that waits
    /// it out fails.
    const HANG: Duration = Duration::from_secs(10);

    /// A run past `LIMIT`, how long it took, and what it said.
    fn timed_out(unix: &str, windows: &str) -> (Duration, String) {
        let started = std::time::Instant::now();
        let arg: &std::ffi::OsStr = "hang".as_ref();
        let err = with_fake(unix, windows, || FAKE.run_within(&[arg], LIMIT)).unwrap_err();
        (started.elapsed(), format!("{err:#}"))
    }

    #[test]
    fn a_hung_cli_is_killed_at_the_limit_and_named() {
        let secs = HANG.as_secs();
        let (took, err) = timed_out(
            &format!("exec sleep {secs}"),
            &format!("ping -n {} 127.0.0.1 >nul 2>nul", secs + 1),
        );
        assert!(took < LIMIT + SLACK, "{took:?}");
        assert!(
            err.contains("`pixtuoid-fake-cli hang` did not finish within"),
            "{err}"
        );
    }

    /// Whether `pid` is gone, reaped included, within [`SLACK`]: `kill -0` asks.
    #[cfg(unix)]
    fn gone(pid: &str) -> bool {
        pixtuoid_core::harness::wait_until("its end", SLACK, || {
            std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .map(|lives| !lives.success())
        })
        .is_ok()
    }

    /// The child, which writes its pid where its argument says, ends with the
    /// run whether it hangs or stops, and a stop panics nothing. `$$` and
    /// `kill -0` are unix's; Windows has the test above.
    #[cfg(unix)]
    #[test]
    fn a_hung_or_stopped_cli_is_killed_and_reaped() {
        for then in [
            format!("exec sleep {}", HANG.as_secs()),
            "kill -STOP $$".into(),
        ] {
            let dir = TempDir::new().unwrap();
            let pid_file = dir.path().join("pid");
            let started = std::time::Instant::now();
            let err = with_fake(&format!("echo $$ > \"$1\"\n{then}"), "", || {
                FAKE.run_within(&[pid_file.as_os_str()], LIMIT)
            })
            .unwrap_err();
            assert!(started.elapsed() < LIMIT + SLACK, "{then}");
            assert!(
                format!("{err:#}").contains("did not finish within"),
                "{then}"
            );
            let pid = std::fs::read_to_string(&pid_file).unwrap();
            assert!(gone(pid.trim()), "{then}: the child outlived the run");
        }
    }

    /// A `sh` fake's background `sleep` holds the run's pipes, and the limit's
    /// kill takes it with its group.
    #[cfg(unix)]
    #[test]
    fn a_grandchild_holding_the_pipes_cannot_hold_the_run_past_its_limit() {
        let secs = HANG.as_secs();
        for then in [format!("exec sleep {secs}"), "exit 0".to_owned()] {
            let dir = TempDir::new().unwrap();
            let sleeper = dir.path().join("sleeper");
            let started = std::time::Instant::now();
            let err = with_fake(
                &format!("sleep {secs} &\necho $! > \"$1\"\n{then}"),
                "",
                || FAKE.run_within(&[sleeper.as_os_str()], LIMIT),
            )
            .unwrap_err();
            assert!(started.elapsed() < LIMIT + SLACK, "{then}");
            assert!(
                format!("{err:#}").contains("did not finish within"),
                "{then}: {err:#}"
            );
            let pid = std::fs::read_to_string(&sleeper).unwrap();
            assert!(gone(pid.trim()), "{then}: the sleeper outlived the run");
        }
    }

    /// A CLI that leaves a helper running, the pipes not held, is done when it
    /// exits: the helper is not the run's to wait out.
    #[test]
    fn a_cli_is_done_when_it_exits_whatever_it_leaves_running() {
        use crate::install::tests::{LEAVE_RUNNING_DEADLINE, leave_running};
        let (unix, windows) = leave_running();
        let out = with_fake(
            &format!("{unix}\necho done"),
            &format!("{windows}\r\necho done"),
            || FAKE.run_within(&[], LEAVE_RUNNING_DEADLINE),
        )
        .unwrap();
        assert!(out.contains("done"), "{out}");
    }

    /// A quit's kill takes a running CLI's whole group or Job Object: the run
    /// ends at once, with the launcher and what it started gone.
    #[test]
    fn kill_running_takes_a_running_clis_group() {
        let dir = TempDir::new().unwrap();
        let (launcher, sleeper) = (dir.path().join("launcher"), dir.path().join("sleeper"));
        let written = |at: &std::path::Path| {
            std::fs::read_to_string(at).is_ok_and(|mark| !mark.trim().is_empty())
        };
        let secs = HANG.as_secs();
        let unix = format!("echo $$ > \"$1\"\nsleep {secs} &\necho $! > \"$2\"\nwait");
        // Opinion, unverified on a Windows host here: `cmd` starts `ping` with the
        // batch's inherited pipes, so only the Job Object's kill ends the run in time.
        // Its markers land before `ping` starts, so the wait proves only `cmd` is up.
        let windows = format!(
            "echo up> \"%~1\"\r\necho up> \"%~2\"\r\nping -n {} 127.0.0.1",
            secs + 1
        );
        with_fake(&unix, &windows, || {
            std::thread::scope(|scope| {
                let run = scope
                    .spawn(|| FAKE.run_within(&[launcher.as_os_str(), sleeper.as_os_str()], HANG));
                pixtuoid_core::harness::wait_until("both markers", SLACK, || {
                    Ok(written(&launcher) && written(&sleeper))
                })
                .expect("the fake comes up");
                let killed = std::time::Instant::now();
                kill_running();
                let _ = run.join().expect("the run ends");
                let took = killed.elapsed();
                assert!(took < SLACK, "the run outlived the kill by {took:?}");
            });
        });
        #[cfg(unix)]
        for at in [&launcher, &sleeper] {
            let pid = std::fs::read_to_string(at).unwrap();
            assert!(gone(pid.trim()), "{} outlived the kill", at.display());
        }
    }

    /// A run that ends takes only itself off the list, so a quit's kill still
    /// reaches every run going and no group or job it no longer owns.
    #[test]
    fn a_finished_run_leaves_the_running_list() {
        let hang = std::ffi::OsStr::new("hang");
        let none: [&std::ffi::OsStr; 0] = [];
        let secs = HANG.as_secs();
        with_fake(
            &format!("[ \"$1\" = hang ] && exec sleep {secs}\necho done"),
            &format!(
                "if \"%~1\"==\"hang\" ping -n {} 127.0.0.1 >nul\r\necho done",
                secs + 1
            ),
            || {
                std::thread::scope(|scope| {
                    let held = scope.spawn(|| FAKE.run_within(&[hang], HANG));
                    pixtuoid_core::harness::wait_until("the hung run listed", SLACK, || {
                        Ok(running().handles.len() == 1)
                    })
                    .expect("the hung run is listed");
                    let out = FAKE.run(&none).unwrap();
                    assert!(out.contains("done"), "{out}");
                    assert_eq!(
                        running().handles.len(),
                        1,
                        "the finished run did not leave the list alone"
                    );
                    let killed = std::time::Instant::now();
                    kill_running();
                    let _ = held.join().expect("the hung run ends");
                    let took = killed.elapsed();
                    assert!(
                        took < SLACK,
                        "the kill missed the hung run: it ended {took:?} later"
                    );
                });
            },
        );
    }

    /// A quit's kill waits for a spawn in flight, then takes the CLI it listed:
    /// the list's lock spans the spawn.
    #[test]
    fn a_quit_during_a_spawn_kills_the_cli_it_lists() {
        /// Far past a kill's own time when nothing holds the list's lock.
        const AHEAD: Duration = Duration::from_millis(200);
        let (started, spawning) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let spawner = std::thread::spawn(move || {
            spawn_listed(|| {
                let _ = started.send(());
                let _ = held.recv();
                #[cfg(unix)]
                let hangs = {
                    let mut sleep = std::process::Command::new("sleep");
                    sleep.arg(HANG.as_secs().to_string());
                    sleep
                };
                #[cfg(windows)]
                let hangs = {
                    let mut ping = std::process::Command::new("ping");
                    ping.args(["-n", &HANG.as_secs().to_string(), "127.0.0.1"]);
                    ping
                };
                let mut command = process_wrap::std::CommandWrap::from(hangs);
                command.command_mut().stdout(std::process::Stdio::null());
                #[cfg(unix)]
                command.wrap(process_wrap::std::ProcessGroup::leader());
                #[cfg(windows)]
                command.wrap(process_wrap::std::JobObject);
                Ok(std::sync::Arc::new(std::sync::Mutex::new(command.spawn()?)))
            })
        });
        spawning.recv().expect("the spawn begins");
        let killer = std::thread::spawn(kill_running);
        let waited = std::time::Instant::now();
        while !killer.is_finished() && waited.elapsed() < AHEAD {
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = release.send(());
        let (child, _listed) = spawner.join().expect("the spawner").expect("the spawn");
        killer.join().expect("the kill");
        let ended = pixtuoid_core::harness::wait_until("the listed CLI's end", SLACK, || {
            Ok(locked(&child).try_wait()?.is_some())
        });
        let _ = locked(&child).start_kill();
        ended.expect("the kill missed the CLI its spawn listed");
    }

    /// A quit's kill closes the way to new CLIs: one asked to run past it never
    /// starts, so none outlives the process.
    #[test]
    fn no_cli_starts_once_a_quit_has_killed_the_running() {
        kill_running();
        let mut spawned = false;
        let refused = spawn_listed(|| {
            spawned = true;
            Err(std::io::Error::other("no CLI to spawn"))
        });
        assert!(
            refused.is_err() && !spawned,
            "a CLI was spawned past the quit"
        );
        let err = with_fake("exit 0", "exit /b 0", || FAKE.run_within(&[], LIMIT)).unwrap_err();
        assert!(
            format!("{err:#}").contains("pixtuoid is quitting"),
            "{err:#}"
        );
    }

    /// More than a pipe holds, so a run that waits before it reads never ends.
    #[test]
    fn a_chatty_cli_is_read_whole() {
        const LINES: usize = 4096;
        let line = "x".repeat(63);
        let out = with_fake(
            &format!("yes {line} | head -n {LINES}"),
            &format!("for /l %%i in (1,1,{LINES}) do @echo {line}"),
            || FAKE.run(&[]),
        )
        .unwrap();
        assert_eq!(out.lines().count(), LINES);
        assert!(out.lines().all(|l| l.trim_end() == line));
    }

    #[test]
    fn a_cli_runs_in_the_home_folder() {
        let home = TempDir::new().unwrap();
        let at = Some(home.path().as_os_str());
        let out = with_fake("pwd -P", "cd", || {
            temp_env::with_vars([("HOME", at), ("USERPROFILE", at)], || FAKE.run(&[]))
        })
        .unwrap();
        assert_eq!(
            std::fs::canonicalize(out.trim()).unwrap(),
            std::fs::canonicalize(home.path()).unwrap()
        );
    }

    #[test]
    fn a_failed_cli_keeps_its_error() {
        let arg: &std::ffi::OsStr = "fail".as_ref();
        let err = with_fake(
            "echo boom >&2\nexit 3",
            "echo boom 1>&2\r\nexit /b 3",
            || FAKE.run(&[arg]),
        )
        .unwrap_err();
        assert_eq!(format!("{err:#}"), "`pixtuoid-fake-cli fail` failed: boom");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_clis_error_strips_what_it_quotes() {
        let arg: &std::ffi::OsStr = "\u{1b}[31mfail".as_ref();
        let err = with_fake("echo \"boom $1\" >&2\nexit 3", "", || FAKE.run(&[arg])).unwrap_err();
        assert_eq!(
            format!("{err:#}"),
            "`pixtuoid-fake-cli [31mfail` failed: boom [31mfail"
        );
    }
}
