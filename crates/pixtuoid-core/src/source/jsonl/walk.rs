use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tracing::{debug, warn};

use crate::AgentId;
use crate::source::decoder::{HEAD_BYTES, HeadFilter, HeadVerdict, MetaFile};
use crate::source::first_sight::{
    HeadFields, Life, Registration, Sight, each_life, extract_head_fields, first_sight_start,
    holds_life, last_life, past_registration, transcript_session,
};
use crate::source::registry::{cwd_extractor_for, parent_extractor_for};
use crate::source::{AgentEvent, Resolution, TaggedSender, Transport};

use super::health::FailureLatch;
use super::liveness::{probe_admits, revouch_gated_files};
use super::root_watch::{DirId, dir_id};
use super::{SourceDecoders, TailActivity, WatchCtx};

/// Oversized-span skip threshold: a pending span past this is never replayed, nor
/// its calls and tokens totalled, which would read every long transcript whole at
/// boot.
pub(super) const MAX_PENDING_BYTES: u64 = 1 << 20;

/// The path form EVERY id derivation runs on. The `normalize_path_key` fold
/// lives HERE at the seam, not inside each deriver, so every lane mints ONE id
/// per file on Windows while the fixture-fed conformance goldens stay
/// platform-invariant. Identity on Unix.
pub(super) fn id_path(path: &Path) -> std::path::PathBuf {
    std::path::PathBuf::from(crate::id::normalize_path_key(&path.to_string_lossy()))
}

/// First-sight decision, shared by EVERY path that can be the first to see a
/// file: seed the cursor at EOF — suppressing SessionStart — when the session
/// is historical (mtime outside `window`) OR already ended. Unifying the gate
/// here is the #85 fix: a later scan used to bypass it and
/// resurrect an ended/stale session as a phantom live sprite.
///
/// `probe_live` (the liveness vouch) exempts only the RECENCY half — the
/// transcript's own last word, an end, is the source's first-hand report that
/// no vouch outranks: a vouch answers "is the owning process alive", never "is
/// this session over" (omp's fd vouch fires for a bun tool merely READING an
/// old transcript).
async fn should_seed_at_eof(
    meta: &std::fs::Metadata,
    window: Duration,
    path: &Path,
    source: &Arc<str>,
    decoders: SourceDecoders,
    probe_live: bool,
) -> bool {
    let mtime_recent = meta.modified().ok().is_some_and(|m| within(m, window));
    if !mtime_recent && !probe_live {
        return true;
    }
    let Some(tail) = read_tail(path, TAIL_BYTES).await else {
        // An unreadable tail is no evidence that the session is over.
        return false;
    };
    if window_life(&tail, path, source, decoders) == Some(Life::Ended) {
        return true;
    }
    if probe_live {
        return false;
    }
    // Recent-but-unvouched: were those recent bytes the SESSION writing — the
    // only thing mtime ever proxied, and the half CC falsifies?
    match (decoders.activity_recency)(&tail) {
        TailActivity::At(secs) => !within(
            std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(secs),
            window,
        ),
        TailActivity::SidecarOnly => true,
        TailActivity::Unknown => false,
    }
}

/// `elapsed()` Errs when `t` is in the FUTURE (APFS nanosecond clock jitter, a
/// clock-skewed wire stamp), and a future instant is within any window.
fn within(t: std::time::SystemTime, window: Duration) -> bool {
    t.elapsed().unwrap_or(Duration::ZERO) <= window
}

/// How far back from EOF the first-sight predicates read. ONE value for both
/// the lifecycle fold and the activity-recency probe — a split would let a
/// transcript be "ended" and "active" over different bytes.
pub(super) const TAIL_BYTES: u64 = 8192;

/// [`last_life`] of a tail `window`, as [`decode_window`] reads it.
fn window_life(
    window: &[u8],
    path: &Path,
    source: &Arc<str>,
    decoders: SourceDecoders,
) -> Option<Life> {
    let decoded = decode_window(window, path, source, decoders);
    last_life(&decoded, own_agent(path, source, decoders))
}

/// A tail `window`'s lines, an unterminated last one included, decoded by the
/// source's own decoder, the one authority on what they say of its session.
fn decode_window(
    window: &[u8],
    path: &Path,
    source: &Arc<str>,
    decoders: SourceDecoders,
) -> Vec<AgentEvent> {
    let transcript = crate::id::normalize_path_key(&path.to_string_lossy());
    // A verdict, not a read: the read that sends these lines' events
    // breadcrumbs their drift, and a line no read sends costs no events
    // (`source::drift`: "Breadcrumb the condition that costs events"): past a
    // gate, a drifted folder line costs the desk's folder alone.
    tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
        crate::source::admit::parsed(window)
            .flat_map(|v| (decoders.decode_line)(&transcript, source, v))
            .collect()
    })
}

/// [`window_life`] of `path`'s last `bytes`; `None` when they can't be read.
pub(super) async fn tail_life(
    path: &Path,
    bytes: u64,
    source: &Arc<str>,
    decoders: SourceDecoders,
) -> Option<Life> {
    window_life(&read_tail(path, bytes).await?, path, source, decoders)
}

/// The row's session-id deriver: hook slots carry the bare session UUID and
/// nothing heals a slot's session_id, so a raw file-stem disagrees with the
/// hook-created twin forever.
fn id_deriver(decoders: SourceDecoders) -> impl Fn(&Path) -> String {
    move |path| decoders.id_derive.id_for(path)
}

/// The agent `path` is the transcript of.
fn own_agent(path: &Path, source: &str, decoders: SourceDecoders) -> AgentId {
    transcript_session(source, path, id_deriver(decoders)).1
}

#[derive(Default)]
pub(super) struct RootRead {
    pub(super) health: FailureLatch,
    /// Last listed in full (none if absent); another directory's truncated listing clears it.
    last: Option<DirId>,
}

impl RootRead {
    /// Whether a listing ends a failure. An uninstalled CLI's root is absent:
    /// nothing to discover yet, not a failure. A truncated listing is one.
    pub(super) fn recovers(&mut self, dir: Option<&DirId>, truncated: bool) -> bool {
        dir.is_some() && !truncated && self.health.on_success()
    }

    pub(super) fn replays(&mut self, dir: Option<DirId>, truncated: bool) -> bool {
        // Any directory but `last` may hold what no read has seen.
        let replaying = dir != self.last;
        if !truncated {
            self.last = dir;
        } else if replaying {
            // `last` may come back from another's truncated listing holding files no scan saw.
            self.last = None;
        }
        replaying
    }
}

#[derive(Default)]
struct Listing {
    dir: Option<DirId>,
    entries: Vec<PathBuf>,
    truncated_by: Option<std::io::Error>,
}

async fn list_root(root: &Path) -> std::io::Result<Listing> {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let read = match std::fs::read_dir(&root) {
            Ok(read) => read,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Listing::default()),
            Err(e) => return Err(e),
        };
        let mut listing = Listing {
            // After the open: a root replaced meanwhile replays only the names its listing held.
            dir: dir_id(&root)?,
            ..Listing::default()
        };
        for entry in read {
            match entry {
                Ok(entry) => listing.entries.push(entry.path()),
                Err(e) => {
                    listing.truncated_by = Some(e);
                    break;
                }
            }
        }
        Ok(listing)
    })
    .await
    .map_err(std::io::Error::other)?
}

pub(super) async fn scan_root(
    root: &Path,
    decoders: SourceDecoders,
    ctx: &WatchCtx<'_>,
    read: &mut RootRead,
) {
    // A scan admits every transcript in the initial window, and a followed one
    // costs an fd; its pass's reconcile follows only what a live writer holds.
    let ctx = &WatchCtx {
        follower: None,
        ..*ctx
    };
    revouch_gated_files(decoders, ctx).await;
    match list_root(root).await {
        Ok(Listing {
            dir,
            entries,
            truncated_by,
        }) => {
            if read.recovers(dir.as_ref(), truncated_by.is_some()) {
                tracing::info!(root = ?root, "watched root is readable again");
            }
            let replaying = read.replays(dir, truncated_by.is_some());
            for entry in entries {
                walk_jsonl(&entry, decoders, ctx, replaying).await;
            }
            if let Some(e) = truncated_by {
                // Latched, unlike the subdirectory twin below: truncation here
                // hides every remaining PROJECT, and there is only one root.
                if read.health.on_failure() {
                    warn!(
                        root = ?root,
                        error = %e,
                        "watched root listing truncated; some sessions will not be \
                         discovered this pass"
                    );
                }
            }
        }
        Err(e) => {
            if read.health.on_failure() {
                warn!(
                    root = ?root,
                    error = %e,
                    "cannot read watched root; new sessions will not be discovered until it \
                     is readable again"
                );
            }
        }
    }
}

pub(super) async fn walk_jsonl(
    path: &Path,
    decoders: SourceDecoders,
    ctx: &WatchCtx<'_>,
    replaying: bool,
) {
    let WatchCtx {
        source,
        cursors,
        seen,
        tx,
        window,
        live: _,
        follower,
    } = *ctx;
    let SourceDecoders { decode_line, .. } = decoders;
    // symlink_metadata, not metadata: a directory symlink under the root would
    // recurse unboundedly, or walk foreign `.jsonl` trees into this source's id
    // space. The ROOT itself may still be a symlink — only entries are checked.
    let meta = match tokio::fs::symlink_metadata(path).await {
        Ok(m) => m,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound {
                // This walk is the last the watcher hears of the path, so retire its
                // map entries or they leak for the process lifetime. NotFound ONLY —
                // a transient EACCES must not drop a live session's cursor.
                cursors.lock().await.remove(path);
                seen.lock().await.remove(path);
            }
            return;
        }
    };
    use crate::source::admit::{Entry, classify};
    // Shared with the offline drivers, so a fixture can never be recorded from a
    // file production would not read (#931).
    let entry = classify(&meta, path, decoders.classifier);
    if entry == Entry::SkipSymlink {
        // debug!, not warn!: a persistent symlink re-logs on every scan pass.
        debug!(path = ?path, "symlinked entry skipped");
        return;
    }
    if entry == Entry::Recurse {
        match tokio::fs::read_dir(path).await {
            Ok(mut read) => loop {
                match read.next_entry().await {
                    Ok(Some(entry)) => {
                        Box::pin(walk_jsonl(&entry.path(), decoders, ctx, replaying)).await
                    }
                    Ok(None) => break,
                    Err(e) => {
                        // Split from `Ok(None)` for the LOG only; the listing stops
                        // either way. `break` not `continue` — a sticky error spins.
                        debug!(path = ?path, error = %e, "listing truncated");
                        break;
                    }
                }
            },
            // `debug!`, not `scan_root`'s latched `warn!`: subdirs are unbounded and
            // re-walked every scan pass, so a warn here floods.
            Err(e) => debug!(path = ?path, error = %e, "unreadable directory skipped"),
        }
        return;
    }
    let records = match entry {
        Entry::Session => false,
        Entry::Records => true,
        Entry::Recurse | Entry::SkipSymlink | Entry::Skip => return,
    };
    // Judged until it decides, and only before the path is known: an admitted
    // file takes a cursor, a refused one stays refused however it grows, and an
    // undecided one is asked again on its next walk.
    if let Some(filter) = decoders.head_filter.filter(|_| !records) {
        if seen.lock().await.get(path) == Some(&Sight::Refused) {
            return;
        }
        if !cursors.lock().await.contains_key(path) {
            match judge_head(path, filter).await {
                HeadVerdict::Admits => {}
                HeadVerdict::Undecided => {
                    // The file's writer may hold it open before its first line,
                    // which FSEvents then reports only at close: codex can run
                    // `git` in between
                    // (`codex-rs/rollout/src/recorder.rs:2127-2129,2229-2238` at
                    // rust-v0.180.0). Walked again once followed, for a write
                    // that beat the knote.
                    if follower.is_some_and(|follower| follower.follow(path)) {
                        Box::pin(walk_jsonl(path, decoders, ctx, replaying)).await;
                    }
                    return;
                }
                HeadVerdict::Refuses => {
                    seen.lock().await.insert(path.to_path_buf(), Sight::Refused);
                    return;
                }
            }
        }
    }

    let file_len = meta.len();

    let (known, cursor_now): (bool, u64) = {
        let cursors_g = cursors.lock().await;
        let entry = cursors_g.get(path).copied();
        (entry.is_some(), entry.unwrap_or(0))
    };
    // Records name no session of their own, so only their age decides whether
    // the walk that first meets them reads them: the sessions an old file
    // records are as old.
    let historical = || async {
        if records {
            !meta.modified().ok().is_some_and(|m| within(m, window))
        } else {
            let probe_live = probe_admits(path, decoders, ctx).await;
            should_seed_at_eof(&meta, window, path, source, decoders, probe_live).await
        }
    };
    if !known && historical().await {
        cursors.lock().await.insert(path.to_path_buf(), file_len);
        return;
    }
    // A first sight may be a transcript its writer holds open, whose later
    // writes FSEvents reports only at close. Re-measured once followed, so a
    // write that landed before the knote is this walk's to read.
    let file_len = match follower {
        Some(follower) if !known && follower.follow(path) => tokio::fs::symlink_metadata(path)
            .await
            .map_or(file_len, |meta| meta.len()),
        _ => file_len,
    };
    // Reset-to-0 is the LIVE-session resync. Exit-path drains must NOT take it —
    // they pre-park at the new EOF (`park_if_truncated_below_cursor`).
    let cursor_now = if cursor_now > file_len {
        warn!(
            path = ?path,
            file_len,
            cursor = cursor_now,
            "file truncated below cursor, resetting cursor"
        );
        cursors.lock().await.insert(path.to_path_buf(), 0);
        0
    } else {
        cursor_now
    };
    if cursor_now == file_len {
        // Its CLI may write the meta file after the transcript's last line.
        read_meta_file(path, decoders, ctx).await;
        return;
    }
    if file_len - cursor_now > MAX_PENDING_BYTES {
        warn!(
            path = ?path,
            pending = file_len - cursor_now,
            max = MAX_PENDING_BYTES,
            "pending bytes over the cap; skipping backlog to end"
        );
        if records {
            cursors.lock().await.insert(path.to_path_buf(), file_len);
            resend(rescan_skipped_tail(path, decoders, ctx).await, path, tx).await;
            return;
        }
        // A skipped span may bury the session's end, leaving the slot to the
        // slow stale-sweep. Unconditional (a KNOWN file's span can end mid-skip) and
        // cursor-independent, so it must run before the seed below.
        let verdict = tail_life(path, TAIL_BYTES, source, decoders).await;
        // Seed to EOF BEFORE the awaited head-read below, so a concurrent
        // walk_jsonl sees `known` and won't re-enter this branch.
        cursors.lock().await.insert(path.to_path_buf(), file_len);
        if verdict == Some(Life::Ended) {
            // An already-ENDED span stays unregistered: a SessionStart or seeded
            // Task after the SessionEnd just sent would animate a ghost.
            let id = own_agent(path, source, decoders);
            let _ = tx
                .send((
                    Transport::Jsonl,
                    AgentEvent::SessionEnd {
                        agent_id: id,
                        as_child: false,
                    },
                ))
                .await;
            // Ended AFTER the terminator, as a decoded end is below: a pinned
            // claim kept the path "registered" until a watcher restart.
            seen.lock().await.insert(path.to_path_buf(), Sight::Ended);
            return;
        }
        // The span is too big to hold, so the tail is the instrument — a
        // metadata run always lands at the end.
        let tail = read_tail(path, TAIL_BYTES).await;
        let metadata_only = matches!(
            tail.as_deref().map(decoders.activity_recency),
            Some(super::TailActivity::SidecarOnly)
        );
        // Judged on the window `rescan_skipped_tail` reads, wide enough to hold
        // a tool result's whole line.
        let lives = tail_life(path, LOOK_BACK_BYTES, source, decoders).await == Some(Life::Lives);
        // #204: register even on an oversized first sight, or a >1 MB transcript
        // stays invisible until its next small append; the backlog is not replayed.
        // Keys on `seen`, NOT `!known` — a first-sight-GATED file is already `known`,
        // and keying on `!known` left it invisible until a later ≤1 MiB append.
        let registers = Sight::registers(seen.lock().await.get(path), lives, verdict, false);
        // The decoder never reaches a head-borne title once the backlog is
        // skipped, so this bounded read is its only carrier.
        let head = (registers && !metadata_only).then_some(async {
            let head = head_before(path, cursor_now, source, decoders).await;
            HeadFields {
                skipped: true,
                ..head.unwrap_or_default()
            }
        });
        // #222: read before the registration, which takes its folder, and sent
        // after it, or alone: a hook can have made the desk already.
        let buried = rescan_skipped_tail(path, decoders, ctx).await;
        if let Some(Sight::Claimed(claim)) = seen.lock().await.get_mut(path) {
            claim.folder_unconfirmed = true;
        }
        emit_registration(path, decoders, ctx, head, &buried).await;
        resend(buried, path, tx).await;
        read_meta_file(path, decoders, ctx).await;
        return;
    }

    let mut file = match tokio::fs::File::open(path).await {
        Ok(f) => f,
        Err(e) => {
            warn!(path = ?path, error = %e, "open failed");
            return;
        }
    };
    if let Err(e) = file.seek(SeekFrom::Start(cursor_now)).await {
        warn!(path = ?path, error = %e, "seek failed");
        return;
    }
    let mut new_chunk = Vec::with_capacity((file_len - cursor_now) as usize);
    if let Err(e) = file.read_to_end(&mut new_chunk).await {
        warn!(path = ?path, error = %e, "read tail failed");
        return;
    }

    let new_bytes = crate::source::admit::whole(&new_chunk);
    if new_bytes.is_empty() {
        return;
    }
    let new_cursor = cursor_now + new_bytes.len() as u64;
    {
        let mut cursors_g = cursors.lock().await;
        cursors_g.insert(path.to_path_buf(), new_cursor);
    }

    // Normalized like `id_derive` above, or on Windows the hook key and the
    // per-line key disagree and every JSONL event lands on a phantom id.
    let transcript_path_str = crate::id::normalize_path_key(&path.to_string_lossy());

    let mut decoded = Vec::new();
    for line in crate::source::admit::lines(new_bytes) {
        let Ok(s) = line else {
            warn!(path = ?path, "non-utf8 line skipped");
            continue;
        };
        let v: serde_json::Value = match serde_json::from_str(s) {
            Ok(v) => v,
            Err(e) => {
                debug!(path = ?path, error = %e, "non-json line skipped");
                continue;
            }
        };
        decoded.extend(decode_line(&transcript_path_str, source, v));
    }
    // A file of records holds no life of its own to register or judge.
    if records {
        for ev in decoded {
            if tx.send((Transport::Jsonl, ev)).await.is_err() {
                return;
            }
        }
        return;
    }

    let own = own_agent(path, source, decoders);
    let sidecar_only = matches!(
        (decoders.activity_recency)(new_bytes),
        super::TailActivity::SidecarOnly
    );
    // A known file's read from the top follows a truncation or a re-vouch.
    let replays = if known { cursor_now == 0 } else { replaying };
    // Declared per read, and per agent a read names: a transcript carries its
    // children's events, and the reducer drops a declaration once no slot holds
    // it, after ends this watcher never hears of (a hook's, a sweep's).
    let agents: BTreeSet<AgentId> = decoded.iter().map(AgentEvent::agent_id).collect();
    let backlog = |replaying| {
        (agents.iter()).map(move |&agent_id| AgentEvent::Backlog {
            agent_id,
            replaying,
        })
    };
    // `Sight::registers` shows no replayed life that is over; neither is a child's,
    // which would walk in only to leave.
    let over = |child: &AgentId| {
        let said = decoded.iter().filter(|ev| ev.agent_id() == *child);
        *child != own && last_life(said, *child) == Some(Life::Ended)
    };
    let over: BTreeSet<AgentId> = match replays {
        true => agents.iter().copied().filter(over).collect(),
        false => BTreeSet::new(),
    };
    let walks_in = |ev: &AgentEvent| match ev {
        AgentEvent::SessionStart { agent_id, .. } => !over.contains(agent_id),
        _ => true,
    };
    for (nth, life) in each_life(decoded, own).into_iter().enumerate() {
        let verdict = last_life(&life, own);
        let registers = Sight::registers(
            seen.lock().await.get(path),
            holds_life(&life),
            verdict,
            replays,
        );
        let sends = registers && !sidecar_only;
        let head = sends.then_some(async {
            let extract = cwd_extractor_for(source);
            let parent = parent_extractor_for(source);
            let read = extract_head_fields(new_bytes, extract, None, parent);
            if read.lack_the_head(parent)
                && let Some(head) = head_before(path, cursor_now, source, decoders).await
            {
                return head;
            }
            read
        });
        emit_registration(path, decoders, ctx, head, &life).await;
        let life = past_registration(life, own, sends);
        let ended = verdict == Some(Life::Ended);
        // A replay declares `true` once, before its first life, and `false` after
        // its last; a live read declares `false` before each life, past any first
        // sight.
        for ev in backlog(replays)
            .filter(|_| !replays || nth == 0)
            .chain(life.into_iter().filter(walks_in))
        {
            if tx.send((Transport::Jsonl, ev)).await.is_err() {
                return;
            }
        }
        if ended {
            seen.lock().await.insert(path.to_path_buf(), Sight::Ended);
        }
    }
    for ev in backlog(false).filter(|_| replays) {
        if tx.send((Transport::Jsonl, ev)).await.is_err() {
            return;
        }
    }
    read_meta_file(path, decoders, ctx).await;
}

/// Send what `path`'s meta file holds, once: on a walk its registration stands
/// on, the first time the file holds one whole value.
async fn read_meta_file(path: &Path, decoders: SourceDecoders, ctx: &WatchCtx<'_>) {
    let file = match ctx.seen.lock().await.get_mut(path) {
        Some(Sight::Claimed(claim)) => MetaFile::unread(decoders.meta_file, claim, path),
        _ => None,
    };
    let Some((meta_file, file)) = file else {
        return;
    };
    let read = read_prefix(&file, MetaFile::MAX_BYTES).await;
    let transcript = crate::id::normalize_path_key(&path.to_string_lossy());
    let events = match ctx.seen.lock().await.get_mut(path) {
        Some(Sight::Claimed(claim)) => meta_file.take(claim, read, &transcript, ctx.source),
        _ => return,
    };
    for ev in events {
        if ctx.tx.send((Transport::Jsonl, ev)).await.is_err() {
            return;
        }
    }
}

/// Pre-drain guard for the exit-path drains: a transcript truncated/recreated
/// BELOW its cursor at the moment a drain runs would hit `walk_jsonl`'s
/// truncation arm, which re-reads it from 0 inside the drain — re-sending the
/// rewrite's stale events around the end — and stops at its last whole line,
/// leaving an unterminated tail for the walk after the un-claim to judge as
/// new: a ghost revival. Park the cursor at the new EOF instead; only genuinely
/// NEW bytes (len > cursor) re-register. The reset-to-0 re-read stays the right
/// call on the NORMAL walk path, where a live session's truncate-rewrite
/// resyncs from the top.
pub(super) async fn park_if_truncated_below_cursor(path: &Path, ctx: &WatchCtx<'_>) {
    let Ok(meta) = tokio::fs::symlink_metadata(path).await else {
        return;
    };
    let len = meta.len();
    let mut cursors = ctx.cursors.lock().await;
    if let Some(c) = cursors.get_mut(path) {
        *c = (*c).min(len);
    }
}

/// Send `path`'s registration when `head` is `Some`: the one its first sight
/// claimed, else one resolved from `head`, awaited only then. A read of sidecar
/// lines alone, an oversized one judged by its tail, passes `None` even where it
/// registers. Either way the claim takes in what the read `said`. Shared by the
/// normal tail-read path and the oversized path so the two emit IDENTICAL events
/// from one place.
async fn emit_registration(
    path: &Path,
    decoders: SourceDecoders,
    ctx: &WatchCtx<'_>,
    head: Option<impl Future<Output = HeadFields>>,
    said: &[AgentEvent],
) {
    let WatchCtx {
        source, seen, tx, ..
    } = ctx;
    let sends = head.is_some();
    let (claimed, ended) = match seen.lock().await.get(path) {
        Some(Sight::Claimed(_)) => (true, false),
        Some(Sight::Ended) => (false, true),
        _ => (false, false),
    };
    if let Some(head) = head
        && !claimed
    {
        let head = head.await;
        // Content-derived cwd wins; the PATH deriver covers sources carrying
        // none, an empty cwd being what puts a slot on the unknown-cwd short reap.
        let cwd = head
            .cwd
            .or_else(|| (decoders.cwd_derive)(path))
            .unwrap_or_default();
        let registration = Registration {
            start: first_sight_start(path, source, id_deriver(decoders), cwd, head.parent),
            folder_unconfirmed: head.skipped || ended,
            label: head.label,
            meta_read: false,
        };
        seen.lock()
            .await
            .insert(path.to_path_buf(), Sight::Claimed(registration));
    }
    // Before it is sent, so a desk goes straight to the folder and the name the
    // read ends on, not through its head's.
    let registration = match seen.lock().await.get_mut(path) {
        Some(Sight::Claimed(registration)) => {
            registration.take_in(said);
            registration.clone()
        }
        _ => return,
    };
    if !sends {
        return;
    }
    let agent_id = registration.start.agent_id;
    // The session's own name beats its folder's, which every concurrent session
    // in a repo shares.
    let label = (registration.label.clone()).or_else(|| (decoders.path_label)?(path));
    let named = label.map(|label| match claimed {
        // A `Rename` on every live read would clobber a name another producer
        // gave the session since, which `Registration.label` never holds.
        true => AgentEvent::LabelHint { agent_id, label },
        // A first sight renames even a slot a hook created first.
        false => AgentEvent::Rename { agent_id, label },
    });
    for ev in registration.into_events().chain(named) {
        let _ = tx.send((Transport::Jsonl, ev)).await;
    }
}

/// Read a file's first [`HEAD_BYTES`]. Returned raw because first sight pulls
/// each of [`HeadFields`]' fields out of the same bytes — one read, not one per
/// field.
async fn read_head(path: &Path) -> Option<Vec<u8>> {
    read_prefix(path, HEAD_BYTES).await
}

/// The [`HeadFields`] of `path` for a read that starts at `from`; `None` when
/// its head can't be read.
async fn head_before(
    path: &Path,
    from: u64,
    source: &Arc<str>,
    decoders: SourceDecoders,
) -> Option<HeadFields> {
    let bytes = read_head(path).await?;
    let head = extract_head_fields(
        &bytes,
        cwd_extractor_for(source),
        decoders.head_label,
        parent_extractor_for(source),
    );
    let own = own_agent(path, source, decoders);
    let moved_in = |bytes: &[u8]| last_folder(&decode_window(bytes, path, source, decoders), own);
    // The session can have moved: take the last folder the `LOOK_BACK_BYTES`
    // before `from` name, else the last the head names. The read's own folder
    // still wins: `emit_registration` takes it in after.
    let look_back = read_before(path, from, LOOK_BACK_BYTES).await;
    let moved = moved_in(&look_back.unwrap_or_default()).or_else(|| moved_in(&bytes));
    Some(HeadFields {
        skipped: from > 0,
        cwd: moved.or(head.cwd),
        ..head
    })
}

/// The last folder `said` names for `own`.
fn last_folder(said: &[AgentEvent], own: AgentId) -> Option<PathBuf> {
    said.iter().rev().find_map(|ev| match ev {
        AgentEvent::Cwd { agent_id, cwd } if *agent_id == own => Some(cwd.clone()),
        _ => None,
    })
}

async fn read_prefix(path: &Path, cap: usize) -> Option<Vec<u8>> {
    let path = path.to_path_buf();
    let read = move || crate::source::read_bounded_bytes(&path, cap as u64);
    tokio::task::spawn_blocking(read).await.ok()?.ok()
}

/// How much of a new file a head filter reads first: enough for a header, so the
/// boot scan of every old transcript stays cheap. codex's is the longest: it
/// holds its model's `instructions_template`
/// (`codex-rs/models-manager/models.json` at rust-v0.180.0).
pub(super) const HEAD_FIRST_READ: usize = 64 * 1024;

/// `path`'s opening bytes judged by `filter`: the first [`HEAD_FIRST_READ`], then
/// up to [`HEAD_BYTES`] only when those hold no deciding record. A read that
/// fails leaves it [`HeadVerdict::Undecided`], asked again on the path's next walk.
async fn judge_head(path: &Path, filter: HeadFilter) -> HeadVerdict {
    let Some(first) = read_prefix(path, HEAD_FIRST_READ).await else {
        return HeadVerdict::Undecided;
    };
    match filter(&first) {
        HeadVerdict::Undecided if first.len() == HEAD_FIRST_READ => read_head(path)
            .await
            .map_or(HeadVerdict::Undecided, |head| filter(&head)),
        verdict => verdict,
    }
}

/// At most the last `bytes` of a file from a line start (clamped to file size),
/// its last line possibly unterminated, so every reader of a tail judges the
/// same lines. `None` on any I/O error — callers treat that as "nothing to scan".
async fn read_tail(path: &Path, bytes: u64) -> Option<Vec<u8>> {
    let file_len = tokio::fs::metadata(path).await.ok()?.len();
    read_before(path, file_len, bytes).await
}

/// [`read_tail`] of the file as it was when it ended at `end`.
async fn read_before(path: &Path, end: u64, bytes: u64) -> Option<Vec<u8>> {
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let start = end.saturating_sub(bytes);
    file.seek(SeekFrom::Start(start)).await.ok()?;
    let mut buf = Vec::with_capacity((end - start) as usize);
    file.take(end - start).read_to_end(&mut buf).await.ok()?;
    buf.drain(..crate::source::admit::first_whole_line(&buf, start == 0));
    Some(buf)
}

/// How far back a walk looks: from EOF, for what an oversized skip buried; from
/// its cursor, for the last folder of a session no claim holds.
pub(super) const LOOK_BACK_BYTES: u64 = 256 * 1024;

/// Tail-scan an oversized skipped span for what the skip buried: its IN-FLIGHT
/// Task dispatches' `ToolUseStart`s (#222), its last turn bracket, a start or a
/// keyed end, each child end, its last ultracode setting, its last folder, each
/// turn its CLI's own reviewer decides, and each agent's last model and level.
/// [`resend`] sends them. Mid-attach to a delegating session whose backlog
/// exceeds `MAX_PENDING_BYTES` never decodes the in-flight dispatch line, leaving
/// the reducer no Task in flight, so the parent never shows Delegating. A
/// re-emitted start shows the turn the session is in; a re-emitted end closes
/// its own turn, and on one ordered stream (the turn ledger's
/// `Brackets::OneStream`) whatever turn the skip buried the end of.
///
/// Tail-window geometry guarantees no false leak: a completion is always LATER
/// in the file than its start, so any windowed start's completion is also in
/// the window. A dispatch or a folder whose every line is buried deeper than
/// [`LOOK_BACK_BYTES`] stays skipped — bounded, documented residual.
///
/// Everything else `decode_line` emits is DISCARDED: this is a seeding scan,
/// not a replay — replaying the window's activity would animate a burst of
/// stale tools.
async fn rescan_skipped_tail(
    path: &Path,
    decoders: SourceDecoders,
    ctx: &WatchCtx<'_>,
) -> Vec<AgentEvent> {
    let Some(buf) = read_tail(path, LOOK_BACK_BYTES).await else {
        return Vec::new();
    };
    let transcript_path_str = crate::id::normalize_path_key(&path.to_string_lossy());
    let mut pending: Vec<(String, AgentEvent)> = Vec::new();
    let mut last_bracket = None;
    let mut last_ultracode = None;
    let mut last_cwd = None;
    let mut reviewers: Vec<AgentEvent> = Vec::new();
    let mut child_ends: Vec<AgentId> = Vec::new();
    let mut last_info: BTreeMap<AgentId, (Option<String>, Option<String>)> = BTreeMap::new();
    for v in crate::source::admit::parsed(&buf) {
        for ev in (decoders.decode_line)(&transcript_path_str, ctx.source, v) {
            match &ev {
                AgentEvent::ToolUseStart {
                    tool_use_id: Some(tuid),
                    detail: Some(d),
                    ..
                } if d.is_task() => {
                    if !pending.iter().any(|(t, _)| t == tuid) {
                        pending.push((tuid.clone(), ev));
                    }
                }
                AgentEvent::ToolUseEnd {
                    tool_use_id: Some(tuid),
                    ..
                } => {
                    pending.retain(|(t, _)| t != tuid);
                }
                AgentEvent::TurnStart { .. } | AgentEvent::TurnEnd { turn: Some(_), .. } => {
                    last_bracket = Some(ev);
                }
                // A child's end its CLI recorded here (a delivered notice, a
                // journal's result), which nothing else re-sends: buried, it
                // would leave the child to the stale sweep.
                AgentEvent::SessionEnd {
                    agent_id,
                    as_child: true,
                } => {
                    if !child_ends.contains(agent_id) {
                        child_ends.push(*agent_id);
                    }
                }
                // No TTL ends ultracode, so a buried exit would leave it on.
                AgentEvent::Ultracode { .. } => last_ultracode = Some(ev),
                AgentEvent::Cwd { .. } => last_cwd = Some(ev),
                // Buried, it would leave each approval of its turn asking.
                AgentEvent::UserActionResolved {
                    by: Resolution::Reviewer(_),
                    ..
                } => reviewers.push(ev),
                // Nothing else restores a buried model or level until the
                // source names it again, and a line may name only one. Kept per
                // agent: a copilot child writes into its root's file.
                AgentEvent::ModelInfo {
                    agent_id,
                    model,
                    effort,
                } => {
                    let (was_model, was_effort) = last_info.entry(*agent_id).or_default();
                    *was_model = model.clone().or(was_model.take());
                    *was_effort = effort.clone().or(was_effort.take());
                }
                _ => {}
            }
        }
    }
    // A start precedes the dispatches of its turn, and an end follows them.
    let (start, end) = match last_bracket {
        Some(start @ AgentEvent::TurnStart { .. }) => (Some(start), None),
        end => (None, end),
    };
    let info = (last_info.into_iter()).filter_map(|(agent_id, (model, effort))| {
        AgentEvent::model_info(agent_id, model.as_deref(), effort.as_deref())
    });
    let ended = (child_ends.into_iter()).map(|agent_id| AgentEvent::SessionEnd {
        agent_id,
        as_child: true,
    });
    let rest = (pending.into_iter().map(|(_, ev)| ev))
        .chain(end)
        .chain(ended)
        .chain(last_ultracode)
        .chain(last_cwd)
        .chain(reviewers)
        .chain(info);
    start.into_iter().chain(rest).collect()
}

/// Send what [`rescan_skipped_tail`] found in `path`.
async fn resend(buried: Vec<AgentEvent>, path: &Path, tx: &TaggedSender) {
    for ev in buried {
        debug!(path = ?path, event = ?ev, "re-emitting from the oversized tail");
        if tx.send((Transport::Jsonl, ev)).await.is_err() {
            return;
        }
    }
}
