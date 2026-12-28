//! The CC `sessions/<pid>.json` registry probe behind
//! `claude_code::live_cc_session_ids`.

use std::path::{Path, PathBuf};

#[cfg(unix)]
use super::proc_start::{StartPins, pid_start};
use crate::source::decoder::checked_pid;
use crate::source::jsonl::ProbeSnapshot;
use crate::source::registry::FocusTarget;

/// One set for every reader of this host's registry, the probe and the focus
/// lookup alike: `FocusProbe` takes a stateless `fn`.
#[cfg(unix)]
static PINS: StartPins = StartPins::new();

/// CC's first-party live-process registry. `<claude_home>/sessions/` holds small
/// files for each running session, one of them to detect concurrent sessions and
/// crashes
/// (<https://code.claude.com/docs/en/claude-directory#cleaned-up-automatically>).
/// Its name and keys are undocumented: `<pid>.json` and `{pid, sessionId, cwd,
/// status, startedAt, procStart, ...}`, recorded from 2.1.353. Returns the session
/// UUIDs (+ every pid registering each) of entries that host a session and whose
/// pid is still ALIVE: a killed CC can't remove its file, so each is verified with
/// kill(pid, 0).
///
/// Failure is explicit (#223): an UNREADABLE-or-MISSING registry dir is
/// `None`, which says nothing of who runs, so the watcher changes nothing. An
/// EMPTY but readable dir is `Some(empty)`: a healthy "no CC running" observation
/// the negative vouch may act on.
///
/// PID-reuse guard: kill(0) only proves SOME process owns the pid, so an entry
/// whose `startedAt` predates the start the kernel reports is skipped
/// (`StartPins::admits`): a recycled pid, or a realtime step before this
/// process first judged it, which reads the same.
pub fn live_cc_session_ids(sessions_dir: &Path) -> Option<ProbeSnapshot> {
    #[cfg(unix)]
    {
        Some(scan(sessions_dir, &PINS)?.hosts())
    }
    #[cfg(not(unix))]
    {
        // Unvalidated against CC-on-Windows. Explicit failure keeps today's
        // pure-mtime admission and never arms the negative vouch.
        let _ = sessions_dir;
        None
    }
}

pub(crate) fn target_for_session(sessions_dir: &Path, session_id: &str) -> Option<FocusTarget> {
    #[cfg(unix)]
    {
        scan(sessions_dir, &PINS)?.focus_target(session_id)
    }
    #[cfg(not(unix))]
    {
        let _ = (sessions_dir, session_id);
        None
    }
}

/// The registry's entries whose process runs.
#[cfg(unix)]
struct Registry(Vec<RegistryEntry>);

#[cfg(unix)]
impl Registry {
    /// Each session somebody works in, under the process that runs it.
    fn hosts(&self) -> ProbeSnapshot {
        let mut live = ProbeSnapshot::default();
        for entry in &self.0 {
            if entry.parked_job_id.is_none() && !entry.spare {
                // Two live entries share a sessionId when one session is resumed
                // in a second terminal without forking, both writing to one
                // transcript
                // (https://code.claude.com/docs/en/sessions#branch-a-session): each
                // CC registers its own pid under it, and both bind, so neither
                // pid's death alone ends it.
                live.bind_pid(entry.session_id.clone(), entry.pid);
            }
        }
        live
    }

    /// What a click on `session_id` goes to: the link or else the process of one
    /// entry, the largest pid's as [`ProbeSnapshot::focus_pid`] picks. A
    /// background session runs below a supervisor
    /// (<https://code.claude.com/docs/en/agent-view#the-supervisor-process>),
    /// recorded from 2.1.353 as the child of the `claude` that started it until
    /// that one ends, so a click takes the process that moved the session there,
    /// if one did. No recorded key names the terminal it is attached in.
    fn focus_target(&self, session_id: &str) -> Option<FocusTarget> {
        let named = |entry: &RegistryEntry| entry.session_id == session_id;
        let moved_it = |entry: &RegistryEntry| {
            let mut jobs = self.0.iter().filter(|job| named(job));
            entry.parked_job_id.is_some() && jobs.any(|job| job.job_id == entry.parked_job_id)
        };
        let entry = self
            .0
            .iter()
            .filter(|entry| (named(entry) && entry.job_id.is_none()) || moved_it(entry))
            .max_by_key(|entry| entry.pid)?;
        Some(match &entry.desktop_link {
            Some(link) => FocusTarget::Link(link.clone()),
            None => FocusTarget::Process(entry.pid),
        })
    }
}

/// The registry in `sessions_dir`, each process judged against `pins`.
#[cfg(unix)]
fn scan(sessions_dir: &Path, pins: &StartPins) -> Option<Registry> {
    let mut live = Vec::new();
    let Ok(entries) = std::fs::read_dir(sessions_dir) else {
        tracing::debug!(
            path = ?sessions_dir,
            "CC session registry unreadable or missing; probe pass failed"
        );
        return None;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        // An unreadable file is usually a CC exiting and removing its own
        // entry mid-scan — not format drift; skip silently.
        let Ok(bytes) = crate::source::read_bounded_bytes(&path, MAX_REGISTRY_ENTRY_BYTES) else {
            continue;
        };
        let reg = match parse_registry_entry(&bytes) {
            RegistryParse::Entry(reg) => reg,
            RegistryParse::Skip => continue,
            RegistryParse::ShapeDrift(key) => {
                // Warn ONCE per process run, never per scan pass:
                // no upstream text documents the registry's keys, so none can be
                // drift-diffed for them (#247), and a silent key rename would
                // degrade the probe to mtime-only gating with zero signal.
                static SHAPE_DRIFT_WARNED: std::sync::Once = std::sync::Once::new();
                SHAPE_DRIFT_WARNED.call_once(|| {
                    crate::source::drift::shape_drift(
                        crate::source::claude_code::SOURCE_NAME,
                        crate::source::drift::ShapeDrift::RegistryKey { path: &path, key },
                    );
                });
                continue;
            }
        };
        if !pid_alive(reg.pid) {
            continue;
        }
        let claimed_secs = reg.started_at_ms / 1000;
        let start = pid_start(reg.pid);
        if !pins.admits(reg.pid, claimed_secs, start) {
            tracing::debug!(
                pid = reg.pid,
                claimed_secs,
                start = ?start,
                "registry startedAt predates the pid's start; skipping"
            );
            continue;
        }
        live.push(reg);
    }
    pins.retain(pid_start);
    Some(Registry(live))
}

/// Bounds ONE registry entry — real entries are <1 KiB, and the bound keeps
/// junk in the registry dir from ballooning a per-scan read (truncated bytes
/// just fail the JSON parse and are skipped silently).
#[cfg(unix)]
const MAX_REGISTRY_ENTRY_BYTES: u64 = 64 * 1024;

/// One parsed registry entry: the fields the probe and the click need, the
/// job ones recorded from 2.1.353.
#[cfg(unix)]
#[derive(Debug)]
struct RegistryEntry {
    pid: i32,
    session_id: String,
    /// `startedAt` — ms-epoch at which the process took its session, which can be
    /// long after its own start ([`StartPins::admits`]).
    started_at_ms: u64,
    /// `jobId`: this process runs the session as a background job.
    job_id: Option<String>,
    /// `parkedJobId`: the job this process moved its conversation to, under a new
    /// session id. `Esc` back to the conversation doesn't clear it (recorded from
    /// 2.1.353).
    parked_job_id: Option<String>,
    /// `spare`: no conversation has come to this warm worker yet.
    spare: bool,
    /// What [`desktop_link`] makes of `entrypoint` and `hostSessionId`.
    desktop_link: Option<String>,
}

/// One registry-file parse outcome — the seam the #247 drift warn keys on.
/// Routing rule for future keys: a REQUIRED consumed key goes to
/// `ShapeDrift("<key>")`; an additive key's absence is never a parse fail nor
/// drift.
#[cfg(unix)]
#[derive(Debug)]
enum RegistryParse {
    Entry(RegistryEntry),
    /// Skip silently: not JSON at all (a half-written file mid-write) or a
    /// value-level corruption (pid <= 0, empty sessionId) — the keys are
    /// shaped right, so it is not format drift. A wholesale format replacement
    /// lands here too, deliberately: warning on it would let one startup
    /// transient consume the once-per-run breadcrumb a key rename deserves.
    Skip,
    /// Parses as JSON but a consumed key is missing or mistyped — the
    /// undocumented upstream shape changed (#247); the consumer warns once.
    ShapeDrift(&'static str),
}

/// Extract a [`RegistryEntry`] from one registry file.
/// `serde_json::Value` on purpose — the format is undocumented, so we read
/// only the fields the probe and the click need and tolerate everything else changing.
#[cfg(unix)]
fn parse_registry_entry(bytes: &[u8]) -> RegistryParse {
    let parse = || -> Result<RegistryEntry, RegistryParse> {
        let v =
            serde_json::from_slice::<serde_json::Value>(bytes).map_err(|_| RegistryParse::Skip)?;
        let pid = consumed(&v, "pid", serde_json::Value::as_i64)?;
        // The strictly-positive narrowing every JSON pid ingress shares (rationale
        // on `checked_pid`): a corrupt entry must not probe our own group as alive.
        let pid = checked_pid(pid).ok_or(RegistryParse::Skip)?;
        let session_id = consumed(&v, "sessionId", serde_json::Value::as_str)?;
        if session_id.is_empty() {
            return Err(RegistryParse::Skip);
        }
        let started_at_ms = consumed(&v, "startedAt", serde_json::Value::as_u64)?;
        let text = |key| Some(v.get(key)?.as_str()?.to_string());
        Ok(RegistryEntry {
            pid,
            session_id: session_id.to_string(),
            started_at_ms,
            job_id: text("jobId"),
            parked_job_id: text("parkedJobId"),
            spare: v.get("spare").and_then(serde_json::Value::as_bool) == Some(true),
            desktop_link: desktop_link(&v),
        })
    };
    parse().map_or_else(|outcome| outcome, RegistryParse::Entry)
}

/// The link that opens an entry's session in the Claude desktop app, if the app
/// hosts it: each session there is a child of the one app process, so a walk up
/// from its pid shows whichever is open. The keys are undocumented, and no link the
/// app documents opens an existing Code session
/// (<https://support.claude.com/en/articles/14729294-open-claude-desktop-with-a-link>).
/// Recorded on 2026-12-28 from Claude Code 2.1.358, and from desktop app
/// 20.3155.1, whose own session list gives this link.
#[cfg(unix)]
fn desktop_link(entry: &serde_json::Value) -> Option<String> {
    // `-3p`: the app in its third-party mode
    // (<https://claude.com/docs/third-party/claude-desktop/overview.md>), whose entry
    // is unrecorded. The code of app 20.3155.1 gives such a session this name and an id,
    // and its link handler has no case of its own for the mode.
    if !matches!(
        entry.get("entrypoint")?.as_str()?,
        "claude-desktop" | "claude-desktop-3p"
    ) {
        return None;
    }
    let session = entry.get("hostSessionId")?.as_str()?;
    // The id goes into a URL, so it may hold nothing a URL reads as structure.
    let id = session.strip_prefix("local_")?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then(|| format!("claude://claude.ai/epitaxy/{session}"))
}

/// `key`'s value in `v` as `read` takes it, else the shape drift naming `key`:
/// one spelling serves the read and its report.
#[cfg(unix)]
fn consumed<'v, T>(
    v: &'v serde_json::Value,
    key: &'static str,
    read: impl FnOnce(&'v serde_json::Value) -> Option<T>,
) -> Result<T, RegistryParse> {
    v.get(key)
        .and_then(read)
        .ok_or(RegistryParse::ShapeDrift(key))
}

/// `kill(pid, 0)` liveness: Ok = alive and signalable; EPERM = alive but owned
/// by another user; anything else = no such process.
#[cfg(unix)]
pub fn pid_alive(pid: i32) -> bool {
    let Some(pid) = checked_pid(pid.into()).and_then(rustix::process::Pid::from_raw) else {
        return false;
    };
    match rustix::process::test_kill_process(pid) {
        Ok(()) => true,
        Err(e) => e == rustix::io::Errno::PERM,
    }
}

/// Liveness by a handle that a zero-timeout wait finds unsignalled; a process that
/// refuses one, as another user's may, is alive.
#[cfg(windows)]
pub fn pid_alive(pid: i32) -> bool {
    use crate::source::exit_watch::{Opened, open_process};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::WAIT_TIMEOUT;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    checked_pid(pid.into()).is_some_and(|pid| match open_process(pid) {
        // SAFETY: the handle is open with SYNCHRONIZE, and a zero timeout only polls.
        Opened::Handle(handle) => unsafe {
            WaitForSingleObject(handle.as_raw_handle(), 0) == WAIT_TIMEOUT
        },
        Opened::AlreadyDead => false,
        Opened::Failed(_) => true,
    })
}

/// The sessions registry is a SIBLING of the projects root. Derived only when
/// the parent layout matches (the root's file_name is literally `projects`) —
/// a root pointed elsewhere (a test's temp dir) has a parent that could hold an
/// unrelated `sessions/`, so it gets no probe and keeps the pure-mtime gate.
pub(crate) fn cc_sessions_dir(projects_root: &Path) -> Option<PathBuf> {
    if projects_root.file_name().and_then(|n| n.to_str()) != Some("projects") {
        return None;
    }
    projects_root
        .parent()
        // A bare relative `projects` has an EMPTY parent — not a claude home.
        .filter(|home| !home.as_os_str().is_empty())
        .map(|home| home.join("sessions"))
}

#[cfg(test)]
mod liveness_tests {
    use super::*;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use crate::source::proc_start::{PID_START_TOLERANCE_SECS, Start};
    #[cfg(unix)]
    use std::collections::HashSet;

    // Gated with its only callers: on Windows this would be dead code.
    #[cfg(unix)]
    fn write_entry(dir: &Path, name: &str, pid: i64, session_id: &str) {
        // The pid's real start, so the PID-reuse guard vouches for a live one.
        let started = i32::try_from(pid)
            .ok()
            .and_then(pid_start)
            .map_or(0, |start| start.secs);
        write_entry_started(dir, name, pid, session_id, started * 1000);
    }

    #[cfg(unix)]
    fn write_entry_started(dir: &Path, name: &str, pid: i64, session_id: &str, started_ms: u64) {
        std::fs::write(
            dir.join(name),
            serde_json::json!({
                "pid": pid, "sessionId": session_id, "startedAt": started_ms, "status": "idle"
            })
            .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn a_process_this_user_may_not_open_reads_as_alive() {
        // init, or Windows's System: each runs as long as its host does.
        assert!(pid_alive(if cfg!(windows) { 4 } else { 1 }));
    }

    #[test]
    fn a_nonpositive_pid_names_no_process() {
        // A negative one names a process GROUP, and 0 this process's own.
        let own = i32::try_from(std::process::id()).expect("a pid");
        assert!(pid_alive(own));
        assert!(!pid_alive(0) && !pid_alive(-own));
    }

    #[cfg(unix)]
    #[test]
    fn nonpositive_registry_pid_is_dropped_via_checked_pid() {
        for bad in [0i64, -1, -12345] {
            let bytes =
                serde_json::json!({ "pid": bad, "sessionId": "s", "status": "idle" }).to_string();
            assert!(
                matches!(parse_registry_entry(bytes.as_bytes()), RegistryParse::Skip),
                "pid {bad} must be dropped"
            );
        }
        let ok =
            serde_json::json!({ "pid": 4321, "sessionId": "s", "startedAt": 1, "status": "idle" })
                .to_string();
        assert!(matches!(
            parse_registry_entry(ok.as_bytes()),
            RegistryParse::Entry(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn keeps_entry_whose_pid_is_alive_and_binds_its_pid() {
        let dir = tempfile::tempdir().unwrap();
        write_entry(
            dir.path(),
            "self.json",
            i64::from(std::process::id()),
            "alive-session",
        );
        let live = live_cc_session_ids(dir.path()).expect("readable dir is a healthy probe");
        assert!(
            live.contains("alive-session"),
            "an entry with a live pid must be kept, got {live:?}"
        );
        assert_eq!(
            live.pids("alive-session"),
            [std::process::id() as i32],
            "the vouched id must bind to the registry entry's pid"
        );
    }

    #[cfg(unix)]
    #[test]
    fn drops_entry_whose_pid_is_dead() {
        // Spawn-and-reap a real child: its pid is dead once wait() returns.
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let dead_pid = i64::from(child.id());
        child.wait().unwrap();

        let dir = tempfile::tempdir().unwrap();
        write_entry(dir.path(), "dead.json", dead_pid, "dead-session");
        write_entry(
            dir.path(),
            "alive.json",
            i64::from(std::process::id()),
            "alive-session",
        );
        let live = live_cc_session_ids(dir.path()).expect("readable dir is a healthy probe");
        assert!(
            !live.contains("dead-session"),
            "a crashed CC's leftover registry file must not count as live, got {live:?}"
        );
        assert!(
            live.contains("alive-session"),
            "the live sibling must survive the dead entry, got {live:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn malformed_and_incomplete_entries_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let own_pid = i64::from(std::process::id());
        std::fs::write(dir.path().join("garbage.json"), "not json {{{").unwrap();
        std::fs::write(
            dir.path().join("nosid.json"),
            serde_json::json!({ "pid": own_pid }).to_string(),
        )
        .unwrap();
        write_entry(dir.path(), "pid0.json", 0, "group-session");
        std::fs::write(
            dir.path().join("strpid.json"),
            serde_json::json!({ "pid": own_pid.to_string(), "sessionId": "str-pid" }).to_string(),
        )
        .unwrap();
        write_entry(dir.path(), "notes.txt", own_pid, "txt-session");
        write_entry(dir.path(), "valid.json", own_pid, "valid-session");

        let live = live_cc_session_ids(dir.path()).expect("readable dir is a healthy probe");
        assert_eq!(
            live.ids().cloned().collect::<HashSet<_>>(),
            HashSet::from(["valid-session".to_string()]),
            "only the well-formed live entry may survive"
        );
    }

    #[cfg(unix)]
    #[test]
    fn oversized_junk_json_entry_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("huge.json"), vec![b'x'; 256 * 1024]).unwrap();
        write_entry(
            dir.path(),
            "valid.json",
            i64::from(std::process::id()),
            "valid-session",
        );
        let live = live_cc_session_ids(dir.path()).expect("readable dir is a healthy probe");
        assert_eq!(
            live.ids().cloned().collect::<HashSet<_>>(),
            HashSet::from(["valid-session".to_string()]),
            "an oversized junk entry must be ignored, not break the probe"
        );
    }

    #[cfg(unix)]
    #[test]
    fn fifo_named_json_does_not_hang_the_probe() {
        // A writer-less FIFO's blocking open would never return, silently
        // killing the watcher task.
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo.json");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: mkfifo only reads the NUL-terminated path; 0o600 owner-only.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", std::io::Error::last_os_error());
        write_entry(
            dir.path(),
            "valid.json",
            i64::from(std::process::id()),
            "valid-session",
        );
        let live = live_cc_session_ids(dir.path()).expect("readable dir is a healthy probe");
        assert_eq!(
            live.ids().cloned().collect::<HashSet<_>>(),
            HashSet::from(["valid-session".to_string()]),
            "a FIFO entry must be skipped; the live sibling must survive"
        );
    }

    #[test]
    fn missing_dir_is_probe_failure_none() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist");
        assert!(live_cc_session_ids(&missing).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn multi_kib_entry_still_parses_within_the_read_cap() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("padded.json"),
            serde_json::json!({
                "pid": i64::from(std::process::id()),
                "sessionId": "padded-session",
                "startedAt": pid_start(std::process::id() as i32).map_or(0, |start| start.secs) * 1000,
                "future_upstream_key": "y".repeat(8 * 1024),
            })
            .to_string(),
        )
        .unwrap();
        let live = live_cc_session_ids(dir.path()).expect("readable dir is a healthy probe");
        assert!(
            live.contains("padded-session"),
            "an 8 KiB entry sits well under the 64 KiB cap, got {live:?}"
        );
    }

    #[test]
    fn unreadable_dir_is_probe_failure_none() {
        // A FILE where the dir should be makes read_dir fail deterministically.
        let dir = tempfile::tempdir().unwrap();
        let file_not_dir = dir.path().join("sessions");
        std::fs::write(&file_not_dir, b"not a dir").unwrap();
        assert!(live_cc_session_ids(&file_not_dir).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn empty_readable_dir_is_some_empty() {
        let dir = tempfile::tempdir().unwrap();
        let snap = live_cc_session_ids(dir.path()).expect("empty readable dir is healthy");
        assert!(snap.is_empty());
    }

    #[cfg(unix)]
    fn expect_entry(bytes: &[u8]) -> RegistryEntry {
        match parse_registry_entry(bytes) {
            RegistryParse::Entry(e) => e,
            other => panic!("expected a parsed entry, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn parse_registry_entry_requires_started_at() {
        let with = serde_json::json!({
            "pid": 64924, "sessionId": "s", "startedAt": 1_781_109_422_174_u64
        })
        .to_string();
        let entry = expect_entry(with.as_bytes());
        assert_eq!(entry.started_at_ms, 1_781_109_422_174);

        for bad in [
            serde_json::json!({ "pid": 64924, "sessionId": "s" }),
            serde_json::json!({ "pid": 64924, "sessionId": "s", "startedAt": "soon" }),
        ] {
            assert!(
                matches!(
                    parse_registry_entry(bad.to_string().as_bytes()),
                    RegistryParse::ShapeDrift("startedAt")
                ),
                "{bad}"
            );
        }
    }

    /// The keys the probe requires, typed as recorded from CC 2.1.353, beside
    /// one it doesn't: `procStart`, a date string despite its name. The format
    /// is undocumented, so no upstream text pins the rest.
    #[cfg(unix)]
    fn live_shape_entry(pid: i64, session_id: &str) -> String {
        serde_json::json!({
            "pid": pid,
            "sessionId": session_id,
            "startedAt": 1_781_109_422_174_u64,
            "procStart": "Wed Jun 10 16:37:00 2026",
        })
        .to_string()
    }

    #[cfg(unix)]
    #[test]
    fn registry_shape_pin_parses_the_current_live_format() {
        let entry = expect_entry(live_shape_entry(64924, "pinned-session").as_bytes());
        assert_eq!(entry.pid, 64924);
        assert_eq!(entry.session_id, "pinned-session");
        assert_eq!(entry.started_at_ms, 1_781_109_422_174);
    }

    #[cfg(unix)]
    #[test]
    fn renamed_or_mistyped_required_key_is_shape_drift() {
        let renamed_sid = serde_json::json!({ "pid": 64924, "session_id": "s" }).to_string();
        assert!(matches!(
            parse_registry_entry(renamed_sid.as_bytes()),
            RegistryParse::ShapeDrift("sessionId")
        ));
        let nonstring_sid = serde_json::json!({ "pid": 64924, "sessionId": 7 }).to_string();
        assert!(matches!(
            parse_registry_entry(nonstring_sid.as_bytes()),
            RegistryParse::ShapeDrift("sessionId")
        ));
        let renamed_pid = serde_json::json!({ "processId": 64924, "sessionId": "s" }).to_string();
        assert!(matches!(
            parse_registry_entry(renamed_pid.as_bytes()),
            RegistryParse::ShapeDrift("pid")
        ));
        let string_pid = serde_json::json!({ "pid": "64924", "sessionId": "s" }).to_string();
        assert!(matches!(
            parse_registry_entry(string_pid.as_bytes()),
            RegistryParse::ShapeDrift("pid")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn non_json_and_corrupt_values_are_silent_skips_not_drift() {
        assert!(matches!(
            parse_registry_entry(b"{\"pid\": 64924, \"sessionI"),
            RegistryParse::Skip
        ));
        let pid_zero = serde_json::json!({ "pid": 0, "sessionId": "s" }).to_string();
        assert!(matches!(
            parse_registry_entry(pid_zero.as_bytes()),
            RegistryParse::Skip
        ));
        let empty_sid = serde_json::json!({ "pid": 64924, "sessionId": "" }).to_string();
        assert!(matches!(
            parse_registry_entry(empty_sid.as_bytes()),
            RegistryParse::Skip
        ));
    }

    #[cfg(unix)]
    #[test]
    fn shape_drifted_entry_yields_no_vouch() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("drifted.json"),
            serde_json::json!({
                "pid": std::process::id(), "session_id": "drifted-session"
            })
            .to_string(),
        )
        .unwrap();
        write_entry(
            dir.path(),
            "valid.json",
            i64::from(std::process::id()),
            "valid-session",
        );
        let live = live_cc_session_ids(dir.path()).expect("readable dir is a healthy probe");
        assert_eq!(
            live.ids().cloned().collect::<HashSet<_>>(),
            HashSet::from(["valid-session".to_string()]),
            "a shape-drifted entry must not vouch; the well-formed sibling survives"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn recycled_pid_entry_is_dropped_and_matching_one_kept() {
        let own_pid = std::process::id() as i32;
        let own_start = pid_start(own_pid).expect("own start time").secs;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("recycled.json"),
            serde_json::json!({
                "pid": own_pid,
                "sessionId": "recycled-session",
                "startedAt": (own_start - 3600) * 1000
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("genuine.json"),
            serde_json::json!({
                "pid": own_pid,
                "sessionId": "genuine-session",
                "startedAt": own_start * 1000 + 1200
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("claimed.json"),
            serde_json::json!({
                "pid": own_pid,
                "sessionId": "claimed-an-old-spare",
                "startedAt": (own_start + 3600) * 1000
            })
            .to_string(),
        )
        .unwrap();
        let pins = StartPins::new();
        for scan_no in 1..=2 {
            let live = scan(dir.path(), &pins).expect("readable dir is a healthy probe");
            assert_eq!(
                live.hosts().ids().cloned().collect::<HashSet<_>>(),
                HashSet::from(["genuine-session", "claimed-an-old-spare"].map(String::from)),
                "scan {scan_no}: only a claim older than its process is a recycled pid's"
            );
        }
    }

    /// The entries recorded from Claude Code 2.1.353 after `←` moved a
    /// conversation to the background, and of a session agent view started: this
    /// process stands for the terminal's, a child for each background one's.
    #[cfg(unix)]
    #[test]
    fn a_moved_session_is_vouched_where_it_runs_and_clicked_where_it_came_from() {
        let mut worker = crate::test_child::sleeper();
        let (terminal, job) = (std::process::id() as i32, worker.id() as i32);
        let dir = tempfile::tempdir().unwrap();
        let entries = [
            ("in-the-terminal", terminal, serde_json::json!({})),
            (
                "left-behind",
                terminal,
                serde_json::json!({"parkedJobId": "ed97a88f"}),
            ),
            ("moved", job, serde_json::json!({"jobId": "ed97a88f"})),
            ("dispatched", job, serde_json::json!({"jobId": "2ca19626"})),
            (
                "unclaimed",
                job,
                serde_json::json!({"jobId": "ae0af79a", "spare": true}),
            ),
        ];
        register(dir.path(), &entries);
        // Read, then reap, then assert: a panicking assert would leak the sleeper.
        let hosts = live_cc_session_ids(dir.path());
        let sessions = [
            "in-the-terminal",
            "left-behind",
            "moved",
            "dispatched",
            "unclaimed",
            "unknown",
        ];
        let clicked = sessions.map(|id| target_for_session(dir.path(), id));
        let _ = worker.kill();
        let _ = worker.wait();
        let hosts = hosts.expect("a healthy probe");
        assert_eq!(
            sessions.map(|id| hosts.pids(id)),
            [vec![terminal], vec![], vec![job], vec![job], vec![], vec![]]
        );
        assert_eq!(
            clicked,
            [
                Some(FocusTarget::Process(terminal)),
                Some(FocusTarget::Process(terminal)),
                Some(FocusTarget::Process(terminal)),
                None,
                None,
                None
            ],
            "a background session's own process leads to the terminal that started the supervisor"
        );
    }

    /// Registers each session id with its process, claimed at that one's start,
    /// and its other keys.
    #[cfg(unix)]
    fn register(dir: &Path, entries: &[(&str, i32, serde_json::Value)]) {
        for (session_id, pid, keys) in entries {
            let mut entry = keys.clone();
            entry["pid"] = (*pid).into();
            entry["sessionId"] = (*session_id).into();
            entry["startedAt"] = (pid_start(*pid).map_or(0, |start| start.secs) * 1000).into();
            let path = dir.join(format!("{session_id}-{pid}.json"));
            std::fs::write(path, entry.to_string()).unwrap();
        }
    }

    /// [`desktop_link`]'s recorded shape, and each way an entry falls short of it.
    #[cfg(unix)]
    #[test]
    fn a_click_on_a_desktop_session_goes_to_its_link() {
        let me = std::process::id() as i32;
        let desktop =
            |host: &str| serde_json::json!({"entrypoint": "claude-desktop", "hostSessionId": host});
        let target = |keys| {
            let dir = tempfile::tempdir().unwrap();
            register(dir.path(), &[("s", me, keys)]);
            target_for_session(dir.path(), "s")
        };
        for entrypoint in ["claude-desktop", "claude-desktop-3p"] {
            let mut keys = desktop("local_00000000-0000-4000-8000-000000000001");
            keys["entrypoint"] = entrypoint.into();
            assert_eq!(
                target(keys),
                Some(FocusTarget::Link(
                    "claude://claude.ai/epitaxy/local_00000000-0000-4000-8000-000000000001".into()
                )),
                "{entrypoint}"
            );
        }
        for keys in [
            serde_json::json!({}),
            // A `claude -p` that inherits a desktop session's variables (2.1.358).
            serde_json::json!({"entrypoint": "claude-desktop"}),
            serde_json::json!({"hostSessionId": "local_a"}),
            serde_json::json!({"entrypoint": "cli", "hostSessionId": "local_a"}),
            serde_json::json!({"entrypoint": 1, "hostSessionId": "local_a"}),
            serde_json::json!({"entrypoint": "claude-desktop", "hostSessionId": 1}),
            desktop(""),
            desktop("a"),
            desktop("local_"),
            desktop("local_a/../new?q=x"),
            desktop("local_a%2F"),
            desktop("local_é"),
        ] {
            assert_eq!(
                target(keys.clone()),
                Some(FocusTarget::Process(me)),
                "{keys} names no desktop session"
            );
        }
    }

    /// A background worker registers no `hostSessionId`, even when its supervisor
    /// hands it that of a desktop session (recorded from 2.1.358): the link is its
    /// mover's.
    #[cfg(unix)]
    #[test]
    fn a_background_session_opens_where_it_was_moved_from() {
        let mut worker = crate::test_child::sleeper();
        let moved = serde_json::json!({"entrypoint": "cli", "jobId": "ed97a88f"});
        let mover = serde_json::json!({
            "entrypoint": "claude-desktop",
            "hostSessionId": "local_mover",
            "parkedJobId": "ed97a88f",
        });
        let entries = [
            ("moved", worker.id() as i32, moved),
            ("left-behind", std::process::id() as i32, mover),
        ];
        let dir = tempfile::tempdir().unwrap();
        register(dir.path(), &entries);
        // Click, then reap, then assert: a panicking assert would leak the sleeper.
        let clicked = target_for_session(dir.path(), "moved");
        let _ = worker.kill();
        let _ = worker.wait();
        let link = "claude://claude.ai/epitaxy/local_mover".to_owned();
        assert_eq!(clicked, Some(FocusTarget::Link(link)));
    }

    /// The probe's own pins outlive a call: a running pixtuoid keeps the vouch
    /// of an entry it judged before a clock step.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn the_probe_keeps_its_pins_between_calls() {
        let pid = std::process::id() as i32;
        let start = pid_start(pid).expect("own start time");
        let claimed_secs = start.secs - PID_START_TOLERANCE_SECS - 3_600;
        let dir = tempfile::tempdir().unwrap();
        write_entry_started(
            dir.path(),
            "kept.json",
            i64::from(pid),
            "kept",
            claimed_secs * 1000,
        );
        let at_claim = Start {
            secs: claimed_secs,
            ..start
        };
        PINS.admits(pid, claimed_secs, Some(at_claim));
        assert!(
            live_cc_session_ids(dir.path())
                .expect("a healthy probe")
                .contains("kept"),
            "judged once by the probe's pins, the marker holds it"
        );
    }

    /// A session judged before a clock step keeps its vouch, across a torn scan.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn an_entry_judged_before_a_clock_step_keeps_its_vouch() {
        let pid = std::process::id() as i32;
        let start = pid_start(pid).expect("own start time");
        // After the step, the claim CC stamped no longer fits the start read now.
        let claimed_secs = start.secs - PID_START_TOLERANCE_SECS - 3_600;
        let dir = tempfile::tempdir().unwrap();
        let write = || {
            write_entry_started(
                dir.path(),
                "stepped.json",
                i64::from(pid),
                "stepped",
                claimed_secs * 1000,
            );
        };
        write();
        let pins = StartPins::new();
        let vouches = || {
            scan(dir.path(), &pins)
                .expect("a healthy probe")
                .hosts()
                .contains("stepped")
        };
        assert!(
            !vouches(),
            "never judged, the misfit reads as a recycled pid"
        );
        let before_the_step = Start {
            secs: claimed_secs,
            ..start
        };
        pins.admits(pid, claimed_secs, Some(before_the_step));
        assert!(vouches(), "judged once, the marker holds it");
        // Half-written, as a read can find an entry mid-write (`RegistryParse::Skip`).
        std::fs::write(dir.path().join("stepped.json"), "").unwrap();
        assert!(!vouches(), "a torn entry is skipped");
        write();
        assert!(vouches(), "the pin outlives the torn scan");
        assert!(vouches(), "and the scan after it");
    }

    #[cfg(unix)]
    #[test]
    fn a_session_id_two_live_entries_register_binds_both_pids() {
        let mut children = [crate::test_child::sleeper(), crate::test_child::sleeper()];
        let dir = tempfile::tempdir().unwrap();
        let mut expected = children.each_ref().map(|c| c.id() as i32);
        expected.sort_unstable();
        let [low, high] = expected;
        // Under both names, so that the order the folder is read in can't pick
        // the right one by luck.
        let clicked = [[low, high], [high, low]].map(|pids| {
            for (name, pid) in ["aaa.json", "zzz.json"].into_iter().zip(pids) {
                write_entry(dir.path(), name, i64::from(pid), "dup");
            }
            target_for_session(dir.path(), "dup")
        });
        // Probe, then reap, then assert: a panicking assert would leak both
        // sleepers.
        let snapshot = live_cc_session_ids(dir.path());
        for child in &mut children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let live = snapshot.expect("readable dir is a healthy probe");
        assert_eq!(live.ids().cloned().collect::<Vec<_>>(), ["dup"]);
        assert_eq!(live.pids("dup"), expected);
        let largest = Some(FocusTarget::Process(high));
        assert_eq!(
            clicked,
            [largest.clone(), largest],
            "a click takes the largest pid"
        );
        assert_eq!(live.focus_pid("dup"), Some(high), "by the snapshot's rule");
    }

    /// One entry answers the click whole: the other's link never stands in.
    #[cfg(unix)]
    #[test]
    fn a_click_on_a_twice_registered_session_takes_no_link_of_the_smaller_pid() {
        let mut children = [crate::test_child::sleeper(), crate::test_child::sleeper()];
        let mut pids = children.each_ref().map(|c| c.id() as i32);
        pids.sort_unstable();
        let clicked = pids.map(|hosted| {
            let dir = tempfile::tempdir().unwrap();
            let entries = pids.map(|pid| {
                let keys = if pid == hosted {
                    serde_json::json!({"entrypoint": "claude-desktop", "hostSessionId": "local_a"})
                } else {
                    serde_json::json!({})
                };
                ("dup", pid, keys)
            });
            register(dir.path(), &entries);
            target_for_session(dir.path(), "dup")
        });
        // Click, then reap, then assert: a panicking assert would leak both sleepers.
        for child in &mut children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let link = "claude://claude.ai/epitaxy/local_a".to_owned();
        assert_eq!(
            clicked,
            [
                Some(FocusTarget::Process(pids[1])),
                Some(FocusTarget::Link(link))
            ]
        );
    }

    #[test]
    fn sessions_dir_derives_only_from_the_standard_layout() {
        assert_eq!(
            cc_sessions_dir(Path::new("/home/u/.claude/projects")),
            Some(PathBuf::from("/home/u/.claude/sessions"))
        );
        assert_eq!(cc_sessions_dir(Path::new("/tmp/fixture")), None);
        assert_eq!(cc_sessions_dir(Path::new("projects")), None);
    }
}
