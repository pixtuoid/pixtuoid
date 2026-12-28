//! The `native`-only runtime half of the Codex source: the liveness probe
//! (open-rollout FD binding) + `CodexSource` and its `JsonlWatcher` wiring.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

use super::{CodexHomeUnresolved, SOURCE_NAME, codex_home, codex_id_from_path};
use crate::source::jsonl::{JsonlWatcher, ProbeSnapshot};
use crate::source::registry::{FocusProbe, FocusTarget, Native, NativeTranscript};
use crate::source::{Source, TaggedSender};

/// Codex's liveness probe: the rollout UUIDs (in `codex_id_from_path` id-space,
/// so they join the watcher's first-sight gate directly) of every rollout under
/// `sessions_root` held OPEN by a running `codex` process, plus every pid
/// holding each.
///
/// Codex has no session registry (unlike CC's `sessions/<pid>.json`), but a live
/// `codex` process holds its rollout file open in append mode for the whole
/// session, so an open rollout fd IS the first-party liveness signal: pid → open
/// fd → rollout path → UUID.
pub(crate) fn live_codex_rollout_ids(sessions_root: &Path) -> Option<ProbeSnapshot> {
    // `codex_id_from_path` is the SAME fn the registry row installs, so probe
    // ids and first-sight-gate ids cannot drift.
    ProbeSnapshot::from_open_fds(
        sessions_root,
        &["codex"],
        is_rollout_filename,
        codex_id_from_path,
    )
}

fn is_rollout_filename(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()) == Some("jsonl")
        && path
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("rollout-"))
}

/// Source that watches the Codex session transcript directory.
#[derive(Debug)]
pub struct CodexSource {
    /// The watched Codex `sessions` rollout root (`~/.codex/sessions`).
    pub sessions_root: PathBuf,
}

impl CodexSource {
    /// Construct pointed at the default Codex `sessions` rollout root, if
    /// [`codex_home`] resolves.
    pub fn default_paths() -> Option<Self> {
        Some(Self {
            sessions_root: sessions_root().ok()?,
        })
    }
}

impl Source for CodexSource {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    async fn run(self: Box<Self>, tx: TaggedSender) -> Result<()> {
        JsonlWatcher::new(self.sessions_root.clone(), SOURCE_NAME.to_string())
            .context("no transcript row")?
            .with_root_probe(live_codex_rollout_ids)
            .run(tx)
            .await
    }
}

pub(crate) const TRANSCRIPT: NativeTranscript = NativeTranscript {
    activity_recency: None,
    head_label: None,
    derive_label: None,
    cwd_derive: None,
};

pub(crate) const NATIVE: Native = Native {
    root: Some(|| sessions_root().ok()),
    focus_probe: Some(FocusProbe {
        paths: probe_paths,
        present: Path::is_dir,
        target_for_session,
    }),
};

/// The directory under [`codex_home`] that holds Codex's rollouts.
const SESSIONS_DIR: &str = "sessions";

fn sessions_root() -> std::result::Result<PathBuf, CodexHomeUnresolved> {
    Ok(codex_home()?.join(SESSIONS_DIR))
}

fn probe_paths() -> std::result::Result<Vec<PathBuf>, &'static str> {
    sessions_root()
        .map(|root| vec![root])
        .map_err(|unresolved| unresolved.reason())
}

/// The `codex` that runs the live session, unless it is the shared
/// one, keyed by the rollout UUID (the slot's `session_id`) — NOT the rollout
/// path, which comes back kernel-canonicalized from the fd probe and is
/// deliberately not matched on.
fn target_for_session(sessions_root: &Path, uuid: &str) -> Option<FocusTarget> {
    pid_in(&live_codex_rollout_ids(sessions_root)?, sessions_root, uuid).map(FocusTarget::Process)
}

fn pid_in(live: &ProbeSnapshot, sessions_root: &Path, uuid: &str) -> Option<i32> {
    live.focus_pid_but(uuid, &shared_app_servers(sessions_root.parent()?))
}

/// Bounds Codex's pid record, a few short fields.
const MAX_PID_RECORD_BYTES: u64 = 64 * 1024;

/// The app-server a `CODEX_HOME`'s TUIs share by default
/// (<https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/app-server-daemon/README.md?plain=1#L22-L28>),
/// which holds their rollouts open whichever terminal shows them. How Codex was
/// installed picks its record's name
/// (<https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/app-server-daemon/src/lib.rs#L379-L385>).
fn shared_app_servers(codex_home: &Path) -> Vec<i32> {
    ["daemon.pid", "app-server.pid"]
        .iter()
        .filter_map(|name| {
            let record = codex_home.join("app-server-daemon").join(name);
            let record = crate::source::read_bounded_bytes(&record, MAX_PID_RECORD_BYTES).ok()?;
            let record: serde_json::Value = serde_json::from_slice(&record).ok()?;
            crate::source::decoder::checked_pid(record.get("pid")?.as_i64()?)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "019e7762-9ded-7e33-be41-946ecf105bf4";

    #[cfg(unix)]
    #[test]
    fn a_codex_home_that_is_no_directory_disables_the_probe_by_name() {
        let probe = crate::source::registry::descriptor_for(SOURCE_NAME)
            .and_then(|d| d.focus_probe())
            .expect("codex has a focus probe");
        let home = tempfile::tempdir().unwrap();
        let pinned = [
            ("HOME", Some(home.path().as_os_str())),
            ("USERPROFILE", Some(home.path().as_os_str())),
        ];
        temp_env::with_vars(pinned, || {
            temp_env::with_var("CODEX_HOME", Some(home.path().join("codx")), || {
                assert_eq!((probe.paths)(), Err("CODEX_HOME is no directory"));
            });
            temp_env::with_var_unset("CODEX_HOME", || {
                let root =
                    crate::platform::dirs_home_dir().map(|h| h.join(".codex").join("sessions"));
                assert_eq!((probe.paths)().ok(), root.map(|r| vec![r]));
            });
        });
    }

    fn snap_of(root: &Path, paths: Vec<PathBuf>) -> ProbeSnapshot {
        ProbeSnapshot::from_open_fd_pairs(
            root,
            paths.into_iter().map(|p| (42, p)),
            is_rollout_filename,
            codex_id_from_path,
        )
    }

    #[test]
    fn rollout_under_root_yields_its_uuid_bound_to_its_pid() {
        let root = Path::new("/home/u/.codex/sessions");
        // Real layout nests YYYY/MM/DD below the root — the subtree must be
        // admitted, not only direct children.
        let nested = root.join(format!(
            "2026/06/10/rollout-2026-06-10T08-00-00-{UUID}.jsonl"
        ));
        let got = snap_of(root, vec![nested]);
        assert_eq!(
            got.ids().cloned().collect::<Vec<_>>(),
            vec![UUID.to_string()]
        );
        assert_eq!(got.pids(UUID), [42]);
    }

    #[test]
    fn a_shared_rollout_binds_both_holders() {
        // Two live processes holding ONE rollout: a resume overlap.
        let root = Path::new("/home/u/.codex/sessions");
        let path = root.join(format!(
            "2026/06/10/rollout-2026-06-10T08-00-00-{UUID}.jsonl"
        ));
        for pids in [[100, 200], [200, 100]] {
            let got = ProbeSnapshot::from_open_fd_pairs(
                root,
                pids.into_iter().map(|p| (p, path.clone())),
                is_rollout_filename,
                codex_id_from_path,
            );
            assert_eq!(
                got.ids().cloned().collect::<Vec<_>>(),
                vec![UUID.to_string()]
            );
            assert_eq!(
                got.pids(UUID),
                [100, 200],
                "each holder keeps the rollout alive, in both enumeration orders"
            );
        }
    }

    #[test]
    fn a_click_skips_the_shared_app_server() {
        const SERVER: i32 = 200;
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("sessions");
        let path = root.join(format!(
            "2026/06/10/rollout-2026-06-10T08-00-00-{UUID}.jsonl"
        ));
        let clicked = |holders: &[i32]| {
            let live = ProbeSnapshot::from_open_fd_pairs(
                &root,
                holders.iter().map(|&p| (p, path.clone())),
                is_rollout_filename,
                codex_id_from_path,
            );
            pid_in(&live, &root, UUID)
        };
        assert_eq!(clicked(&[SERVER]), Some(SERVER), "no server is recorded");
        let state = home.path().join("app-server-daemon");
        std::fs::create_dir(&state).unwrap();
        for name in ["daemon.pid", "app-server.pid"] {
            let record = state.join(name);
            let started = "Thu Dec 25 08:00:00 2026";
            let json = serde_json::json!({ "pid": SERVER, "processStartTime": started });
            std::fs::write(&record, json.to_string()).unwrap();
            assert_eq!(clicked(&[SERVER]), None, "{name}");
            assert_eq!(clicked(&[100, SERVER]), Some(100), "{name}");
            std::fs::remove_file(record).unwrap();
        }
    }

    #[test]
    fn rollout_outside_root_is_excluded() {
        let root = Path::new("/home/u/.codex/sessions");
        let outside = PathBuf::from(format!("/tmp/elsewhere/rollout-1-{UUID}.jsonl"));
        let got = snap_of(root, vec![outside]);
        assert!(got.is_empty());
    }

    #[test]
    fn non_rollout_files_under_root_are_excluded() {
        let root = Path::new("/home/u/.codex/sessions");
        let wrong_stem = root.join("2026/06/10/history.jsonl");
        let wrong_ext = root.join(format!("2026/06/10/rollout-1-{UUID}.log"));
        let no_ext = root.join("2026/06/10/rollout-noext");
        assert!(snap_of(root, vec![wrong_stem, wrong_ext, no_ext]).is_empty());
    }

    #[test]
    fn live_ids_for_missing_root_is_some_empty_not_a_failure() {
        // Some(empty), not None: None would freeze the negative-vouch ledger
        // forever on machines where codex has never run (#223).
        let missing = Path::new("/definitely/not/a/real/.codex/sessions");
        let snap = live_codex_rollout_ids(missing).expect("absent root is not a probe failure");
        assert!(snap.is_empty());
    }

    #[test]
    fn live_ids_for_unrelated_root_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let snap = live_codex_rollout_ids(dir.path())
            .expect("a healthy system's enumeration must succeed");
        assert!(snap.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn target_for_session_misses_on_unknown_uuid() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(target_for_session(root.path(), "0000-none"), None);
    }
}
