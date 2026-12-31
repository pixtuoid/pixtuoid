//! Tests that need the NATIVE watch backend. Their own binary, because `cargo test`
//! runs a binary's tests in one process, where `watcher`'s `fast_watch()` could poll
//! these roots too and leave the native root watch untested.

use std::time::Duration;

use pixtuoid_core::AgentId;
use pixtuoid_core::source::jsonl::JsonlWatcher;
use pixtuoid_core::source::{AgentEvent, DEFAULT_POLL_INTERVAL, Source, Transport};
use tempfile::TempDir;
use tokio::sync::mpsc;

#[path = "watcher/codex_lines.rs"]
#[cfg_attr(
    windows,
    expect(dead_code, reason = "`codex_work_line` is a Unix test's here")
)]
mod codex_lines;
use codex_lines::codex_meta_line;
#[path = "watcher/wait.rs"]
mod wait;
use wait::{collect_for, collect_until, is_call};

#[cfg(target_os = "linux")]
#[path = "watcher/sealed.rs"]
mod sealed;
#[cfg(target_os = "linux")]
use sealed::sealed;

/// Past any native watch setup, short of hanging CI: every wait's hang guard. A wait
/// begun as a source starts is over before that source's first poll.
const DEADLINE: Duration = Duration::from_secs(30);
const _: () = assert!(DEADLINE.as_secs() < DEFAULT_POLL_INTERVAL.as_secs());

/// How long a check listens past its positive event: the same read's events
/// are queued behind it.
const TRAIL: Duration = Duration::from_millis(300);

/// Set far past [`DEADLINE`], so a wait that ends proves the poll did not do
/// the attaching.
const POLL: Duration = Duration::from_secs(3600);

/// The first-sight recency window: a transcript a test just wrote is inside it.
const INITIAL_WINDOW: Duration = Duration::from_secs(60);

fn codex_watcher(root: std::path::PathBuf) -> JsonlWatcher {
    JsonlWatcher::new(root, "codex".to_string())
        .expect("a transcript source")
        .with_initial_window(INITIAL_WINDOW)
        .with_poll_interval(POLL)
}

/// inotify and Windows drop a watch whose directory is deleted, so a root the
/// CLI deletes and recreates must be watched again — by the next event, not
/// the poll.
#[tokio::test]
async fn a_recreated_root_is_rewatched() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("sessions");
    tokio::fs::create_dir(&root).await.unwrap();
    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(64);
    let watcher = codex_watcher(root.clone());
    let handle = tokio::spawn(async move { watcher.run(tx).await });

    let first = "aa000000-0000-7000-8000-0000000000a1";
    write_session(&root, first).await;
    expect_session_start(&mut rx, first, "the root present at boot").await;

    tokio::fs::remove_dir_all(&root).await.unwrap();
    tokio::fs::create_dir(&root).await.unwrap();
    let second = "bb000000-0000-7000-8000-0000000000b2";
    write_session(&root, second).await;
    expect_session_start(&mut rx, second, "a session under the recreated root").await;
    assert!(!handle.is_finished(), "the watcher stopped: {handle:?}");
    handle.abort();
}

/// An empty anchor's own removal must wake a reconcile: on Linux an open
/// handle on it would hold back inotify's `DELETE_SELF` until it closed
/// (<https://github.com/torvalds/linux/blob/v7.3/fs/dcache.c#L2693-L2711>),
/// leaving the recreated root to the poll.
#[tokio::test]
async fn a_root_recreated_under_a_removed_empty_anchor_is_watched() {
    let dir = TempDir::new().unwrap();
    let home = dir.path().join(".copilot");
    tokio::fs::create_dir(&home).await.unwrap();
    let root = home.join("session-state");
    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(64);
    let watcher = codex_watcher(root.clone());
    let handle = tokio::spawn(async move { watcher.run(tx).await });

    // Each step lands after the reconcile the previous one woke.
    let settle = Duration::from_millis(300);
    tokio::time::sleep(settle).await;
    tokio::fs::remove_dir(&home).await.unwrap();
    tokio::time::sleep(settle).await;
    tokio::fs::create_dir_all(&root).await.unwrap();
    let uuid = "cc000000-0000-7000-8000-0000000000c3";
    write_session(&root, uuid).await;
    expect_session_start(&mut rx, uuid, "a session under the recreated root").await;
    assert!(!handle.is_finished(), "the watcher stopped: {handle:?}");
    handle.abort();
}

/// The anchor watches the root's parent, whose own files (CC's
/// `history.jsonl` beside its projects root) are no transcripts — on Linux
/// and Windows one watcher hosts both watches and routes by path.
#[tokio::test]
async fn a_file_beside_the_root_is_never_decoded() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("projects");
    tokio::fs::create_dir(&root).await.unwrap();
    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(64);
    let watcher = codex_watcher(root.clone());
    let handle = tokio::spawn(async move { watcher.run(tx).await });

    tokio::time::sleep(Duration::from_millis(300)).await;
    let beside = "dd000000-0000-7000-8000-0000000000d4";
    write_session(dir.path(), beside).await;
    let inside = "ee000000-0000-7000-8000-0000000000e5";
    write_session(&root, inside).await;
    let inside_id = AgentId::from_parts("codex", inside);
    let mut events =
        collect_until(&mut rx, "the session inside", |e| is_start(e, &inside_id)).await;
    events.extend(collect_for(&mut rx, TRAIL, "past the session inside").await);
    let beside_id = AgentId::from_parts("codex", beside);
    assert!(
        !events.iter().any(|(_, e)| is_start(e, &beside_id)),
        "a file beside the root was decoded as a session"
    );
    handle.abort();
}

/// Restores the process cwd when dropped.
struct CwdGuard(std::path::PathBuf);

impl Drop for CwdGuard {
    fn drop(&mut self) {
        let _ = std::env::set_current_dir(&self.0);
    }
}

/// A relative root (a relative `CLAUDE_CONFIG_DIR`) absent at boot is watched
/// once it appears, through the anchor `absolute_root` gives it: spelled
/// relative, it would name no ancestor above the cwd, leaving its appearance
/// to the poll.
#[tokio::test]
async fn a_relative_root_absent_at_boot_is_watched_once_it_appears() {
    let dir = TempDir::new().unwrap();
    // Declared after `dir`, so the cwd is restored before the dir is removed.
    let _cwd = CwdGuard(std::env::current_dir().unwrap());
    std::env::set_current_dir(dir.path()).unwrap();
    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(64);
    let watcher = codex_watcher(std::path::PathBuf::from("sessions"));
    let handle = tokio::spawn(async move { watcher.run(tx).await });

    // Past the boot's reconcile, so only the anchor sees the root appear.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let root = dir.path().join("sessions");
    tokio::fs::create_dir(&root).await.unwrap();
    let uuid = "ff000000-0000-7000-8000-0000000000f5";
    write_session(&root, uuid).await;
    expect_session_start(&mut rx, uuid, "a session under the relative root").await;
    assert!(!handle.is_finished(), "the watcher stopped: {handle:?}");
    handle.abort();
}

/// A root spelled through a symlink (a stow-managed `~/.claude`) keys each
/// transcript once: an event spelled otherwise than the scan's listing, as
/// FSEvents resolves it, keys one transcript under two cursors and replays it
/// from the top. notify reports the spelling it watched (notify 9.0.0
/// `lib.rs:510-513`).
#[cfg(unix)]
#[tokio::test]
async fn a_root_under_a_symlink_keys_each_transcript_once() {
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("real");
    tokio::fs::create_dir(&real).await.unwrap();
    std::os::unix::fs::symlink(&real, dir.path().join("link")).unwrap();
    let root = dir.path().join("link").join("sessions");
    tokio::fs::create_dir(&root).await.unwrap();
    decodes_under_one_cursor(&root, &root).await;
}

/// A directory linked inside the root keys each transcript once: the scan
/// follows no link, and an inotify watch that follows one reports a write
/// under each path reaching it (notify's `docs/UPGRADING_V8_TO_V9.md:365-366`
/// at `notify-9.0.0`). Of the native backends built here, only inotify follows
/// a link in a tree (notify 9.0.0 `config.rs:138-140`).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_directory_linked_inside_the_root_keys_each_transcript_once() {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("sessions");
    let real = root.join("real");
    tokio::fs::create_dir_all(&real).await.unwrap();
    std::os::unix::fs::symlink(&real, root.join("alias")).unwrap();
    decodes_under_one_cursor(&root, &real).await;
}

/// Watches `root`, writes a transcript into `dir` before the watch and appends
/// to it after, and asserts it decoded under one cursor.
#[cfg(unix)]
async fn decodes_under_one_cursor(root: &std::path::Path, dir: &std::path::Path) {
    let uuid = "ff000000-0000-7000-8000-0000000000f6";
    write_session(dir, uuid).await;

    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(64);
    let watcher = codex_watcher(root.to_path_buf());
    let handle = tokio::spawn(async move { watcher.run(tx).await });

    let id = AgentId::from_parts("codex", uuid);
    let canary = "ff000000-0000-7000-8000-0000000000f7";
    let canary_id = AgentId::from_parts("codex", canary);
    // The boot scan sees the first transcript; only a live watch sees the
    // canary, written after it, so the append below can't land unwatched.
    let mut events =
        collect_until(&mut rx, "the boot scan's transcript", |e| is_start(e, &id)).await;
    write_session(dir, canary).await;
    events
        .extend(collect_until(&mut rx, "the watch going live", |e| is_start(e, &canary_id)).await);

    // Closed at once: on macOS the write's FSEvents event came only at close.
    std::io::Write::write_all(
        &mut std::fs::OpenOptions::new()
            .append(true)
            .open(dir.join(format!("{uuid}.jsonl")))
            .unwrap(),
        format!("{}\n", codex_lines::codex_work_line()).as_bytes(),
    )
    .unwrap();
    let is_activity = |e: &AgentEvent| is_call(e, &id);
    events.extend(collect_until(&mut rx, "the append's activity", is_activity).await);
    // A second cursor's replay would land beside the activity.
    events.extend(collect_for(&mut rx, TRAIL, "past the activity").await);
    let events: Vec<AgentEvent> = events.into_iter().map(|(_, e)| e).collect();
    let activities = events.iter().filter(|e| is_activity(e)).count();
    assert_eq!(
        activities, 1,
        "one transcript must decode under one cursor: {events:?}"
    );
    handle.abort();
}

/// A subtree inotify can't watch is rescanned at once: a recursive watch
/// reports it as an error and keeps the rest (notify's
/// `docs/UPGRADING_V8_TO_V9.md:306-309` at `notify-9.0.0`), here a directory
/// without read access, which `inotify_add_watch(2)` refuses
/// (<https://man7.org/linux/man-pages/man2/inotify_add_watch.2.html>).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_subtree_inotify_cannot_watch_is_rescanned_at_once() {
    use pixtuoid_core::source::jsonl::ProbeSnapshot;
    let dir = TempDir::new().unwrap();
    // A root reads it anyway, and then this proves nothing.
    let Some(_sealed) = sealed(dir.path()) else {
        return;
    };
    let uuid = "ff000000-0000-7000-8000-0000000000f8";
    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(64);
    let watcher = codex_watcher(dir.path().to_path_buf()).with_liveness_probe(std::sync::Arc::new(
        move || {
            let mut live = ProbeSnapshot::default();
            live.bind_pid(uuid.to_string(), std::process::id() as i32);
            Some(live)
        },
    ));
    let handle = tokio::spawn(async move { watcher.run(tx).await });

    // Each pass vouches the probe's id once, the boot's first.
    let mut passes = 0;
    collect_until(&mut rx, "a pass past the boot's", |e| {
        passes += usize::from(matches!(e, AgentEvent::ProofOfLife { .. }));
        passes == 2
    })
    .await;
    handle.abort();
}

/// codex and omp hold their transcript open for the whole session, and macOS's
/// FSEvents reports a file's writes only at its close
/// (<https://github.com/apple-oss-distributions/xnu/blob/xnu-12377.1.9/bsd/vfs/vfs_vnops.c#L887-L893>).
///
/// Not on Windows, where the first lines written to a file already held open wait for the
/// poll. A transcript already seen, its session ended or not, is looked at sooner there:
/// [`an_append_to_a_published_omp_transcript_decodes_before_the_poll`] holds that, and its
/// doc says why Windows differs.
#[cfg(unix)]
mod held_open {
    use std::io::Write;
    use std::path::Path;

    use pixtuoid_core::source::codex::CodexSource;

    use super::*;

    const HELD: &str = "01a10000-0000-7000-8000-0000000000a1";
    const CANARY: &str = "01a1cafe-0000-7000-8000-0000000000a1";

    /// Where codex keeps `uuid`'s transcript under its root.
    fn rollout(uuid: &str) -> String {
        format!("2026/10/26/rollout-2026-10-26T00-00-00-{uuid}.jsonl")
    }

    /// Runs codex's source on `root`, whose transcript directory exists before the
    /// watch, as a live session's does: inotify reports nothing written into a
    /// directory it has not yet watched. Returns once a closed write there
    /// registers, so the watch is live before a test times its own write.
    async fn watched(root: &Path) -> mpsc::Receiver<(Transport, AgentEvent)> {
        std::fs::create_dir_all(root.join(rollout(HELD)).parent().unwrap()).unwrap();
        let (tx, mut rx) = mpsc::channel(64);
        let sessions_root = root.to_path_buf();
        tokio::spawn(Box::new(CodexSource { sessions_root }).run(tx));
        std::fs::write(root.join(rollout(CANARY)), meta_line(CANARY)).unwrap();
        expect_session_start(&mut rx, CANARY, "the watch going live").await;
        rx
    }

    /// The [`HELD`] transcript, created and kept open.
    fn held(root: &Path) -> std::fs::File {
        std::fs::File::create_new(root.join(rollout(HELD))).unwrap()
    }

    /// codex opens its rollout, then runs `git` before writing the first line
    /// (`codex-rs/rollout/src/recorder.rs:1906-1917`, `:2022-2049` at
    /// `rust-v0.164.0`): the create event's walk finds an empty file.
    #[tokio::test]
    async fn a_late_first_line_registers_without_close_or_poll() {
        let root = TempDir::new().unwrap();
        let mut rx = watched(root.path()).await;
        let mut file = held(root.path());
        // Past the create event's walk.
        tokio::time::sleep(Duration::from_millis(100)).await;
        file.write_all(meta_line(HELD).as_bytes()).unwrap();
        let what = "a first line written after the create event";
        expect_session_start(&mut rx, HELD, what).await;
    }
}

/// omp publishes a new transcript by renaming it into place
/// (<https://github.com/can1357/oh-my-pi/blob/v19.8.14/packages/coding-agent/src/session/session-storage.ts#L755-L792>),
/// then appends to it through one handle it keeps
/// (<https://github.com/can1357/oh-my-pi/blob/v19.8.14/packages/coding-agent/src/session/session-storage.ts#L387-L391>),
/// and NTFS reports such an append only once some handle on the file closes
/// (<https://devblogs.microsoft.com/oldnewthing/20111226-00/?p=8813>). A resumed
/// session's go to a transcript that has ended (`omp/fixtures/resume-hermetic`).
#[tokio::test]
async fn an_append_to_a_published_omp_transcript_decodes_before_the_poll() {
    use std::io::Write;

    use pixtuoid_core::source::omp::OmpSource;

    let dir = TempDir::new().unwrap();
    let root = dir.path().join("sessions");
    let project = root.join("--Users-me-proj--");
    std::fs::create_dir_all(&project).unwrap();
    let publish = |stem: &str| {
        let head = serde_json::json!({
            "type": "session", "version": 3, "id": stem,
            "timestamp": "2026-10-26T00:00:00.000Z", "cwd": "/Users/me/proj"
        });
        let staged = project.join(format!("{stem}.tmp"));
        let path = project.join(format!("{stem}.jsonl"));
        std::fs::write(&staged, format!("{head}\n")).unwrap();
        std::fs::rename(&staged, &path).unwrap();
        (path, AgentId::from_parts("omp", stem))
    };
    let (tx, mut rx) = mpsc::channel::<(Transport, AgentEvent)>(64);
    tokio::spawn(Box::new(OmpSource::single_root(root)).run(tx));

    // Lower-case stems, which the Windows id fold leaves alone.
    let (_, canary) = publish("01a1cafe-0000-7000-8000-0000000000b2");
    collect_until(&mut rx, "the watch going live", |e| is_start(e, &canary)).await;
    let (path, id) = publish("01a10000-0000-7000-8000-0000000000b2");
    collect_until(&mut rx, "the published transcript", |e| is_start(e, &id)).await;

    // The walk that registers the transcript opens it, and that handle closing after the
    // append would report the append. The watcher ends each walk before the next, so a later
    // transcript's start shows the handle closed.
    let (_, later) = publish("01a1beef-0000-7000-8000-0000000000b2");
    collect_until(&mut rx, "a later transcript", |e| is_start(e, &later)).await;
    let mut held = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    let mut append = |line: serde_json::Value| writeln!(held, "{line}").unwrap();
    let call = serde_json::json!({
        "type": "message", "id": "m1", "parentId": null,
        "timestamp": "2026-10-26T00:00:01.000Z",
        "message": { "role": "assistant", "content": [
            { "type": "toolCall", "id": "call_1", "name": "read",
              "arguments": { "path": "NOTE.txt" } }
        ] }
    });
    append(call.clone());
    let what = "an append to the held-open transcript";
    collect_until(&mut rx, what, |e| is_call(e, &id)).await;
    append(serde_json::json!({
        "type": "custom", "customType": "session_exit", "data": {}, "id": "x1",
        "parentId": "m1", "timestamp": "2026-10-26T00:00:02.000Z"
    }));
    let is_end =
        |e: &AgentEvent| matches!(e, AgentEvent::SessionEnd { agent_id, .. } if *agent_id == id);
    collect_until(&mut rx, "the session's end", is_end).await;
    append(call);
    collect_until(&mut rx, "a resume's append", |e| is_call(e, &id)).await;
}

fn is_start(event: &AgentEvent, id: &AgentId) -> bool {
    matches!(event, AgentEvent::SessionStart { agent_id, .. } if agent_id == id)
}

/// The first line of the codex transcript `uuid`.
fn meta_line(uuid: &str) -> String {
    format!("{}\n", codex_meta_line(uuid, "/Users/me/proj"))
}

async fn write_session(root: &std::path::Path, uuid: &str) {
    tokio::fs::write(root.join(format!("{uuid}.jsonl")), meta_line(uuid))
        .await
        .unwrap();
}

/// Waits for `uuid`'s codex session to register.
async fn expect_session_start(
    rx: &mut mpsc::Receiver<(Transport, AgentEvent)>,
    uuid: &str,
    what: &str,
) {
    let want = AgentId::from_parts("codex", uuid);
    collect_until(rx, what, |e| is_start(e, &want)).await;
}
