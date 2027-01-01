use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tracing::{debug, warn};

use crate::AgentId;
use crate::id::path_key;
use crate::source::decoder::{HEAD_BYTES, HeadFilter, HeadVerdict, MetaFile};
use crate::source::first_sight::{
    FolderFields, Life, Registration, SessionRead, Sight, each_life, first_sight_start, last_life,
    last_lives, past_registration, transcript_session,
};
use crate::source::{AgentEvent, Transport};

use super::health::FailureLatch;
use super::liveness::{probe_admits, revouch_gated_files};
use super::root_watch::{DirId, dir_id};
use super::{SourceDecoders, TailActivity, WatchCtx};

/// The path form EVERY id derivation runs on. The `normalize_path_key` fold
/// lives HERE at the seam, not inside each deriver, so every lane mints ONE id
/// per file on Windows while the fixture-fed conformance goldens stay
/// platform-invariant. Identity on Unix.
pub(super) fn id_path(path: &Path) -> std::path::PathBuf {
    std::path::PathBuf::from(path_key(path))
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
    let Some(tail) = read_tail(path).await else {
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
pub(super) fn decode_window(
    window: &[u8],
    path: &Path,
    source: &Arc<str>,
    decoders: SourceDecoders,
) -> Vec<AgentEvent> {
    let transcript = path_key(path);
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

/// [`window_life`] of `path`'s tail; `None` when it can't be read.
pub(super) async fn tail_life(
    path: &Path,
    source: &Arc<str>,
    decoders: SourceDecoders,
) -> Option<Life> {
    window_life(&read_tail(path).await?, path, source, decoders)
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
            // Each that moved was met at its new path.
            ctx.departed.lock().await.clear();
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
        departed: _,
        seen,
        tx,
        window,
        live: _,
        follower,
    } = *ctx;
    // symlink_metadata, not metadata: a directory symlink under the root would
    // recurse unboundedly, or walk foreign `.jsonl` trees into this source's id
    // space. The ROOT itself may still be a symlink — only entries are checked.
    let meta = match tokio::fs::symlink_metadata(path).await {
        Ok(m) => m,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::NotFound {
                // This walk is the last the watcher hears of the path. NotFound ONLY —
                // a transient EACCES must not drop a live session's cursor.
                retire(path, decoders, ctx).await;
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
    let Some(read) = read_span(path, cursor_now..u64::MAX, source, decoders).await else {
        return;
    };
    if read.end == cursor_now {
        return;
    }

    // A file of records holds no life of its own to register or judge.
    if records {
        cursors.lock().await.insert(path.to_path_buf(), read.end);
        for ev in read.decoded {
            if tx.send((Transport::Jsonl, ev)).await.is_err() {
                return;
            }
        }
        return;
    }

    let own = own_agent(path, source, decoders);
    let session_read = SessionRead {
        own,
        shows_activity: read.shows_activity,
        // A known file's read from the top follows a truncation or a re-vouch.
        replays: if known {
            cursor_now == 0
        } else {
            replaying || met_elsewhere(own, decoders, ctx).await
        },
    };
    // A session with no claim, never registered or un-claimed by an exit, and now
    // at work: what comes before this read says its folder, its name and its
    // counts, as a re-vouch's replay of the same file does.
    let revives = cursor_now > 0 && {
        let seen = seen.lock().await;
        let sight = seen.get(path);
        sight.cloned().and_then(Sight::claim).is_none()
            && session_read.registers(sight, &read.decoded)
    };
    let past = match revives {
        true => match read_span(path, 0..cursor_now, source, decoders).await {
            Some(past) => Some(past),
            None => return,
        },
        false => None,
    };
    cursors.lock().await.insert(path.to_path_buf(), read.end);
    let claim = || first_claim(path, decoders, source);
    let mut first = (cursor_now == 0).then(claim);
    if let Some(past) = past {
        // At work, as this read shows, even where it holds sidecar lines alone: Claude
        // Code 2.1.358 writes those apart from a new session's first line of work.
        let past_read = SessionRead {
            replays: true,
            ..session_read
        };
        send_read(path, past, past_read, Some(claim()), decoders, ctx).await;
        // Its past's end is no news, and a resume's first lines may show no life
        // (omp's text-only turn), which registers a path unseen but not one ended.
        let mut seen = seen.lock().await;
        if let Some(Sight::Ended(claim)) = seen.get(path) {
            first.clone_from(claim);
            seen.remove(path);
        }
    }
    send_read(path, read, session_read, first, decoders, ctx).await;
    read_meta_file(path, decoders, ctx).await;
}

/// Drop what the watcher holds of a `path` that is gone, which would leak for the
/// process lifetime.
pub(super) async fn retire(path: &Path, decoders: SourceDecoders, ctx: &WatchCtx<'_>) {
    if ctx.cursors.lock().await.remove(path).is_some() {
        let own = own_agent(path, ctx.source, decoders);
        ctx.departed.lock().await.insert(own);
    }
    ctx.seen.lock().await.remove(path);
}

/// Whether `own`'s transcript was known at another path: Claude Code moves it as
/// its session changes folder
/// (<https://code.claude.com/docs/en/worktrees#transcript-location>), and a rename
/// reports its old path and its new one in no order.
async fn met_elsewhere(own: AgentId, decoders: SourceDecoders, ctx: &WatchCtx<'_>) -> bool {
    ctx.departed.lock().await.contains(&own)
        || (ctx.cursors.lock().await.keys())
            .any(|known| own_agent(known, ctx.source, decoders) == own)
}

/// [`read_lines`] off the runtime's own threads; `None` when `path` can't be
/// read.
async fn read_span(
    path: &Path,
    span: Range<u64>,
    source: &Arc<str>,
    decoders: SourceDecoders,
) -> Option<SpanRead> {
    let read = {
        let (path, source) = (path.to_path_buf(), source.clone());
        move || read_lines(&path, span, &source, decoders)
    };
    let read = tokio::task::spawn_blocking(read).await;
    match read.map_err(std::io::Error::other).flatten() {
        Ok(read) => Some(read),
        Err(e) => {
            warn!(path = ?path, error = %e, "transcript read failed");
            None
        }
    }
}

/// Send one `read` of `path`'s session, judged as `session_read`: each life it
/// holds, led by the registration it makes, if it makes one, on the claim of an
/// earlier read or else on `first`.
async fn send_read(
    path: &Path,
    read: SpanRead,
    session_read: SessionRead,
    mut first: Option<Registration>,
    decoders: SourceDecoders,
    ctx: &WatchCtx<'_>,
) {
    let WatchCtx { seen, tx, .. } = ctx;
    let SpanRead {
        decoded,
        mut folder_fields,
        ..
    } = read;
    let SessionRead { own, replays, .. } = session_read;
    // Declared per read, and per agent a read names: a transcript carries its
    // children's events, and the reducer drops a declaration once no slot holds
    // it, after ends this watcher never hears of (a hook's, a sweep's).
    let agents = last_lives(&decoded);
    let backlog = |replaying| {
        (agents.keys()).map(move |&agent_id| AgentEvent::Backlog {
            agent_id,
            replaying,
        })
    };
    // A replay starts no child it also ends, which would walk in only to leave.
    let walks_in = |ev: &AgentEvent| match ev {
        AgentEvent::SessionStart { agent_id, .. } => {
            let verdict = agents.get(agent_id).copied().flatten();
            Sight::registers(None, true, verdict, replays)
        }
        _ => true,
    };
    for (nth, life) in each_life(decoded, own).into_iter().enumerate() {
        let (claimed, (registration, folder)) = {
            let mut seen = seen.lock().await;
            let mut sight = seen.remove(path);
            let claimed = matches!(sight, Some(Sight::Claimed(_)));
            let (fields, first) = (folder_fields.take(), first.take());
            let sent = Sight::take_in(&mut sight, session_read, &life, fields, first);
            seen.extend(sight.map(|sight| (path.to_path_buf(), sight)));
            (claimed, sent)
        };
        let registers = registration.is_some();
        let ahead = registration
            .into_iter()
            .flat_map(|registration| registration_events(path, registration, claimed, decoders))
            .chain(folder);
        // A replay declares `true` once, before its first life, and `false` after
        // its last; a live read declares `false` before each life, past any first
        // sight.
        let declared = backlog(replays).filter(|_| !replays || nth == 0);
        // A replayed life that is over, on a path that seats no one, would end the
        // desk a hook has given the life after it.
        let over = replays && !claimed && last_life(&life, own) == Some(Life::Ended);
        let life = past_registration(life, own, registers).into_iter();
        for ev in ahead
            .chain(declared)
            .chain(life.filter(|ev| !over && walks_in(ev)))
        {
            if tx.send((Transport::Jsonl, ev)).await.is_err() {
                return;
            }
        }
    }
    for ev in backlog(false).filter(|_| replays) {
        if tx.send((Transport::Jsonl, ev)).await.is_err() {
            return;
        }
    }
}

/// What one read decoded of its whole lines, and where it ended.
#[derive(Default)]
pub(super) struct SpanRead {
    decoded: Vec<AgentEvent>,
    folder_fields: Option<FolderFields>,
    /// Whether any that parses is more than [`TailActivity::SidecarOnly`].
    shows_activity: bool,
    /// Where in the file the next read starts.
    end: u64,
}

/// Decodes `path`'s whole lines in `span`, holding one at a time: a live
/// session's transcript can hold hundreds of megabytes, its events a fraction of
/// that.
pub(super) fn read_lines(
    path: &Path,
    span: Range<u64>,
    source: &str,
    decoders: SourceDecoders,
) -> std::io::Result<SpanRead> {
    use std::io::{BufReader, Read, Seek};

    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(span.start))?;
    let file = BufReader::new(file.take(span.end - span.start));
    let transcript = path_key(path);
    let mut read = SpanRead::default();
    let taken = crate::source::admit::read_whole(file, |line| {
        let Ok(line) = line else {
            warn!(path = ?path, "non-utf8 line skipped");
            return;
        };
        let v: serde_json::Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                debug!(path = ?path, error = %e, "non-json line skipped");
                return;
            }
        };
        FolderFields::keep_first(&mut read.folder_fields, &v, source);
        (read.decoded).extend((decoders.decode_line)(&transcript, source, v));
        read.shows_activity = read.shows_activity
            || (decoders.activity_recency)(line.as_bytes()) != TailActivity::SidecarOnly;
    })?;
    read.end = span.start + taken;
    Ok(read)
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
    let transcript = path_key(path);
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

/// The claim `path` alone makes, before a read from its top.
fn first_claim(path: &Path, decoders: SourceDecoders, source: &str) -> Registration {
    let folder = (decoders.cwd_derive)(path);
    let folder_known = folder.is_some();
    let folder = folder.unwrap_or_default();
    let start = first_sight_start(path, source, id_deriver(decoders), folder);
    Registration::unread(start, folder_known)
}

/// What a read sends of `registration`, of a path `claimed` before it or not,
/// with the name its desk wears.
fn registration_events(
    path: &Path,
    registration: Registration,
    claimed: bool,
    decoders: SourceDecoders,
) -> impl Iterator<Item = AgentEvent> {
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
    registration.into_events().chain(named)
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
        HeadVerdict::Undecided if first.len() == HEAD_FIRST_READ => read_prefix(path, HEAD_BYTES)
            .await
            .map_or(HeadVerdict::Undecided, |head| filter(&head)),
        verdict => verdict,
    }
}

/// At most the last [`TAIL_BYTES`] of a file from a line start (clamped to file size),
/// its last line possibly unterminated, so every reader of a tail judges the
/// same lines. `None` on any I/O error — callers treat that as "nothing to scan".
async fn read_tail(path: &Path) -> Option<Vec<u8>> {
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let file_len = file.metadata().await.ok()?.len();
    let start = file_len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).await.ok()?;
    let mut buf = Vec::with_capacity((file_len - start) as usize);
    file.take(file_len - start)
        .read_to_end(&mut buf)
        .await
        .ok()?;
    buf.drain(..crate::source::admit::first_whole_line(&buf, start == 0));
    Some(buf)
}
