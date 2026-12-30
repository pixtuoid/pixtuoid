//! What the capture rig asks of the host: the sandbox its CLIs run in, a stdin
//! that stops a daemon, a known folder as the shell resolves it, a directory no
//! other local user can write into, whether this process owns a path, a lock on
//! a file it owns, a removal that waits out a process holding the tree, and
//! whether a registry key exists.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::harness::hermetic::{PerOs, Step};
#[cfg(feature = "native")]
use crate::harness::tap::Endpoint;
#[cfg(windows)]
use crate::win32::nul_terminated;

/// A Windows known folder, resolved by the shell: a variable the sandbox sets
/// cannot move it, but an environment cleared of the host's leaves it unresolved.
#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KnownFolder {
    /// `FOLDERID_ProgramData`.
    ProgramData,
    /// `FOLDERID_Profile`, the Windows home
    /// [`dirs_home_dir`](crate::platform::dirs_home_dir) resolves.
    Profile,
}

#[cfg(any(windows, test))]
impl KnownFolder {
    /// Every known folder a
    /// [`system_config`](crate::harness::hermetic::Profile::system_config) row
    /// may name.
    pub(crate) const ALL: [Self; 2] = [Self::ProgramData, Self::Profile];

    /// How a [`system_config`](crate::harness::hermetic::Profile::system_config)
    /// row spells it.
    pub(crate) const fn placeholder(self) -> &'static str {
        match self {
            Self::ProgramData => "{FOLDERID_ProgramData}",
            Self::Profile => "{FOLDERID_Profile}",
        }
    }
}

/// Every home a CLI or pixtuoid may resolve, each a directory of a sandbox. All
/// are set on every platform: a variable no reader there reads is inert.
pub const SANDBOX_HOMES: &[(&str, &str)] = &[
    // At `homes/HOME`, as each per-CLI home sits at `homes/<VAR>`, never at
    // `home`: a path a CLI writes under it rides the bytes, and the identity
    // scan reads any `/home/<name>` as a person's.
    ("HOME", "homes/HOME"),
    ("USERPROFILE", "homes/HOME"),
    ("APPDATA", "homes/HOME/AppData/Roaming"),
    ("LOCALAPPDATA", "homes/HOME/AppData/Local"),
    // Each at its default under the home: reasonix refuses to link a
    // plugin from outside it
    // (`internal/ext/installsource/plugin_package.go:480-481` at v2.39.0).
    ("XDG_CONFIG_HOME", "homes/HOME/.config"),
    ("XDG_DATA_HOME", "homes/HOME/.local/share"),
    ("XDG_STATE_HOME", "homes/HOME/.local/state"),
    ("XDG_CACHE_HOME", "homes/HOME/.cache"),
];

/// The variables a sandboxed CLI inherits from the host, with each platform's
/// own in [`PLATFORM_INHERITED`]: everything else is cleared, so neither an
/// operator's provider key nor a home override of theirs (`CLAUDE_CONFIG_DIR`)
/// reaches a CLI the sandbox runs.
pub(crate) const INHERITED_EVERYWHERE: &[&str] = &[
    "PATH",
    // `hermes plugins enable` syncs its venv with uv
    // (https://github.com/NousResearch/hermes-agent/blob/v1.0.8/pm/install.py#L1098),
    // which trusts a proxy's own CA through this
    // (https://docs.astral.sh/uv/reference/environment/#ssl_cert_file).
    "SSL_CERT_FILE",
];
/// [`INHERITED_EVERYWHERE`]'s per-platform part.
pub(crate) const PLATFORM_INHERITED: PerOs<&[&str]> = PerOs {
    unix: &[
        "LANG", "LC_ALL", "TERM", "TMPDIR", "SHELL", "USER", "LOGNAME",
    ],
    windows: &[
        // `connect` finds a CLI's `.cmd` through `which`, which reads it
        // (`which-8.0.6/src/finder.rs:277`).
        "PATHEXT",
        // "In order to run a side-by-side assembly the specified env must
        // include a valid %SystemRoot%" (https://docs.python.org/3.14/library/subprocess.html#popen-constructor).
        "SystemRoot",
        // A CLI's shell: Node falls back to `cmd.exe` without it
        // (https://nodejs.org/docs/v26.14.0/api/child_process.html#default-windows-shell).
        "ComSpec",
        // TMPDIR's twins: GetTempPath reads TMP, then TEMP, then
        // USERPROFILE, a sandbox home (https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-gettemppath2w#remarks).
        "TMP",
        "TEMP",
    ],
};

/// Every variable a sandboxed CLI inherits on this platform.
pub fn inherited() -> impl Iterator<Item = &'static str> {
    INHERITED_EVERYWHERE
        .iter()
        .chain(PLATFORM_INHERITED.here().iter())
        .copied()
}

/// The environment of one sandbox, which the hermetic tier runs its CLI in: the
/// host's cleared to what [`inherited`] keeps, its zone UTC, and every home a
/// CLI or pixtuoid resolves pointing into the sandbox's directory, so nothing
/// reads or writes the operator's.
#[derive(Debug, Clone)]
pub struct SandboxEnv(Vec<(String, OsString)>);

impl SandboxEnv {
    /// `dir`'s, with `path_first` ahead of the host's `PATH`, and each of
    /// [`SANDBOX_HOMES`] and `home_vars` a directory in `dir`.
    ///
    /// # Errors
    ///
    /// If a home cannot be created, or `PATH` joined.
    pub fn new<'a>(
        dir: &Path,
        home_vars: impl IntoIterator<Item = &'a str>,
        path_first: &[&Path],
    ) -> std::io::Result<Self> {
        let at = |rel: &str| -> std::io::Result<OsString> {
            let d = dir.join(rel);
            std::fs::create_dir_all(&d)?;
            Ok(d.into())
        };
        let mut env: Vec<(String, OsString)> = inherited()
            .filter(|k| *k != "PATH")
            .filter_map(|k| std::env::var_os(k).map(|v| (k.to_owned(), v)))
            .collect();
        let host_path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            path_first
                .iter()
                .map(|p| p.to_path_buf())
                .chain(std::env::split_paths(&host_path)),
        )
        .map_err(std::io::Error::other)?;
        env.push(("PATH".into(), path));
        // The recorder keeps a run clear of UTC midnight, so a CLI's local one must
        // be the same.
        env.push(("TZ".into(), "UTC".into()));
        for (var, rel) in SANDBOX_HOMES {
            env.push(((*var).into(), at(rel)?));
        }
        for var in home_vars {
            env.push((var.into(), at(&format!("homes/{var}"))?));
        }
        Ok(Self(env))
    }

    /// Sets `key` for every child, over any earlier value.
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<OsString>) {
        self.0.push((key.into(), value.into()));
    }

    /// `key`'s value, the last one set.
    pub fn var_os(&self, key: &str) -> Option<&OsString> {
        self.0.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// A child of the sandbox. Its stdin is empty: `opencode run` reads a
    /// piped stdin to its end
    /// (<https://github.com/anomalyco/opencode/blob/v2.4.2/packages/cli/src/util/io.ts#L14-L16>),
    /// so an inherited one that never closes hangs the run.
    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut c = Command::new(program);
        c.env_clear()
            .envs(self.0.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null());
        c
    }
}

/// `name`, built into the directory two above the running example, which is
/// its profile's: never one off `PATH`, which would pass with none of the
/// change under test in it.
///
/// # Errors
///
/// If it is not built there.
pub fn built(name: &str) -> std::io::Result<PathBuf> {
    let me = std::env::current_exe()?;
    let at = me
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| std::io::Error::other("an example sits two below its target dir"))?
        .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    if at.is_file() {
        Ok(at)
    } else {
        Err(std::io::Error::other(format!(
            "{} is not built — its `just` recipe builds it",
            at.display()
        )))
    }
}

/// `dir` made afresh, holding `shim`: Unix links it, and Windows, where a
/// symlink needs privilege, copies it. The shim runs once there, at no
/// endpoint, so no run's first hook is a cold exec of a new file: a CLI lost
/// its first payload behind one.
///
/// # Errors
///
/// If `dir` cannot be made, or the shim placed or run.
#[cfg(feature = "native")]
pub fn warmed_shim_dir(dir: &Path, shim: &Path) -> std::io::Result<()> {
    remove_dir_if_present(dir)?;
    std::fs::create_dir_all(dir)?;
    let name = shim
        .file_name()
        .ok_or_else(|| std::io::Error::other("the shim has no file name"))?;
    let placed = dir.join(name);
    #[cfg(unix)]
    std::os::unix::fs::symlink(shim, &placed)?;
    #[cfg(windows)]
    std::fs::copy(shim, &placed)?;
    let mut warm = Command::new(&placed)
        .env_clear()
        .envs(inherited().filter_map(|k| std::env::var_os(k).map(|v| (k, v))))
        .env(Endpoint::ENV, dir.join("nothing-listens"))
        .stdin(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = warm.stdin.take() {
        stdin.write_all(b"{}")?;
    }
    warm.wait()?;
    Ok(())
}

/// `source` connected in `env` by `pixtuoid`, its `--json` rows written to
/// `log`.
///
/// # Errors
///
/// If it cannot run, or no row says it connected.
pub fn connect(
    env: &SandboxEnv,
    pixtuoid: &Path,
    source: &str,
    log: &mut impl Write,
) -> std::io::Result<()> {
    let out = env
        .command(pixtuoid)
        .args([Step::Connect.command(), source, "--json"])
        .output()?;
    log.write_all(&out.stdout)?;
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap_or_default();
    if rows.iter().any(|r| r["outcome"] == Step::Connect.outcome()) {
        Ok(())
    } else {
        Err(std::io::Error::other(format!(
            "pixtuoid connect {source} did not connect: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// `folder`'s path.
///
/// # Errors
///
/// If the shell has no path for it.
#[cfg(windows)]
pub(crate) fn known_folder(folder: KnownFolder) -> std::io::Result<PathBuf> {
    use windows_sys::Win32::UI::Shell::{FOLDERID_Profile, FOLDERID_ProgramData};

    crate::win32::known_folder(match folder {
        KnownFolder::ProgramData => &FOLDERID_ProgramData,
        KnownFolder::Profile => &FOLDERID_Profile,
    })
}

/// `path` with a leading `{FOLDERID_*}` placeholder resolved, or `None` when
/// the shell has no such folder; any other path, and every path off Windows,
/// as written.
pub fn known_folders_expanded(path: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        for folder in KnownFolder::ALL {
            if let Some(rest) = path.strip_prefix(folder.placeholder()) {
                return Some(
                    known_folder(folder)
                        .ok()?
                        .join(rest.trim_start_matches('\\')),
                );
            }
        }
    }
    Some(PathBuf::from(path))
}

/// Owner, SYSTEM and Administrators in full, nothing inherited: a parent like
/// ProgramData would otherwise pass every local user its create right.
#[cfg(windows)]
const PRIVATE_DIR: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;OW)";

/// Who besides its owner reads a directory [`fresh_private_dir`] makes.
#[derive(Clone, Copy, Debug)]
pub enum DirReaders {
    /// No one: a capture's sandbox holds its operator's identity, in the
    /// variables it [`inherited`] (their account name on Unix, temp paths
    /// under their profile on Windows) and what its CLI logs of them.
    Owner,
    /// Every local user too, on Windows: on windows-latest, codex's unelevated
    /// sandbox token could not read the workspace without it.
    Users,
}

impl DirReaders {
    /// The new directory's DACL, its ACEs inherited by all it holds.
    #[cfg(windows)]
    fn sddl(self) -> String {
        match self {
            Self::Owner => PRIVATE_DIR.to_owned(),
            Self::Users => format!("{PRIVATE_DIR}(A;OICI;FRFX;;;BU)"),
        }
    }

    #[cfg(not(windows))]
    const fn mode(self) -> u32 {
        match self {
            Self::Owner | Self::Users => 0o700,
        }
    }
}

/// Create `path`, one level, where no other local user can write, as one
/// call: refuses one that already exists.
///
/// # Errors
///
/// `AlreadyExists` for an existing entry, or the create's own failure.
pub(crate) fn create_private_dir(path: &Path, readers: DirReaders) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;

        let sd = crate::win32::SecurityDescriptor::from_sddl(&readers.sddl())?;
        let wide = nul_terminated(path.as_os_str());
        // SAFETY: `wide` is NUL-terminated, and `sd` outlives the call, which
        // copies the descriptor onto the new directory.
        if unsafe { CreateDirectoryW(wide.as_ptr(), sd.attributes()) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(readers.mode()).create(path)
    }
}

/// Whether this process owns the entry at `path`, a link judged as itself and
/// never by its target: a planted link to a directory of ours is still not
/// ours. False whenever that cannot be read.
pub(crate) fn owned_by_us(path: &Path) -> bool {
    #[cfg(windows)]
    {
        windows_owned(path).unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(path)
            .map(|m| m.uid() == rustix::process::getuid().as_raw())
            .unwrap_or(false)
    }
}

/// `path`'s lock, held until the returned file drops. A fixed name in a shared
/// directory is pre-plantable, so a link there is never followed, nothing is
/// truncated, and a file another user owns is refused. On Unix a new one is
/// ours alone, since whoever can open a file can lock it and stall every
/// capture; Windows gives it the directory's inherited ACL.
///
/// # Errors
///
/// The open's or the lock's own failure, or `PermissionDenied` for a file
/// that is not ours.
pub fn hold_lock(path: &Path) -> std::io::Result<std::fs::File> {
    let mut open = std::fs::OpenOptions::new();
    open.write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        open.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let lock = open.open(path)?;
    if !owned_by_us(path) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("{} is not ours", path.display()),
        ));
    }
    lock.lock()?;
    Ok(lock)
}

/// A child's stdin and the end that holds it open: the child reads EOF once
/// that end drops, and nothing before. On Windows it is a named pipe, named
/// after `dir`'s last component, so one `dir` holds one live lifeline.
///
/// # Errors
///
/// The pipe's creation or opening, a second live one for `dir` included.
#[cfg(feature = "native")]
pub fn lifeline(dir: &Path) -> std::io::Result<(std::io::PipeReader, std::io::PipeWriter)> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_OUTBOUND,
        };
        use windows_sys::Win32::System::Pipes::{
            CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
        };

        let at = Endpoint::in_dir(dir, "lifeline");
        let name = nul_terminated(at.path().as_os_str());
        let sd = crate::source::hook::our_user_only()?;
        // SAFETY: `name` is NUL-terminated, and it and `sd` outlive the call,
        // which copies the descriptor onto the pipe.
        let ours = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                0,
                0,
                sd.attributes(),
            )
        };
        if ours == INVALID_HANDLE_VALUE {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: created above, and owned by nothing else.
        let ours = unsafe { OwnedHandle::from_raw_handle(ours) };
        let theirs = std::fs::OpenOptions::new()
            .read(true)
            // `Stdio::piped` opens this end synchronous
            // (https://github.com/rust-lang/rust/blob/1.100.1/library/std/src/sys/process/windows/child_pipe.rs#L158-L180),
            // where even a query of it (`metadata`) waits for the read pending on it
            // (https://devblogs.microsoft.com/oldnewthing/20130822-00/?p=3433):
            // OpenClaw's gateway reads its stdin, and its spawn broker, which
            // inherits it, hung as it started
            // (https://github.com/openclaw/openclaw/blob/v2026.12.20/src/process/spawn-broker/host.ts#L366-L370).
            .custom_flags(FILE_FLAG_OVERLAPPED)
            .open(at.path())?;
        Ok((OwnedHandle::from(theirs).into(), ours.into()))
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        std::io::pipe()
    }
}

/// A pipe that is full and that nobody reads, so the next write to it waits
/// for good: a stalled reader. The reader is returned for the caller to hold
/// open. Not the rig's: the binary's two stall tests (a stalled log sink; the
/// fatal report into a stalled stderr) share it here.
///
/// # Errors
///
/// The pipe's own failure.
#[cfg(unix)]
pub fn full_pipe() -> std::io::Result<(std::io::PipeReader, std::io::PipeWriter)> {
    let (reader, mut writer) = std::io::pipe()?;
    rustix::io::ioctl_fionbio(&writer, true)?;
    // Byte by byte at the end, so not even a short line fits.
    while writer.write(&[0; 4096]).is_ok() {}
    while writer.write(&[0]).is_ok() {}
    rustix::io::ioctl_fionbio(&writer, false)?;
    Ok((reader, writer))
}

/// The lock beside a recording's fixed `dir`, `<name>.lock`, which every user
/// of `dir` holds: each recording there takes its turn.
pub fn lock_beside(dir: &Path) -> PathBuf {
    let mut lock = dir.as_os_str().to_owned();
    lock.push(".lock");
    PathBuf::from(lock)
}

/// `dir`, a fixed name in a shared directory, made afresh for one recording,
/// with its [`lock_beside`] held until the returned file drops. A fixed name is
/// pre-plantable, so an entry another user owns is refused, never removed:
/// under the sticky bit the remove fails and the recording lands in theirs.
/// Asked of the entry, so a dangling planted link is refused too.
///
/// # Errors
///
/// `PermissionDenied` for an entry that is not ours, or the lock's, the
/// remove's or the create's own failure.
pub fn fresh_private_dir(dir: &Path, readers: DirReaders) -> std::io::Result<std::fs::File> {
    let lock = hold_lock(&lock_beside(dir))?;
    if std::fs::symlink_metadata(dir).is_ok() {
        if !owned_by_us(dir) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "{} exists and is not yours — remove it or run as its owner",
                    dir.display()
                ),
            ));
        }
        remove_dir_if_present(dir)?;
    }
    // One call no other local user can write into, refused if anyone re-made
    // it since the remove.
    create_private_dir(dir, readers)?;
    Ok(lock)
}

/// A directory one run made, removed when it drops, waiting out a process
/// still holding it.
#[derive(Debug)]
pub struct RunDir(PathBuf);

impl RunDir {
    /// `path`, removed when this drops.
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    /// Where it is.
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        remove_dir_or_notice(&self.0);
    }
}

/// A recording's fixed directory, made by [`fresh_private_dir`] and held until
/// it drops, when it goes as a [`RunDir`] does.
#[derive(Debug)]
pub struct HeldDir {
    dir: PathBuf,
    _lock: std::fs::File,
}

impl HeldDir {
    /// [`capture_sandbox`](crate::harness::capture_sandbox) under `root` made
    /// afresh and held.
    ///
    /// # Errors
    ///
    /// As `capture_sandbox` and [`fresh_private_dir`].
    pub fn capture_sandbox(root: &Path) -> std::io::Result<Self> {
        Self::fresh(crate::harness::capture_sandbox(root)?)
    }

    fn fresh(dir: PathBuf) -> std::io::Result<Self> {
        let lock = fresh_private_dir(&dir, DirReaders::Owner)?;
        Ok(Self { dir, _lock: lock })
    }

    /// Where it is.
    pub fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for HeldDir {
    fn drop(&mut self) {
        // Here, before the lock drops with the fields: a recording that took it
        // sooner would re-make the dir under the removal.
        remove_dir_or_notice(&self.dir);
    }
}

/// `dir` removed once released, or a notice that it was left.
pub fn remove_dir_or_notice(dir: &Path) {
    if let Err(e) = remove_dir_if_present(dir) {
        let _ = writeln!(std::io::stderr(), "left {}: {e}", dir.display());
    }
}

/// `dir` and everything under it removed, waiting out a process still
/// holding it; one already gone counts as removed.
///
/// # Errors
///
/// The removal's last failure.
pub fn remove_dir_if_present(dir: &Path) -> std::io::Result<()> {
    remove_once_released(RELEASE_PATIENCE, || match std::fs::remove_dir_all(dir) {
        #[cfg(unix)]
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            owner_opens(dir)?;
            std::fs::remove_dir_all(dir)
        }
        done => done,
    })
}

/// `dir` and every directory under it given back to its owner, for a tree a
/// CLI made read-only: codewhale's plugin snapshots
/// (<https://github.com/codewhale-hq/Codewhale/blob/v0.10.6/crates/plugins/src/registry.rs#L3038-L3042>).
/// Each gets rwx: listing a directory needs its read bit, and
/// removing an entry its write and search bits, never the entry's own mode
/// (POSIX.1-2024 `opendir`, `unlink`, `rmdir` EACCES,
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/unlink.html>).
/// Only directories, and never through a link: a file's mode is shared with
/// every hard link to it outside the tree (the `remove_dir_all` crate's
/// `src/lib.rs:18-22` at 4bcc575a7fb9).
#[cfg(unix)]
fn owner_opens(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if !std::fs::symlink_metadata(dir)?.is_dir() {
        return Ok(());
    }
    std::fs::set_permissions(
        dir,
        std::fs::Permissions::from_mode(DirReaders::Owner.mode()),
    )?;
    for entry in std::fs::read_dir(dir)? {
        owner_opens(&entry?.path())?;
    }
    Ok(())
}

/// How long a removal waits for another process to let go of its tree.
pub(crate) const RELEASE_PATIENCE: Duration = Duration::from_secs(60);
/// How often it asks meanwhile.
const RELEASE_POLL: Duration = Duration::from_millis(250);

/// The error std's Windows `remove_dir_all` gives up on after a few yields
/// (`library/std/src/sys/fs/windows/remove_dir_all.rs:152-170`, `:188-191`
/// at 1.98.1), while a previous run's process can hold the workspace for
/// seconds (codex/subagent in actions run 39128433306).
#[cfg(windows)]
const SHARING_VIOLATION: i32 = windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION as i32;

/// `remove`, retried while another process holds what it removes, for up
/// to `patience`; a tree already gone counts as removed.
///
/// # Errors
///
/// `remove`'s last failure.
pub(crate) fn remove_once_released(
    patience: Duration,
    mut remove: impl FnMut() -> std::io::Result<()>,
) -> std::io::Result<()> {
    let deadline = Instant::now() + patience;
    loop {
        match remove() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) if held(&e) && Instant::now() < deadline => std::thread::sleep(RELEASE_POLL),
            done => return done,
        }
    }
}

#[cfg(windows)]
fn held(e: &std::io::Error) -> bool {
    e.raw_os_error() == Some(SHARING_VIOLATION)
}

#[cfg(not(windows))]
fn held(_: &std::io::Error) -> bool {
    false
}

/// The entry's owner against the SID this token gives each object it creates,
/// which may be one of its groups rather than its user
/// (<https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-token_owner#members>).
#[cfg(windows)]
fn windows_owned(path: &Path) -> Option<bool> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        EqualSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_OWNER, TokenOwner,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let wide = nul_terminated(path.as_os_str());
    // SAFETY: `wide` is NUL-terminated; the handle is closed below. The
    // reparse-point flag opens a link itself, never its target.
    let file = unsafe {
        CreateFileW(
            wide.as_ptr(),
            READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if file == INVALID_HANDLE_VALUE {
        return None;
    }
    let owned = (|| {
        let mut owner: PSID = std::ptr::null_mut();
        let mut psd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `file` was opened with READ_CONTROL; the out-pointers are
        // live, and those this call doesn't fill are null, as each may be
        // (https://learn.microsoft.com/en-us/windows/win32/api/aclapi/nf-aclapi-getsecurityinfo#parameters).
        let rc = unsafe {
            GetSecurityInfo(
                file,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut psd,
            )
        };
        if rc != 0 {
            return None;
        }
        // SAFETY: the pseudo-handle is always valid.
        let matches =
            unsafe { crate::win32::token_info(GetCurrentProcess(), TokenOwner) }.map(|buf| {
                // SAFETY: a successful read filled `buf` with a TOKEN_OWNER whose
                // SID points into `buf`, which outlives this borrow.
                let ours = unsafe { (*buf.as_ptr().cast::<TOKEN_OWNER>()).Owner };
                // SAFETY: both SIDs are valid for the call.
                unsafe { EqualSid(owner, ours) != 0 }
            });
        // SAFETY: LocalAlloc'd by GetSecurityInfo; `owner` pointed into it and is
        // not read again.
        unsafe { LocalFree(psd) };
        matches
    })();
    // SAFETY: opened above, closed once.
    unsafe { CloseHandle(file) };
    owned
}

/// A registry hive a CLI reads policy from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hive {
    /// `HKEY_LOCAL_MACHINE`.
    Hklm,
    /// `HKEY_CURRENT_USER`.
    Hkcu,
}

impl Hive {
    /// The hive's short name, the prefix a key is written under.
    #[cfg(windows)]
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Hklm => "HKLM",
            Self::Hkcu => "HKCU",
        }
    }
}

/// Whether `sub` (the 64-bit view) exists under `hive`. One the process may not
/// read counts as existing: a CLI under the same token could not read it
/// either, but the run would not be shown to be hermetic.
#[cfg(windows)]
pub fn registry_key_exists(hive: Hive, sub: &str) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW,
    };

    let hive = match hive {
        Hive::Hklm => HKEY_LOCAL_MACHINE,
        Hive::Hkcu => HKEY_CURRENT_USER,
    };
    let wide = nul_terminated(std::ffi::OsStr::new(sub));
    let mut opened: HKEY = std::ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated and `opened` a live out-pointer.
    let rc = unsafe { RegOpenKeyExW(hive, wide.as_ptr(), 0, KEY_READ, &mut opened) };
    if rc == ERROR_SUCCESS {
        // SAFETY: opened above, closed once.
        unsafe { RegCloseKey(opened) };
    }
    rc != ERROR_FILE_NOT_FOUND
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A process inherits the very handle its parent reads, and queries it as
    /// it starts.
    #[cfg(all(windows, feature = "native"))]
    #[tokio::test]
    async fn a_lifeline_answers_while_it_is_read() {
        use std::os::windows::io::{IntoRawHandle, OwnedHandle};
        use tokio::io::AsyncReadExt;
        use tokio::net::windows::named_pipe::NamedPipeClient;
        let d = tempfile::tempdir().expect("tempdir");
        let (theirs, ours) = lifeline(d.path()).expect("lifeline");
        let queried = theirs.try_clone().expect("the same handle");
        let theirs = OwnedHandle::from(theirs).into_raw_handle();
        // Not std's read, which aborts the process on an overlapped handle once
        // the `metadata` below signals it
        // (https://github.com/rust-lang/rust/blob/1.100.1/library/std/src/sys/pal/windows/handle.rs#L241-L283):
        // mio keeps one in flight from here on
        // (https://github.com/tokio-rs/mio/blob/v1.2.6/src/sys/windows/named_pipe.rs#L871-L873).
        // SAFETY: a live pipe handle, which nothing else owns now.
        let mut read = unsafe { NamedPipeClient::from_raw_handle(theirs) }
            .expect("tokio refused the child's end: is it still overlapped?");
        let _ = std::fs::File::from(OwnedHandle::from(queried)).metadata();
        drop(ours);
        let read = read.read(&mut [0]).await.expect("read");
        assert_eq!(read, 0, "EOF once the held end dropped");
    }

    /// Another user who opened the pipe first would take its one instance from
    /// the daemon.
    #[cfg(all(windows, feature = "native"))]
    #[test]
    fn a_lifeline_is_for_our_user_only() {
        use std::os::windows::io::AsRawHandle;
        let d = tempfile::tempdir().expect("tempdir");
        let (_theirs, ours) = lifeline(d.path()).expect("lifeline");
        crate::source::hook::assert_our_user_only(ours.as_raw_handle());
    }

    /// A file under each home a recording's sandbox sets, read by the identity
    /// scan's own rule: one that reads as a person's home would refuse the
    /// capture's every path under it.
    #[test]
    fn no_sandbox_home_reads_as_a_persons_home() {
        let config = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.gitleaks-identity.toml"),
        )
        .expect(".gitleaks-identity.toml");
        let config: toml::Table = toml::from_str(&config).expect("toml");
        let rule = config["rules"]
            .as_array()
            .and_then(|rules| {
                rules
                    .iter()
                    .find(|r| r["id"].as_str() == Some("pixtuoid-foreign-home"))
            })
            .and_then(|r| r["regex"].as_str())
            .expect("the foreign-home rule");
        let foreign = regex::Regex::new(rule).expect("the rule compiles here too");
        let root = crate::harness::capture_root().expect("the capture root");
        let sandbox = crate::harness::capture_sandbox(&root).expect("the sandbox");
        for (var, rel) in SANDBOX_HOMES {
            let file = sandbox.join(rel).join(".claude");
            let file = file.to_string_lossy();
            assert!(!foreign.is_match(&file), "{var}: {file}");
        }
    }

    #[test]
    fn a_held_dir_is_made_afresh_and_private_and_waited_on_until_it_goes() {
        let d = tempfile::tempdir().expect("tempdir");
        let dir = d.path().join("fixed");
        std::fs::create_dir(&dir).expect("a previous run's");
        std::fs::write(dir.join("stale"), "x").expect("stale");
        let held = HeldDir::fresh(dir.clone()).expect("held");
        assert_eq!(held.path(), dir);
        assert!(dir.is_dir() && !dir.join("stale").exists(), "made afresh");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).expect("stat").permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "no other local user writes into it");
        }
        let other = std::fs::File::open(lock_beside(&dir)).expect("the lock file");
        assert!(other.try_lock().is_err(), "a second recording waits");
        drop(held);
        assert!(!dir.exists(), "it goes with its holder");
        assert!(other.try_lock().is_ok());
    }

    /// What `CLAUDE_CONFIG_DIR` did to a capture that inherited the operator's
    /// env: `connect` wrote their real config.
    #[test]
    fn a_sandbox_holds_every_home_and_none_of_the_hosts_other_env() {
        let d = tempfile::tempdir().expect("tempdir");
        let first = d.path().join("bin");
        temp_env::with_vars(
            [
                ("CLAUDE_CONFIG_DIR", Some("/operator/.claude")),
                ("ANTHROPIC_API_KEY", Some("sk-host")),
            ],
            || {
                let env = SandboxEnv::new(d.path(), ["CODEX_HOME"], &[&first]).expect("env");
                for var in SANDBOX_HOMES
                    .iter()
                    .map(|(var, _)| *var)
                    .chain(["CODEX_HOME"])
                {
                    let home = PathBuf::from(env.var_os(var).expect("set"));
                    assert!(home.starts_with(d.path()) && home.is_dir(), "{var}");
                }
                for var in ["CLAUDE_CONFIG_DIR", "ANTHROPIC_API_KEY"] {
                    assert_eq!(env.var_os(var), None, "{var} is the operator's");
                }
                let path = env.var_os("PATH").expect("PATH");
                assert_eq!(std::env::split_paths(path).next(), Some(first.clone()));
                let child: Vec<String> = env
                    .command("x")
                    .get_envs()
                    .map(|(k, _)| k.to_string_lossy().into_owned())
                    .collect();
                assert!(child.iter().any(|k| k == "HOME"));
                assert!(!child.iter().any(|k| k == "CLAUDE_CONFIG_DIR"));
            },
        );
    }

    #[test]
    fn a_sandboxs_day_turns_at_utc_midnight_whatever_the_hosts_zone() {
        let d = tempfile::tempdir().expect("tempdir");
        temp_env::with_var("TZ", Some("America/Los_Angeles"), || {
            let env = SandboxEnv::new(d.path(), [], &[]).expect("env");
            assert_eq!(env.var_os("TZ").and_then(|tz| tz.to_str()), Some("UTC"));
        });
    }

    /// The built shim itself, run once before any CLI: a fresh copy, or a
    /// first exec, is cold.
    #[cfg(all(unix, feature = "native"))]
    #[test]
    fn a_shim_dir_links_the_built_shim_and_runs_it_once() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().expect("tempdir");
        let shim = d.path().join("pixtuoid-hook");
        let ran = d.path().join("ran");
        std::fs::write(&shim, format!("#!/bin/sh\ncat > '{}'\n", ran.display())).expect("a shim");
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755))
            .expect("executable");
        let dir = d.path().join("bin");
        warmed_shim_dir(&dir, &shim).expect("placed");
        let placed = dir.join("pixtuoid-hook");
        assert_eq!(std::fs::read_link(&placed).ok(), Some(shim), "not a copy");
        assert_eq!(
            std::fs::read_to_string(&ran).ok().as_deref(),
            Some("{}"),
            "it ran"
        );
    }

    #[test]
    fn a_lock_waits_for_its_holder_and_truncates_nothing() {
        let d = tempfile::tempdir().expect("tempdir");
        let path = d.path().join("the.lock");
        std::fs::write(&path, "kept").expect("write");
        let held = hold_lock(&path).expect("the lock");
        let other = std::fs::File::open(&path).expect("the lock file");
        assert!(other.try_lock().is_err(), "a second holder waits");
        drop(held);
        // Read before `other` locks: Windows refuses a read past any handle's lock.
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "kept");
        assert!(other.try_lock().is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_new_lock_is_ours_alone() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().expect("tempdir");
        let path = d.path().join("the.lock");
        drop(hold_lock(&path).expect("the lock"));
        let mode = std::fs::metadata(&path).expect("stat").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// `/dev/null` is no link and anyone may open it, so only the owner check
    /// refuses it.
    #[cfg(unix)]
    #[test]
    fn a_file_another_user_owns_is_refused() {
        if rustix::process::getuid().is_root() {
            return;
        }
        let refused = hold_lock(Path::new("/dev/null")).expect_err("root's");
        assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_link_is_never_followed() {
        let d = tempfile::tempdir().expect("tempdir");
        let victim = d.path().join("victim");
        std::fs::write(&victim, "kept").expect("write");
        let path = d.path().join("the.lock");
        std::os::unix::fs::symlink(&victim, &path).expect("symlink");
        assert!(hold_lock(&path).is_err());
        assert_eq!(std::fs::read_to_string(&victim).expect("read"), "kept");
    }

    /// Busy the way a held tree is on this platform.
    fn busy() -> std::io::Error {
        #[cfg(windows)]
        return std::io::Error::from_raw_os_error(SHARING_VIOLATION);
        #[cfg(not(windows))]
        std::io::Error::from(std::io::ErrorKind::ResourceBusy)
    }

    #[test]
    fn a_held_tree_is_retried_only_on_windows() {
        let mut calls = 0;
        let removed = remove_once_released(Duration::from_secs(5), || {
            calls += 1;
            if calls < 3 { Err(busy()) } else { Ok(()) }
        });
        if cfg!(windows) {
            assert!(removed.is_ok() && calls == 3, "{removed:?} after {calls}");
        } else {
            assert!(removed.is_err() && calls == 1, "{removed:?} after {calls}");
        }
    }

    #[test]
    fn a_tree_held_past_the_patience_fails() {
        let mut calls = 0;
        let removed = remove_once_released(Duration::ZERO, || {
            calls += 1;
            Err(busy())
        });
        assert!(removed.is_err() && calls == 1, "{removed:?} after {calls}");
    }

    #[cfg(windows)]
    #[test]
    fn a_tree_refused_for_another_reason_fails_at_once() {
        let mut calls = 0;
        let removed = remove_once_released(Duration::from_secs(5), || {
            calls += 1;
            Err(std::io::Error::from_raw_os_error(
                windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED as i32,
            ))
        });
        assert!(removed.is_err() && calls == 1, "{removed:?} after {calls}");
    }

    #[test]
    fn an_absent_tree_counts_as_removed() {
        let mut calls = 0;
        let removed = remove_once_released(Duration::ZERO, || {
            calls += 1;
            Err(std::io::ErrorKind::NotFound.into())
        });
        assert!(removed.is_ok() && calls == 1, "{removed:?} after {calls}");
    }

    /// codewhale 0.10.6 publishes its plugin snapshots as 0o500 directories.
    /// The test adds a directory no bit opens, a symlink out to a read-only
    /// directory and a hard link to a read-only file, the last two of which
    /// must keep their modes.
    #[cfg(unix)]
    #[test]
    fn a_read_only_tree_is_removed_without_touching_what_it_links_to() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).expect("stat").permissions().mode() & 0o777;
        let d = tempfile::tempdir().expect("tempdir");
        let outside = d.path().join("outside");
        std::fs::create_dir(&outside).expect("outside");
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o500))
            .expect("chmod outside");
        let shared = d.path().join("shared.json");
        std::fs::write(&shared, "{}").expect("shared");
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o400))
            .expect("chmod shared");
        let tree = d.path().join("tree");
        let snapshot = tree.join("snapshots").join("plugin");
        std::fs::create_dir_all(&snapshot).expect("tree");
        std::os::unix::fs::symlink(&outside, snapshot.join("out")).expect("symlink");
        std::fs::hard_link(&shared, snapshot.join("plugin.json")).expect("hard link");
        std::fs::set_permissions(&snapshot, std::fs::Permissions::from_mode(0o000))
            .expect("chmod plugin");
        std::fs::set_permissions(
            tree.join("snapshots"),
            std::fs::Permissions::from_mode(0o500),
        )
        .expect("chmod snapshots");
        remove_dir_if_present(&tree).expect("removed");
        assert!(!tree.exists());
        assert_eq!((mode(&outside), mode(&shared)), (0o500, 0o400));
    }

    #[test]
    fn a_private_dir_is_made_once_and_never_reused() {
        let d = tempfile::tempdir().expect("tempdir");
        let dir = d.path().join("base");
        create_private_dir(&dir, DirReaders::Owner).expect("create");
        assert!(owned_by_us(&dir));
        let again = create_private_dir(&dir, DirReaders::Owner).expect_err("it exists");
        assert_eq!(again.kind(), std::io::ErrorKind::AlreadyExists);
    }

    /// Judged on the link itself: our link to a directory that is not ours is
    /// ours, and following it would have read the target's owner instead.
    #[test]
    fn ownership_is_judged_on_the_entry_itself_never_its_target() {
        let d = tempfile::tempdir().expect("tempdir");
        assert!(owned_by_us(d.path()));
        assert!(!owned_by_us(&d.path().join("missing")));
        let link = d.path().join("link");
        #[cfg(unix)]
        let target = PathBuf::from("/usr");
        #[cfg(windows)]
        let target = system32();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        #[cfg(windows)]
        {
            // A junction: unlike a symlink, it needs no privilege.
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .arg(&link)
                .arg(&target)
                .status()
                .expect("mklink");
            assert!(made.success());
        }
        assert!(owned_by_us(&link), "the link is ours, its target is not");
    }

    #[cfg(unix)]
    #[test]
    fn a_private_dir_is_the_owners_alone() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().expect("tempdir");
        for (name, readers) in [("owner", DirReaders::Owner), ("users", DirReaders::Users)] {
            let dir = d.path().join(name);
            create_private_dir(&dir, readers).expect("create");
            let mode = std::fs::metadata(&dir).expect("stat").permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{readers:?}");
        }
    }

    /// The DACL read back off each directory: a create that dropped the
    /// descriptor would read ProgramData's inherited ACEs here. The BU check
    /// pins `sddl()` itself, which `meant` is read from.
    #[cfg(windows)]
    #[test]
    fn a_private_dir_holds_exactly_its_protected_dacl() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Security::Authorization::SE_FILE_OBJECT;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

        let d = tempfile::tempdir().expect("tempdir");
        let workspace = d.path().join("base");
        create_private_dir(&workspace, DirReaders::Users).expect("create");
        let sandbox = HeldDir::fresh(d.path().join("sandbox")).expect("held");
        for (dir, readers, users_read) in [
            (workspace.as_path(), DirReaders::Users, true),
            (sandbox.path(), DirReaders::Owner, false),
        ] {
            let handle = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(dir)
                .expect("open the directory");
            let held =
                crate::win32::test_support::held_dacl(handle.as_raw_handle(), SE_FILE_OBJECT);
            let meant = crate::win32::SecurityDescriptor::from_sddl(&readers.sddl())
                .expect("sddl")
                .dacl();
            assert_eq!(held, meant, "{readers:?}");
            assert!(held.starts_with("D:P"), "protected: {held}");
            assert_eq!(held.contains(";;;BU)"), users_read, "{readers:?}: {held}");
        }
    }

    #[cfg(windows)]
    fn system32() -> PathBuf {
        let root = std::env::var_os("SystemRoot").expect("SystemRoot");
        PathBuf::from(root).join("System32")
    }

    #[cfg(windows)]
    #[test]
    fn program_data_is_read_from_the_shell_not_its_variable() {
        let real = known_folder(KnownFolder::ProgramData).expect("ProgramData");
        let elsewhere = tempfile::tempdir().expect("tempdir");
        temp_env::with_var("ProgramData", Some(elsewhere.path()), || {
            assert_eq!(known_folder(KnownFolder::ProgramData).expect("again"), real);
        });
    }

    #[test]
    fn a_known_folder_placeholder_is_resolved_where_the_shell_puts_it() {
        #[cfg(windows)]
        for folder in KnownFolder::ALL {
            let row = format!(r"{}\pixtuoid-row", folder.placeholder());
            assert_eq!(
                known_folders_expanded(&row),
                Some(known_folder(folder).expect("folder").join("pixtuoid-row"))
            );
        }
        assert_eq!(
            known_folders_expanded("/etc/pixtuoid-row"),
            Some(PathBuf::from("/etc/pixtuoid-row")),
            "any other path as written"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_registry_key_exists_only_while_it_does() {
        use windows_sys::Win32::Foundation::ERROR_SUCCESS;
        use windows_sys::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_VOLATILE, RegCloseKey, RegCreateKeyExW,
            RegDeleteKeyW,
        };

        let sub = format!(r"Software\pixtuoid-test-{}", std::process::id());
        assert!(!registry_key_exists(Hive::Hkcu, &sub));
        let wide = nul_terminated(std::ffi::OsStr::new(&sub));
        let mut made: HKEY = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated; every other pointer is a live
        // out-pointer or a null its parameter takes
        // (https://learn.microsoft.com/en-us/windows/win32/api/winreg/nf-winreg-regcreatekeyexw#parameters).
        let rc = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_VOLATILE,
                KEY_WRITE,
                std::ptr::null(),
                &mut made,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(rc, ERROR_SUCCESS);
        // SAFETY: created above, closed once.
        unsafe { RegCloseKey(made) };
        assert!(registry_key_exists(Hive::Hkcu, &sub));
        // SAFETY: `wide` is NUL-terminated.
        let deleted = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, wide.as_ptr()) };
        assert_eq!(deleted, ERROR_SUCCESS);
        assert!(!registry_key_exists(Hive::Hkcu, &sub));
        assert!(
            registry_key_exists(Hive::Hklm, r"SAM\SAM"),
            "SYSTEM's alone: unreadable here, so counted"
        );
    }
}
