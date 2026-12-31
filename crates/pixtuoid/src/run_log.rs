//! The runtime log on disk, which the TUI and the floating window write and
//! `doctor`, `sources` and the Sources panel read: where it lives, a run's
//! own file and its tidy-up, and the bounded read.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The directory the runs directory and the crash log share: pixtuoid's
/// [state directory](crate::config::state_dir).
fn diagnostics_dir() -> PathBuf {
    diagnostics_under(crate::config::state_dir())
}

/// [`diagnostics_dir`] of a resolved state directory, so a test can drive the
/// no-home arm.
fn diagnostics_under(state: Option<PathBuf>) -> PathBuf {
    // No home dir at all: the log must exist somewhere — it is the only runtime
    // diagnostics channel. Unix's is the socket's per-user `/tmp` dir, which
    // `open_private_append` vets as the socket's bind does.
    #[cfg(unix)]
    let tmp = pixtuoid_core::source::hook::owned_tmp_dir;
    #[cfg(not(unix))]
    let tmp = || std::env::temp_dir().join("pixtuoid");
    state.unwrap_or_else(tmp)
}

/// Where a panic's report goes, whatever `$PIXTUOID_LOG` names.
pub(crate) fn crash_log_path() -> PathBuf {
    diagnostics_dir().join("crash.log")
}

/// How long a run's log outlives its last write before a later run removes
/// it: WezTerm's week
/// (<https://github.com/wezterm/wezterm/blob/20240203-110809-5046fc22/env-bootstrap/src/ringlog.rs#L239-L240>),
/// so what `doctor` reports is recent.
const RUN_LOG_RETAIN: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// A run's sink, which a live run's [`prune_runs`] must not remove: std shares
/// delete by default on Windows
/// (<https://github.com/rust-lang/rust/blob/1.100.0/library/std/src/sys/fs/windows.rs#L210>).
fn live_run_options() -> OpenOptions {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        let mut opts = OpenOptions::new();
        opts.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        opts
    }
    #[cfg(not(windows))]
    OpenOptions::new()
}

/// A run's file: its start in UTC, then its pid, so runs started in one
/// second never share one and name order is start order.
fn run_file_name(start: SystemTime, tag: impl std::fmt::Display) -> String {
    let start = jiff::Timestamp::try_from(start).expect("a run start is inside jiff's calendar");
    format!("{}-{tag}.{}", start.strftime("%Y%m%dT%H%M%SZ"), RUN_LOG_EXT)
}

/// Remove the runs in `dir` last written over [`RUN_LOG_RETAIN`] before `now`,
/// except one whose run still holds it open: a run quiet for a week keeps
/// logging to its file.
fn prune_runs(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != RUN_LOG_EXT) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|written| {
                now.duration_since(written)
                    .is_ok_and(|age| age > RUN_LOG_RETAIN)
            });
        // Windows refuses the remove itself.
        #[cfg(unix)]
        let live = || {
            std::fs::File::open(&path)
                .is_ok_and(|f| matches!(f.try_lock(), Err(std::fs::TryLockError::WouldBlock)))
        };
        #[cfg(not(unix))]
        let live = || false;
        if stale && !live() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Open a diagnostic sink for append, creating it — and any directory it needs —
/// OWNER-ONLY on Unix, the ONE opener the runtime log and the crash log share:
/// these are the most revealing artifacts pixtuoid creates (warn-floor records
/// carry full transcript paths and `AgentId`s that for some sources ARE the
/// workspace cwd; `--log-level debug` dumps the agent's own shell commands and
/// edited file paths).
///
/// The mode binds AT CREATION — race-free, no window in which a co-located user
/// can open the sink. An already-existing DIRECTORY keeps its mode: silently
/// re-moding a user's `~/.local/state` is not ours.
///
/// # Errors
///
/// If the directory can't be created or vetted, or the file can't be opened or
/// is not ours alone (a character device such as `/dev/null` aside).
pub(crate) fn open_private_append(
    path: &Path,
    opts: OpenOptions,
) -> std::io::Result<std::fs::File> {
    open_private_append_vetted(path, opts, log_guard())
}

/// The guard every access to a log path passes, write or read: a squatted
/// per-user `/tmp` dir is refused whichever way it is reached.
fn log_guard() -> impl Fn(&Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return |path: &Path| {
        pixtuoid_core::source::hook::vet_owned_tmp_path(path).map_err(std::io::Error::other)
    };
    #[cfg(not(unix))]
    |_: &Path| Ok(())
}

/// [`open_private_append`] with its guard on the shared `/tmp` dir passed in,
/// so a test can refuse without squatting the real one.
fn open_private_append_vetted(
    path: &Path,
    mut opts: OpenOptions,
    vet: impl FnOnce(&Path) -> std::io::Result<()>,
) -> std::io::Result<std::fs::File> {
    // `recursive` keeps a directory that exists, whoever made it (std 1.99.1
    // `fs.rs:3591`), so the shared `/tmp` one must be ours first.
    vet(path)?;
    if let Some(parent) = path.parent() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(parent)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(parent)?;
    }
    opts.create(true).append(true);
    crate::install::owner_only_create(&mut opts);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // `O_NONBLOCK`: a write-only open of a FIFO with no reader fails rather than
        // waits (POSIX `open`,
        // https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html#tag_17_372_03),
        // and a wait would hold a run's start, or a crash's terminal restore.
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path)?;
    // Cleared once open: a write to a full FIFO or a paused terminal then waits,
    // where a nonblocking one fails with `EAGAIN` and loses its line (POSIX `write`,
    // https://pubs.opengroup.org/onlinepubs/9799919799/functions/write.html#tag_17_699_03).
    #[cfg(unix)]
    {
        use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
        fcntl_setfl(&file, fcntl_getfl(&file)? - OFlags::NONBLOCK)?;
    }
    // `O_CREAT` leaves a file already there as its maker made it (POSIX `open`,
    // https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html#tag_17_372_03):
    // another user's, or a hard link to one they read, would hand them the log.
    // A character device is exempt: only a privileged caller makes one (mknod(2),
    // https://man7.org/linux/man-pages/man2/mknod.2.html; FreeBSD's "requires
    // super-user privileges", https://man.freebsd.org/cgi/man.cgi?query=mknod&sektion=2&manpath=FreeBSD+15.1-RELEASE),
    // so `/dev/null` was never another user's plant.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let md = file.metadata()?;
        let ours = md.uid() == rustix::process::geteuid().as_raw() && md.nlink() == 1;
        if !ours && !md.file_type().is_char_device() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "the file there is another user's or hard-linked",
            ));
        }
    }
    Ok(file)
}

/// [`open_private_append`] of the file `$PIXTUOID_LOG` names, after a one-deep
/// rotation at startup (log → log.old) that keeps the last two generations.
/// Sized through the opened file, so a path is renamed only once the opener has
/// judged it. Accepted edge: with several instances sharing that file, one
/// instance's startup rotation renames it out from under a running sibling (its
/// fd follows; a later rotation strands it on an unlinked inode).
fn open_rotated(path: &Path) -> std::io::Result<std::fs::File> {
    let file = open_private_append(path, OpenOptions::new())?;
    if !file.metadata().is_ok_and(|m| m.len() > LOG_ROTATE_BYTES) {
        return Ok(file);
    }
    drop(file);
    // An ADDED extension: a custom $PIXTUOID_LOG like app.log must rotate to
    // app.log.old (not clobber a sibling app.old), and a path already ending in
    // .old must not rename onto itself.
    let _ = std::fs::rename(path, path.with_added_extension("old"));
    open_private_append(path, OpenOptions::new())
}

/// Read the last `max` bytes of the warn-floor log, from their first whole
/// line, for a drift scan, separating "there is no log yet" from "the log
/// could not be read" — the latter gets a warning line. A missing log is the ordinary
/// no-TUI-run-yet state and genuinely means "no drift recorded"; every other error class
/// leaves the counts UNKNOWN, and folding those into the same silent empty string made
/// `doctor` positively assert `✓ no decode drift` off an input it never read.
fn read_log(path: &std::path::Path, max: u64) -> (String, Option<String>) {
    let tail = || -> std::io::Result<String> {
        use std::io::{Read, Seek, SeekFrom};
        let mut opts = OpenOptions::new();
        opts.read(true);
        // `$PIXTUOID_LOG` can name a FIFO or a terminal, where a blocking open or
        // read waits for a writer (POSIX `open`,
        // https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html#tag_17_372_03).
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NONBLOCK);
        }
        let mut file = opts.open(path)?;
        // One byte before the cut, so a cut on a line start keeps that line.
        let skip = file.metadata()?.len().saturating_sub(max).saturating_sub(1);
        file.seek(SeekFrom::Start(skip))?;
        let mut bytes = Vec::new();
        file.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
        // Past `max`: the byte before the cut was read, so the run is cut.
        if bytes.len() as u64 > max {
            let line = bytes
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |nl| nl + 1);
            bytes.drain(..line);
        }
        String::from_utf8(bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    };
    match tail() {
        Ok(s) => (s, None),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (String::new(), None),
        Err(e) => (String::new(), Some(unreadable(path, &e))),
    }
}

/// The warning for a log that can't be read, [`crate::strip_control_chars`]-ed
/// where it is MINTED, for the reason `crate::display_path` gives: the path
/// comes from `PIXTUOID_LOG`/`XDG_STATE_HOME`.
fn unreadable(path: &Path, e: &std::io::Error) -> String {
    crate::strip_control_chars(&format!(
        "log unreadable: {} ({e}) — the decode-drift counts are not meaningful",
        path.display()
    ))
}

/// Where the runtime log lives: the one file `$PIXTUOID_LOG` names, or a
/// directory holding a file per run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LogLocation {
    File(std::path::PathBuf),
    Runs(std::path::PathBuf),
}

/// The extension of a run's file in a [`LogLocation::Runs`] directory.
const RUN_LOG_EXT: &str = "log";

/// The size past which the file `$PIXTUOID_LOG` names rotates at startup.
const LOG_ROTATE_BYTES: u64 = 5 * 1024 * 1024;

/// The most one [`LogLocation::read`] takes, of the named file's tail or the
/// newest runs: twice what the named file rotates past, so neither a long
/// verbose run nor a week of runs makes a reader take more.
const LOG_READ_BYTES: u64 = 2 * LOG_ROTATE_BYTES;

impl LogLocation {
    /// Where this process's log goes: `$PIXTUOID_LOG`'s file, else a runs
    /// directory in the state or temp directory.
    pub(crate) fn from_env() -> Self {
        match pixtuoid_core::platform::path_env("PIXTUOID_LOG") {
            Some(p) => LogLocation::File(p),
            None => LogLocation::Runs(diagnostics_dir().join("logs")),
        }
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        match self {
            Self::File(p) | Self::Runs(p) => p,
        }
    }

    /// Open this run's sink here, or the path that failed and why: the named
    /// file after its size rotation, or a fresh file of its own in the runs
    /// directory, which, once held, old runs are pruned from.
    ///
    /// # Errors
    ///
    /// The sink's path and the error, if it can't be opened.
    pub(crate) fn open_sink(
        &self,
        now: SystemTime,
    ) -> Result<std::fs::File, (PathBuf, std::io::Error)> {
        let (path, sink) = match self {
            LogLocation::File(path) => (path.clone(), open_rotated(path)),
            LogLocation::Runs(dir) => {
                let path = dir.join(run_file_name(now, std::process::id()));
                let sink = open_private_append(&path, live_run_options());
                (path, sink)
            }
        };
        let sink = sink.map_err(|e| (path, e))?;
        if let LogLocation::Runs(dir) = self {
            // Held for the run's life, it marks the file live to [`prune_runs`] on
            // Unix, where removing an open file succeeds.
            #[cfg(unix)]
            let _ = sink.try_lock();
            prune_runs(dir, now);
        }
        Ok(sink)
    }

    /// The log here, its tail within the read budget; of a runs directory,
    /// the tail across its runs, oldest run first.
    pub(crate) fn read(&self) -> (String, Option<String>) {
        self.read_vetted(log_guard())
    }

    /// [`Self::read`] behind `vet`, which a refused path reports as unreadable:
    /// logs a squatter planted are no drift record.
    fn read_vetted(&self, vet: impl Fn(&Path) -> std::io::Result<()>) -> (String, Option<String>) {
        if let Err(e) = vet(self.path()) {
            return (String::new(), Some(unreadable(self.path(), &e)));
        }
        match self {
            LogLocation::File(path) => read_log(path, LOG_READ_BYTES),
            LogLocation::Runs(dir) => read_runs(dir, LOG_READ_BYTES),
        }
    }
}

/// The newest `budget` bytes of the runs in `dir`, oldest run first: a run's
/// file is named for its start, so name order is run order.
fn read_runs(dir: &std::path::Path, budget: u64) -> (String, Option<String>) {
    let mut runs: Vec<std::path::PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == RUN_LOG_EXT))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (String::new(), None),
        Err(e) => return (String::new(), Some(unreadable(dir, &e))),
    };
    runs.sort();
    let (mut read, mut warning, mut left) = (Vec::new(), None, budget);
    for run in runs.iter().rev() {
        if left == 0 {
            break;
        }
        let len = std::fs::metadata(run).map_or(0, |m| m.len());
        let (run_text, run_warning) = read_log(run, left);
        left = left.saturating_sub(len);
        read.push(run_text);
        warning = warning.or(run_warning);
    }
    let mut text = String::new();
    for run_text in read.iter().rev() {
        text.push_str(run_text);
        // A run cut off mid-line must not join the next run's first line.
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
    }
    (text, warning)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tidy-up test ages its runs off [`RUN_LOG_RETAIN`] itself, so this
    /// pins the week its doc cites, which docs/CONFIGURATION.md tells a user as
    /// text no build reaches.
    #[test]
    fn a_run_log_stays_the_week_the_docs_say() {
        const WEEK: Duration = Duration::from_hours(7 * 24);
        let doc = crate::test_io::repo_prose("docs/CONFIGURATION.md");
        assert_eq!(RUN_LOG_RETAIN, WEEK);
        assert!(doc.contains("removed a week after its last write"));
    }

    #[cfg(unix)]
    fn mode_of(p: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    #[test]
    fn a_fresh_diagnostic_sink_is_created_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state").join("pixtuoid").join("log");
        drop(open_private_append(&path, OpenOptions::new()).expect("opens"));
        assert_eq!(mode_of(&path), 0o600, "the sink must not inherit the umask");
        assert_eq!(
            mode_of(&dir.path().join("state").join("pixtuoid")),
            0o700,
            "nor the directory it is created in"
        );
    }

    #[test]
    fn log_location_rejects_a_relative_xdg_state_home() {
        // The log dir derives from `config::state_dir`, which rejects a
        // relative value: this pins that path through `from_env`.
        let home = tempfile::tempdir().unwrap();
        let vars = [
            ("PIXTUOID_LOG", None),
            (
                pixtuoid_core::platform::USER_HOME_VAR,
                Some(home.path().as_os_str()),
            ),
        ];
        temp_env::with_vars(vars, || {
            let state = LogLocation::Runs(home.path().join(".local/state/pixtuoid/logs"));
            for rel in ["", "   ", "rel/state", "~/state"] {
                temp_env::with_var("XDG_STATE_HOME", Some(rel), || {
                    assert_eq!(
                        LogLocation::from_env(),
                        state,
                        "relative XDG_STATE_HOME {rel:?} must fall back to ~/.local/state"
                    );
                });
            }
            // A leading slash is not absolute on Windows, so pick per-platform. The
            // literal's `/` is fine: `PathBuf` equality compares components.
            let abs = if cfg!(windows) { "C:/state" } else { "/state" };
            temp_env::with_var("XDG_STATE_HOME", Some(abs), || {
                assert_eq!(
                    LogLocation::from_env(),
                    LogLocation::Runs(PathBuf::from(format!("{abs}/pixtuoid/logs")))
                );
            });
        });
    }

    /// The crash log sits beside the runs directory, in the socket's per-user
    /// `/tmp` dir on Unix (`temp_dir()`'s `pixtuoid` elsewhere) when there is no home at all.
    #[test]
    fn the_crash_log_sits_beside_the_runs_even_with_no_home() {
        let abs = if cfg!(windows) { "C:/state" } else { "/state" };
        temp_env::with_vars(
            [("PIXTUOID_LOG", None), ("XDG_STATE_HOME", Some(abs))],
            || {
                let LogLocation::Runs(runs) = LogLocation::from_env() else {
                    panic!("no $PIXTUOID_LOG reads as a runs directory");
                };
                assert_eq!(crash_log_path().parent(), runs.parent());
            },
        );
        #[cfg(unix)]
        assert_eq!(
            diagnostics_under(None),
            pixtuoid_core::source::hook::owned_tmp_dir()
        );
        #[cfg(not(unix))]
        assert_eq!(
            diagnostics_under(None),
            std::env::temp_dir().join("pixtuoid")
        );
    }

    /// A symlink planted at a log's path is refused, not followed to a file
    /// its planter chose.
    #[cfg(unix)]
    #[test]
    fn a_symlink_planted_at_a_log_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "theirs").unwrap();
        let log = dir.path().join("crash.log");
        std::os::unix::fs::symlink(&victim, &log).unwrap();
        assert!(open_private_append(&log, OpenOptions::new()).is_err());
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "theirs");
    }

    /// On Unix, a named log that is a symlink is refused whatever its target's
    /// size: one past the rotation cap is neither rotated away nor replaced.
    #[cfg(unix)]
    #[test]
    fn a_symlinked_named_log_past_the_cap_is_refused_not_rotated() {
        let dir = tempfile::tempdir().unwrap();
        let target = std::fs::File::create(dir.path().join("target")).unwrap();
        target.set_len(LOG_ROTATE_BYTES + 1).unwrap();
        let log = dir.path().join("pixtuoid.log");
        std::os::unix::fs::symlink(dir.path().join("target"), &log).unwrap();
        assert!(
            LogLocation::File(log.clone())
                .open_sink(SystemTime::now())
                .is_err()
        );
        assert!(std::fs::symlink_metadata(&log).unwrap().is_symlink());
        assert!(!dir.path().join("pixtuoid.log.old").exists());
    }

    /// A named log hard-linked to another file is refused at any size: one past
    /// the rotation cap is neither rotated away nor replaced.
    #[cfg(unix)]
    #[test]
    fn a_hard_linked_named_log_past_the_cap_is_refused_not_rotated() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("pixtuoid.log");
        let file = std::fs::File::create(&log).unwrap();
        file.set_len(LOG_ROTATE_BYTES + 1).unwrap();
        std::fs::hard_link(&log, dir.path().join("theirs")).unwrap();
        let refused = LogLocation::File(log.clone())
            .open_sink(SystemTime::now())
            .expect_err("a linked log");
        assert_eq!(refused.1.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::metadata(&log).unwrap().len(), LOG_ROTATE_BYTES + 1);
        assert!(!dir.path().join("pixtuoid.log.old").exists());
    }

    /// A hard link planted at a log's path is refused (the `O_CREAT` note in
    /// [`open_private_append_vetted`]); the run's own file reopens.
    #[cfg(unix)]
    #[test]
    fn a_hard_link_planted_at_a_log_path_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("pixtuoid.log");
        drop(open_private_append(&log, OpenOptions::new()).expect("creates"));
        drop(open_private_append(&log, OpenOptions::new()).expect("reopens its own"));
        let theirs = dir.path().join("theirs");
        std::fs::hard_link(&log, &theirs).unwrap();
        let refused = open_private_append(&log, OpenOptions::new()).expect_err("a linked log");
        assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[test]
    fn a_log_that_is_a_fifo_is_never_waited_on() {
        let tmp = tempfile::tempdir().unwrap();
        let fifo = tmp.path().join("log");
        let at = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: mkfifo only reads the NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(at.as_ptr(), 0o600) }, 0, "mkfifo");
        let (sent, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            // The write first: a reader still open would let it through.
            let written = open_private_append(&fifo, OpenOptions::new());
            sent.send((written, read_log(&fifo, LOG_READ_BYTES)))
        });
        let (written, (text, warning)) = (done.recv_timeout(std::time::Duration::from_secs(20)))
            .expect("neither open waits for the other end");
        assert!(written.is_err(), "no reader");
        assert!(text.is_empty() && warning.is_some_and(|w| w.contains("log unreadable")));
    }

    #[cfg(unix)]
    #[test]
    fn an_opened_log_waits_on_a_slow_reader_rather_than_lose_a_line() {
        let tmp = tempfile::tempdir().unwrap();
        let file = open_private_append(&tmp.path().join("log"), OpenOptions::new()).unwrap();
        let flags = rustix::fs::fcntl_getfl(&file).unwrap();
        assert!(!flags.contains(rustix::fs::OFlags::NONBLOCK), "{flags:?}");
    }

    /// `PIXTUOID_LOG=/dev/null` throws the log away, as it always did.
    #[cfg(unix)]
    #[test]
    fn a_log_into_dev_null_opens() {
        open_private_append(Path::new("/dev/null"), OpenOptions::new()).expect("opens");
    }

    /// Behind core's guard (`log_guard`'s, over a given dir and uid), writes and
    /// reads refuse a per-user dir another uid owns or a group can write.
    #[cfg(unix)]
    #[test]
    fn the_log_guard_refuses_a_squatted_dir_on_write_and_read() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let owned = tmp.path().join("pixtuoid-42");
        let logs = owned.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::set_permissions(&owned, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(logs.join("1.log"), "planted\n").unwrap();
        let uid = rustix::process::getuid().as_raw();
        let guard = |uid| {
            let owned = owned.clone();
            move |path: &Path| {
                pixtuoid_core::source::hook::vet_owned_tmp_path_in(path, &owned, uid)
                    .map_err(std::io::Error::other)
            }
        };
        let runs = LogLocation::Runs(logs.clone());
        assert_eq!(runs.read_vetted(guard(uid)), ("planted\n".to_owned(), None));
        let theirs = uid.wrapping_add(1);
        let (text, warning) = runs.read_vetted(guard(theirs));
        assert!(text.is_empty() && warning.is_some_and(|w| w.contains("log unreadable")));
        let log = logs.join("2.log");
        assert!(open_private_append_vetted(&log, OpenOptions::new(), guard(theirs)).is_err());
        std::fs::set_permissions(&owned, std::fs::Permissions::from_mode(0o770)).unwrap();
        assert!(
            runs.read_vetted(guard(uid)).1.is_some(),
            "a group-writable dir"
        );
        assert!(
            guard(uid)(tmp.path()).is_ok(),
            "a path outside the dir is not the guard's"
        );
    }

    /// The guard runs before anything is made: a refused path leaves neither
    /// the log nor its directory, and an allowed one opens.
    #[test]
    fn a_log_the_guard_refuses_is_never_created() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("logs").join("run.log");
        let refuse = |_: &Path| Err(std::io::Error::other("squatted"));
        assert!(open_private_append_vetted(&log, OpenOptions::new(), refuse).is_err());
        assert!(
            !log.parent().unwrap().exists(),
            "the guard ran after a create"
        );
        open_private_append_vetted(&log, OpenOptions::new(), |_| Ok(())).expect("opens");
    }

    #[test]
    fn open_rotated_rotates_once_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");

        std::fs::write(&log, b"recent").unwrap();
        drop(open_rotated(&log).unwrap());
        assert_eq!(
            std::fs::read(&log).unwrap(),
            b"recent",
            "under-cap log must not rotate"
        );

        // Sparse via set_len — no real `LOG_ROTATE_BYTES` write.
        let f = std::fs::OpenOptions::new().write(true).open(&log).unwrap();
        f.set_len(LOG_ROTATE_BYTES + 1).unwrap();
        drop(f);
        drop(open_rotated(&log).unwrap());
        assert_eq!(
            std::fs::metadata(&log).unwrap().len(),
            0,
            "a fresh log in its place"
        );
        assert_eq!(
            std::fs::metadata(dir.path().join("log.old")).unwrap().len(),
            LOG_ROTATE_BYTES + 1,
            "one prior generation is kept"
        );
    }

    #[test]
    fn open_rotated_appends_old_to_dotted_custom_paths() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("app.log");
        let f = std::fs::File::create(&log).unwrap();
        f.set_len(LOG_ROTATE_BYTES + 1).unwrap();
        drop(f);
        drop(open_rotated(&log).unwrap());
        assert!(
            dir.path().join("app.log.old").exists(),
            ".old is appended, not substituted"
        );
    }

    /// A run's file in `dir`, last written `age` before `now`.
    fn aged(dir: &Path, name: &str, now: SystemTime, age: Duration) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, "x\n").unwrap();
        std::fs::set_times(&path, std::fs::FileTimes::new().set_modified(now - age)).unwrap();
        path
    }

    /// A run opens a file of its own, owner-only, named so name order is start
    /// order, and runs past [`RUN_LOG_RETAIN`] go, the new one, a recent one and
    /// a quiet live one staying.
    #[test]
    fn a_run_logs_to_its_own_file_and_tidies_the_runs_before_it() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("pixtuoid").join("logs");
        let now = SystemTime::now();
        std::fs::create_dir_all(&dir).unwrap();
        let aged = |name: &str, age: Duration| aged(&dir, name, now, age);
        let stale = aged(
            &run_file_name(now - RUN_LOG_RETAIN * 2, 1),
            RUN_LOG_RETAIN * 2,
        );
        let recent = aged(
            &run_file_name(now - RUN_LOG_RETAIN / 2, 2),
            RUN_LOG_RETAIN / 2,
        );
        let foreign = aged("notes.txt", RUN_LOG_RETAIN * 2);
        let quiet = aged(
            &run_file_name(now - RUN_LOG_RETAIN * 3, 3),
            RUN_LOG_RETAIN * 2,
        );
        // Its run, still open: the lock is the Unix mark, the share mode Windows'.
        let quiet_run = {
            let mut opts = OpenOptions::new();
            opts.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;
                opts.share_mode(FILE_SHARE_READ);
            }
            opts.open(&quiet).unwrap()
        };
        #[cfg(unix)]
        quiet_run.try_lock().unwrap();
        let at = LogLocation::Runs(dir.clone());
        drop(at.open_sink(now).expect("opens"));
        let this_run = dir.join(run_file_name(now, std::process::id()));
        assert!(this_run.exists() && recent.exists() && foreign.exists());
        assert!(!stale.exists(), "a run past the retention goes");
        assert!(quiet.exists(), "a quiet run still running keeps its file");
        drop(quiet_run);
        #[cfg(unix)]
        assert_eq!(mode_of(&this_run), 0o600);

        let (text, warning) = at.read();
        assert_eq!(warning, None);
        let order: Vec<&str> = text.lines().collect();
        assert_eq!(order, ["x", "x"], "runs read oldest first");
    }

    /// No runs directory yet is a fresh install, read as an empty log.
    #[test]
    fn a_missing_runs_dir_reads_as_an_empty_log() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            read_runs(&root.path().join("logs"), LOG_READ_BYTES),
            (String::new(), None)
        );
    }

    /// A runs directory that can't be listed makes the drift counts
    /// meaningless, so it warns. Unix only, where `opendir` fails ENOTDIR on a
    /// file (<https://pubs.opengroup.org/onlinepubs/9799919799/functions/opendir.html#tag_17_143_05>).
    #[cfg(unix)]
    #[test]
    fn an_unlistable_runs_dir_warns() {
        let root = tempfile::tempdir().unwrap();
        let not_a_dir = root.path().join("file");
        std::fs::write(&not_a_dir, "x").unwrap();
        let (text, warning) = read_runs(&not_a_dir, LOG_READ_BYTES);
        assert_eq!(text, "");
        assert!(
            warning.is_some_and(|w| w.contains("log unreadable")),
            "an unlistable runs dir must not read as a clean log"
        );
    }

    /// A run that died mid-line still ends where it ended: the next run's
    /// first line starts a line of its own.
    #[test]
    fn a_run_cut_mid_line_does_not_join_the_next() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("1.log"), "a1\na2").unwrap();
        std::fs::write(dir.path().join("2.log"), "b1\n").unwrap();
        assert_eq!(read_runs(dir.path(), u64::MAX).0, "a1\na2\nb1\n");
    }

    #[test]
    fn run_file_names_sort_by_start() {
        let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_791_000_000);
        assert_eq!(run_file_name(t, 42), "20261003T040000Z-42.log");
        assert!(run_file_name(t, 99) < run_file_name(t + Duration::from_secs(1), 1));
    }

    /// A read takes the newest runs' bytes up to its budget, each cut run
    /// from its first whole line, and lays them oldest run first.
    #[test]
    fn a_runs_read_takes_the_newest_bytes_within_its_budget() {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in [
            ("1.log", "a1\na2\n"),
            ("2.log", "b1\nb2\n"),
            ("3.log", "c1\n"),
        ] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        assert_eq!(read_runs(dir.path(), 7), ("b2\nc1\n".to_string(), None));
        assert_eq!(
            read_runs(dir.path(), 6),
            ("b2\nc1\n".to_string(), None),
            "a cut on a line start keeps that line"
        );
        assert_eq!(
            read_runs(dir.path(), 9),
            ("b1\nb2\nc1\n".to_string(), None),
            "a run the budget fits exactly is not cut"
        );
        assert_eq!(
            read_runs(dir.path(), u64::MAX).0,
            "a1\na2\nb1\nb2\nc1\n",
            "every run under a budget that holds them"
        );
    }

    /// The named file is read within the budget a runs directory is, from
    /// its first whole line.
    #[test]
    fn a_named_files_read_takes_its_tail_within_the_budget() {
        use std::io::{Seek, Write};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pixtuoid.log");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"old\n").unwrap();
        // A sparse line of NULs that ends past the budget.
        let nuls_from = f.stream_position().unwrap();
        f.set_len(nuls_from + LOG_READ_BYTES).unwrap();
        f.seek(std::io::SeekFrom::End(0)).unwrap();
        f.write_all(b"\nnew\n").unwrap();
        drop(f);
        let (text, warning) = LogLocation::File(path).read();
        assert_eq!(warning, None);
        assert!(text == "new\n", "read {} bytes", text.len());
    }
}
