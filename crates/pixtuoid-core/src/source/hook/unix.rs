use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Semaphore;
use tracing::warn;

use crate::source::jsonl::FailureLatch;

use super::{CONN_TIMEOUT, MAX_CONCURRENT_CONNS};

/// First retry delay after an accept() error. tokio clears readiness only on
/// EWOULDBLOCK
/// (<https://github.com/tokio-rs/tokio/blob/tokio-1.55.0/tokio/src/runtime/io/registration.rs#L186-L188>),
/// so a persistent accept errno (the EMFILE class) returns
/// Ready(Err) on every await — an unthrottled retry is a 100% CPU spin.
const ACCEPT_BACKOFF_FIRST: Duration = Duration::from_millis(100);
/// Backoff ceiling: fd pressure can persist for minutes, but the daemon must
/// pick pending shim connections up promptly once fds free.
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_secs(5);

struct AcceptBackoff {
    next: Duration,
}

impl Default for AcceptBackoff {
    fn default() -> Self {
        Self {
            next: ACCEPT_BACKOFF_FIRST,
        }
    }
}

impl AcceptBackoff {
    fn on_error(&mut self) -> Duration {
        let delay = self.next;
        self.next = (self.next * 2).min(ACCEPT_BACKOFF_MAX);
        delay
    }

    fn on_success(&mut self) {
        self.next = ACCEPT_BACKOFF_FIRST;
    }
}

/// Ensure [`owned_tmp_dir`] is a us-owned directory no group or other can reach
/// (created `0700`) BEFORE a file in it is opened — the bind's lock and socket, a
/// run's log — but ONLY when `path` lies in it (#485). Every other parent comes from the user's environment
/// (`XDG_RUNTIME_DIR`, `PIXTUOID_SOCKET`, `PIXTUOID_LOG`, `XDG_STATE_HOME`) or is
/// under their home.
///
/// TOCTOU-safe where `/tmp` is sticky: `mkdir` fails on anything already at the
/// path (https://pubs.opengroup.org/onlinepubs/9799919799/functions/mkdir.html),
/// and no other unprivileged uid may then rename or remove the dir (XBD 4.5,
/// https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap04.html).
///
/// Excluded by function in `.cargo/mutants.toml` — driving it means
/// creating/validating the REAL per-user dir, which would race a live
/// daemon. Keep it a pure substitution into [`vet_owned_tmp_path_in`]: any
/// logic added HERE becomes unmeasurable.
///
/// # Errors
///
/// As [`vet_owned_tmp_path_in`]'s, for this process's dir and uid.
#[cfg(unix)]
#[doc(hidden)]
pub fn vet_owned_tmp_path(path: &Path) -> Result<()> {
    vet_owned_tmp_path_in(path, &owned_tmp_dir(), rustix::process::getuid().as_raw())
}

/// Harden `owned` only when `path` actually lives inside it, else no-op.
/// `owned` + `uid` are parameters so the FIRES direction is reachable from a
/// test without touching the real per-user dir.
///
/// # Errors
///
/// If `path` lies in `owned`, and `owned` can't be created or exists as anything
/// but a directory `uid` owns that no group or other can reach.
#[cfg(unix)]
#[doc(hidden)]
pub fn vet_owned_tmp_path_in(path: &Path, owned: &Path, uid: u32) -> Result<()> {
    if !is_owned_fallback_in(path, owned) {
        return Ok(());
    }
    ensure_private_dir(owned, uid)
}

/// The socket file name inside [`owned_tmp_dir`]. Shared with
/// `ClaudeCodeSource::default_socket_path` so the endpoint and the guard below
/// are built from the same two pieces.
#[cfg(unix)]
pub(crate) const SOCKET_FILE_NAME: &str = "pixtuoid.sock";

/// THE definition of pixtuoid's per-user `/tmp` directory (#485), where the
/// socket falls back to with no `XDG_RUNTIME_DIR` and the binary's logs with no
/// home: every path in it and the ownership guard above derive from this one fn,
/// so a second hand-copied literal can't silently disarm the guard. (The SHIM keeps
/// its own copy in `pixtuoid-hook/src/paths.rs` — no dep edge is allowed between
/// the two crates — pinned to this one by `tests/socket_path_parity.rs`.)
#[cfg(unix)]
#[doc(hidden)]
pub fn owned_tmp_dir() -> std::path::PathBuf {
    let uid = rustix::process::getuid().as_raw();
    std::path::PathBuf::from(format!("/tmp/pixtuoid-{uid}"))
}

/// Whether `path` lies in `owned`, at any depth.
#[cfg(unix)]
fn is_owned_fallback_in(path: &Path, owned: &Path) -> bool {
    path.starts_with(owned)
}

/// Create `dir` as a `0700` directory owned by `uid`, or — if it already exists —
/// validate it is a directory `uid` owns that no group or other can reach, else
/// error.
#[cfg(unix)]
fn ensure_private_dir(dir: &Path, uid: u32) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // lstat (never follow): a planted symlink is caught as non-dir.
            let md = std::fs::symlink_metadata(dir)
                .with_context(|| format!("stat-ing private dir {}", dir.display()))?;
            if !md.file_type().is_dir() {
                anyhow::bail!(
                    "private dir {} exists but is not a directory (hostile squat) — \
                     refusing it",
                    dir.display()
                );
            }
            if md.uid() != uid {
                anyhow::bail!(
                    "private dir {} is owned by uid {} not {} (hostile squat) — \
                     refusing it",
                    dir.display(),
                    md.uid(),
                    uid
                );
            }
            if md.mode() & 0o077 != 0 {
                anyhow::bail!(
                    "private dir {} is group/other-accessible (mode {:o}) — \
                     refusing it",
                    dir.display(),
                    md.mode() & 0o7777
                );
            }
            Ok(())
        }
        Err(e) => Err(e).with_context(|| format!("creating private dir {}", dir.display())),
    }
}

/// A sibling of the FINAL socket path, named `<sock>.<suffix>`. Both siblings
/// `bind` derives — the arbitration lock and the pre-rename temp endpoint — are
/// built from the same base: the lock must be one file for every instance
/// whatever its pid, and the temp must share the dir so the rename is atomic.
#[cfg(unix)]
fn socket_sibling(path: &Path, suffix: &str) -> std::path::PathBuf {
    path.with_file_name(format!(
        "{}.{suffix}",
        path.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default()
    ))
}

/// The longest path a unix socket binds at: `sun_path` less its terminating NUL.
fn max_socket_path_len() -> usize {
    // SAFETY: `sockaddr_un` is plain old data, for which all-zero is a valid value.
    unsafe { std::mem::zeroed::<libc::sockaddr_un>() }
        .sun_path
        .len()
        - 1
}

/// Reclaim `path` for the bind, the one rule for every path bind unlinks: absent
/// is free, and a socket nobody answers on is a dead owner's residue, so it
/// goes. A live one is `busy`'s error, and anything else is not ours to unlink.
async fn reclaim(path: &Path, busy: impl FnOnce() -> anyhow::Error) -> Result<()> {
    // `symlink_metadata`, not `try_exists`: a dangling symlink at the path
    // exists, and is no more ours to replace than a file is.
    let meta = match tokio::fs::symlink_metadata(path).await {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(e).with_context(|| format!("inspecting hook socket at {}", path.display()));
        }
    };
    // A connect that succeeds, or backlogs (WouldBlock only happens on a live
    // listener), is an owner. Any OTHER error is not evidence of life.
    let alive = match tokio::net::UnixStream::connect(path).await {
        Ok(_stream) => true,
        Err(e) => e.kind() == std::io::ErrorKind::WouldBlock,
    };
    if alive {
        return Err(busy());
    }
    anyhow::ensure!(
        std::os::unix::fs::FileTypeExt::is_socket(&meta.file_type()),
        "{} exists and is not a socket, so it is not replaced: {} a different path",
        path.display(),
        super::Repoint
    );
    let _ = tokio::fs::remove_file(path).await;
    Ok(())
}

/// Arbitrate the bind on `<path>.lock`: harden the owned fallback dir, then take
/// the exclusive lock, or [`super::SocketBusy`]. Synchronous file IO, so
/// [`Listener::bind`] runs it on tokio's blocking pool.
fn acquire_bind_lock(path: &Path) -> Result<std::fs::File> {
    vet_owned_tmp_path(path)?;
    // An EXCLUSIVE advisory lock on a sibling `<sock>.lock`, NOT connect()
    // errnos: a backlog-saturated LIVE daemon yields ECONNREFUSED on macOS and
    // EAGAIN on Linux, so an errno-guessing probe unlinks a live socket and
    // leaves it accepting on an anonymous inode forever. Never unlinked —
    // unlock-then-unlink lets a waiter on the old inode and a newcomer on a
    // fresh one both "hold" it — and derived from the FINAL path so every
    // instance contends on one file.
    let lock_path = socket_sibling(path, "lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        // O_NOFOLLOW: the parent dir may be a shared /tmp, and a symlink planted
        // at `<sock>.lock` would flock an arbitrary file for the daemon's life.
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .with_context(|| format!("opening hook socket lock at {}", lock_path.display()))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(std::fs::TryLockError::WouldBlock) => {
            // Typed so the router subscribes rather than dying; of two racing
            // starts exactly one acquires the lock, so the loser leaves no
            // anonymous listener.
            Err(anyhow::Error::new(super::SocketBusy {
                path: path.to_path_buf(),
            }))
        }
        Err(std::fs::TryLockError::Error(e)) => {
            Err(e).with_context(|| format!("locking hook socket at {}", lock_path.display()))
        }
    }
}

/// One accepted hook connection.
pub(super) type Conn = UnixStream;

/// A client's end of a [`Conn`].
pub(super) type Client = UnixStream;

/// Connect to the hook endpoint at `path`, as long as its owner is this user:
/// another user's listener squatting it could feed the office invented agents.
pub(crate) async fn connect(path: &Path) -> std::io::Result<Client> {
    connect_as(path, rustix::process::getuid().as_raw()).await
}

async fn connect_as(path: &Path, uid: u32) -> std::io::Result<Client> {
    let conn = UnixStream::connect(path).await?;
    if conn.peer_cred()?.uid() == uid {
        Ok(conn)
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "another user owns the hook endpoint",
        ))
    }
}

#[derive(Debug)]
pub(super) struct Listener {
    listener: UnixListener,
    // Never unlocked: the kernel releases it however abruptly the process dies, so
    // the lock — not the socket file, which nothing unlinks — is what the next
    // bind's liveness arbitration reads.
    _lock: std::fs::File,
}

impl Listener {
    pub(super) async fn bind(path: &Path) -> Result<Self> {
        // Bind at a temp name, chmod, then rename onto the final path (which does
        // not disturb the listening inode), so the socket is never reachable there
        // looser than 0600 — and without a process-global umask, which would race
        // every other tokio worker's file creation.
        let tmp = socket_sibling(path, "tmp");
        let extra = tmp.as_os_str().len().saturating_sub(path.as_os_str().len());
        anyhow::ensure!(
            tmp.as_os_str().len() <= max_socket_path_len(),
            "{} is too long for a hook socket: a path here holds at most {} bytes, since \
             bind first listens at a name {extra} bytes longer beside it; {} a shorter one",
            path.display(),
            max_socket_path_len().saturating_sub(extra),
            super::Repoint
        );
        let lock = {
            let path = path.to_path_buf();
            tokio::task::spawn_blocking(move || acquire_bind_lock(&path)).await??
        };
        // Lock acquired ⇒ the previous owner is dead, so a socket at the path is
        // residue; the probe still catches an owner predating the lock protocol.
        reclaim(path, || {
            anyhow::Error::new(super::SocketBusy {
                path: path.to_path_buf(),
            })
        })
        .await?;
        // The lock covers only `path`, so a live socket at the temp is another
        // endpoint's, not this one's to subscribe to.
        reclaim(&tmp, || {
            anyhow::anyhow!(
                "{} is a live hook socket: {} a different path",
                tmp.display(),
                super::Repoint
            )
        })
        .await
        .with_context(|| format!("bind for {} listens at its temp name first", path.display()))?;
        let listener = UnixListener::bind(&tmp)
            .with_context(|| format!("binding hook socket at {}", tmp.display()))?;
        if let Err(e) =
            tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).await
        {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e)
                .with_context(|| format!("restricting hook socket mode at {}", tmp.display()));
        }
        if let Err(e) = tokio::fs::rename(&tmp, path).await {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(e).with_context(|| {
                format!(
                    "moving hook socket into place at {} (from {})",
                    path.display(),
                    tmp.display()
                )
            });
        }
        Ok(Self {
            listener,
            _lock: lock,
        })
    }

    /// Accept connections forever, each handed to `handle` under [`CONN_TIMEOUT`].
    pub(super) async fn serve<F, Fut>(self, handle: F) -> Result<()>
    where
        F: Fn(Conn) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNS));
        let mut backoff = AcceptBackoff::default();
        let mut accept_health = FailureLatch::default();
        loop {
            let permit = match Arc::clone(&sem).acquire_owned().await {
                Ok(p) => p,
                Err(_) => {
                    anyhow::bail!("hook socket semaphore closed unexpectedly");
                }
            };
            match self.listener.accept().await {
                Ok((stream, _addr)) => {
                    if accept_health.on_success() {
                        tracing::info!("hook socket accepting connections again");
                    }
                    backoff.on_success();
                    let handled = handle(stream);
                    tokio::spawn(async move {
                        let _permit = permit;
                        let _ = tokio::time::timeout(CONN_TIMEOUT, handled).await;
                    });
                }
                Err(e) => {
                    // The listener fd stays valid, so retry — but not at CPU speed
                    // and not one warn per iteration, or a persistent errno pegs a
                    // core and rotates real diagnostics out of the log.
                    if accept_health.on_failure() {
                        warn!(error = %e, "hook socket accept error (retrying with backoff)");
                    }
                    tokio::time::sleep(backoff.on_error()).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_listener_is_accepted_as_its_own_uid_and_refused_as_any_other() {
        let dir = tempfile::tempdir_in(crate::harness::socket_root()).unwrap();
        let path = dir.path().join("hook.sock");
        let _listener = UnixListener::bind(&path).unwrap();
        let ours = rustix::process::getuid().as_raw();
        connect_as(&path, ours).await.expect("our own listener");
        let err = connect_as(&path, ours + 1).await.expect_err("another uid");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn accept_backoff_doubles_to_the_cap_and_resets_on_success() {
        let mut b = AcceptBackoff::default();
        assert_eq!(b.on_error(), ACCEPT_BACKOFF_FIRST);
        assert_eq!(b.on_error(), ACCEPT_BACKOFF_FIRST * 2);
        let mut last = Duration::ZERO;
        for _ in 0..16 {
            last = b.on_error();
        }
        assert_eq!(
            last, ACCEPT_BACKOFF_MAX,
            "the ladder must cap, not overflow"
        );
        b.on_success();
        assert_eq!(
            b.on_error(),
            ACCEPT_BACKOFF_FIRST,
            "a successful accept must reset the ladder"
        );
    }

    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn my_uid() -> u32 {
        rustix::process::getuid().as_raw()
    }

    #[test]
    fn ensure_private_dir_creates_a_fresh_0700_dir_owned_by_us() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let dir = tmp.path().join("pixtuoid-sockdir");
        ensure_private_dir(&dir, my_uid()).expect("fresh create must succeed");
        let md = std::fs::symlink_metadata(&dir).expect("stat");
        assert!(md.is_dir());
        assert_eq!(md.mode() & 0o777, 0o700, "must be created private");
        assert_eq!(md.uid(), my_uid());
    }

    #[test]
    fn ensure_private_dir_accepts_an_existing_owned_0700_dir_idempotently() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let dir = tmp.path().join("d");
        ensure_private_dir(&dir, my_uid()).expect("first create");
        ensure_private_dir(&dir, my_uid()).expect("re-validate an owned 0700 dir");
    }

    #[test]
    fn ensure_private_dir_rejects_a_symlink() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let target = tmp.path().join("real");
        std::fs::create_dir(&target).expect("mkdir target");
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert!(
            ensure_private_dir(&link, my_uid()).is_err(),
            "a symlink at the socket dir path is hostile (lstat catches it)"
        );
    }

    /// A symlink planted at `<sock>.lock` must not get its target opened,
    /// created or locked.
    #[test]
    fn the_bind_lock_refuses_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("pixtuoid.sock");
        let lock = socket_sibling(&sock, "lock");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "theirs").unwrap();
        std::os::unix::fs::symlink(&victim, &lock).unwrap();
        assert!(acquire_bind_lock(&sock).is_err(), "a symlinked lock binds");
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "theirs");

        let dangling = dir.path().join("absent");
        std::fs::remove_file(&lock).unwrap();
        std::os::unix::fs::symlink(&dangling, &lock).unwrap();
        assert!(acquire_bind_lock(&sock).is_err());
        assert!(
            !dangling.exists(),
            "a dangling symlink's target was created"
        );
    }

    #[test]
    fn ensure_private_dir_rejects_a_regular_file() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let file = tmp.path().join("f");
        std::fs::write(&file, b"squat").expect("write file");
        assert!(
            ensure_private_dir(&file, my_uid()).is_err(),
            "a regular file squatting the dir path is hostile"
        );
    }

    #[test]
    fn ensure_private_dir_rejects_a_group_or_other_accessible_dir() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let dir = tmp.path().join("loose");
        std::fs::create_dir(&dir).expect("mkdir");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert!(
            ensure_private_dir(&dir, my_uid()).is_err(),
            "a world/group-accessible dir must be rejected (mode & 0o077 != 0)"
        );
    }

    #[test]
    fn ensure_private_dir_rejects_a_dir_owned_by_another_uid() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let dir = tmp.path().join("d");
        ensure_private_dir(&dir, my_uid()).expect("create as us");
        assert!(
            ensure_private_dir(&dir, my_uid().wrapping_add(1)).is_err(),
            "a dir owned by a uid other than the expected one is hostile"
        );
    }

    #[test]
    fn ensure_private_dir_reports_a_non_eexist_create_failure_as_a_create_failure() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let dir = tmp.path().join("missing-parent").join("d");
        let err = ensure_private_dir(&dir, my_uid()).expect_err("ENOENT must fail");
        assert!(
            format!("{err:#}").contains("creating private dir"),
            "a non-EEXIST create error must be reported as a CREATE failure: {err:#}"
        );
    }

    /// Asks about the REAL production endpoint, built from the same fn: the
    /// guard is a path comparison, so a second hand-copied literal disarms it
    /// with the whole suite green.
    #[test]
    fn is_owned_fallback_fires_for_the_dir_the_socket_path_is_built_from() {
        let owned = owned_tmp_dir();
        assert!(is_owned_fallback_in(&owned.join(SOCKET_FILE_NAME), &owned));
        assert!(!is_owned_fallback_in(
            Path::new("/tmp/pixtuoid.sock"),
            &owned
        ));
        assert!(!is_owned_fallback_in(&owned.with_extension("sock"), &owned));
    }

    #[test]
    fn vet_owned_tmp_path_in_is_a_noop_for_non_fallback_parents() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let owned = tmp.path().join("owned");
        let sock = tmp.path().join("elsewhere").join("pixtuoid.sock");
        vet_owned_tmp_path_in(&sock, &owned, my_uid()).expect("non-fallback parent is a no-op");
        assert!(
            !sock.parent().expect("parent").exists(),
            "a non-fallback parent must not be created"
        );
        assert!(
            !owned.exists(),
            "a no-op must not create the managed dir either"
        );
    }

    #[test]
    fn vet_owned_tmp_path_in_hardens_the_dir_the_socket_lives_in() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let owned = tmp.path().join("pixtuoid-42");
        let sock = owned.join(SOCKET_FILE_NAME);
        vet_owned_tmp_path_in(&sock, &owned, my_uid()).expect("must harden");
        let md = std::fs::symlink_metadata(&owned).expect("the managed dir must now exist");
        assert!(md.is_dir());
        assert_eq!(md.mode() & 0o777, 0o700, "created private");
    }

    /// A file deeper in the dir, a run's `logs/<run>.log`, vets it as the
    /// socket does: refused when another uid owns it or a group can write it.
    #[test]
    fn vet_owned_tmp_path_in_refuses_a_squatted_dir_any_file_lies_in() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let owned = tmp.path().join("pixtuoid-42");
        let log = owned.join("logs").join("run.log");
        ensure_private_dir(&owned, my_uid()).expect("ours");
        assert!(
            vet_owned_tmp_path_in(&log, &owned, my_uid().wrapping_add(1)).is_err(),
            "another uid's dir"
        );
        std::fs::set_permissions(&owned, std::fs::Permissions::from_mode(0o770)).expect("chmod");
        assert!(
            vet_owned_tmp_path_in(&log, &owned, my_uid()).is_err(),
            "a group-writable dir"
        );
    }

    #[test]
    fn vet_owned_tmp_path_in_refuses_a_squatted_dir_the_socket_lives_in() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let owned = tmp.path().join("squatted");
        std::fs::create_dir(&owned).expect("mkdir");
        std::fs::set_permissions(&owned, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        assert!(
            vet_owned_tmp_path_in(&owned.join(SOCKET_FILE_NAME), &owned, my_uid()).is_err(),
            "a group/other-accessible dir at the socket's parent must refuse the bind"
        );
    }
}
