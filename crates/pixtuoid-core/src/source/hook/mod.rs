use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};
use tracing::{debug, warn};

use crate::AgentId;
use crate::source::decoder::{
    PID_STAMP, checked_pid, decode_hook_object, hook_object, hook_source,
};
use crate::source::registry::{FocusChannel, SourceDescriptor};
use crate::source::{AgentEvent, TaggedSender, Transport};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;
#[cfg(unix)]
pub(crate) use unix::SOCKET_FILE_NAME;
// Mechanism, not contract (hence `doc(hidden)`): the binary's logs share the
// socket's per-user `/tmp` fallback and its guard.
#[cfg(unix)]
pub use unix::{owned_tmp_dir, vet_owned_tmp_path, vet_owned_tmp_path_in};
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

/// One accepted hook connection, a Unix stream or a named-pipe instance, read
/// through [`MAX_CONN_BYTES`].
pub(crate) type HookConn = tokio::io::Take<imp::Conn>;

use imp::Client;
pub(crate) use imp::connect;
#[cfg(all(windows, feature = "harness"))]
pub(crate) use windows::our_user_only;
#[cfg(all(windows, test, feature = "harness"))]
pub(crate) use windows::test_support::assert_our_user_only;
#[cfg(all(windows, test))]
pub(crate) use windows::{PIPE_BUSY_BACKOFF, PIPE_BUSY_BOUND};

mod pid_watch;
pub(crate) use pid_watch::HookPidWatch;

mod relay;
mod router;
#[cfg(feature = "harness")]
pub(crate) use relay::drive_wire;
pub use relay::{EndpointStatus, OwnerStatus, endpoint_status};
pub use router::HookRouter;

/// The variable naming the hook endpoint: [`super::claude_code::ClaudeCodeSource::default_socket_path`]
/// reads it, and so does the shim's parity-pinned twin (`tests/socket_path_parity.rs`).
pub const SOCKET_ENV: &str = "PIXTUOID_SOCKET";
/// The long flag the serving commands take for the hook endpoint, read before
/// [`SOCKET_ENV`]: the binary's clap names it from here, so the flag a refusal
/// names is the one they parse.
pub const SOCKET_FLAG: &str = "socket";

/// How a bind refusal that moving the endpoint fixes ends: both settings that
/// choose it, since core can't tell which of them supplied this one.
pub(crate) struct Repoint;

impl std::fmt::Display for Repoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "point --{SOCKET_FLAG} or {SOCKET_ENV} at")
    }
}
pub(crate) const MAX_CONCURRENT_CONNS: usize = 128;
pub(crate) const CONN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// The endpoint `name` private to `dir`: a socket inside it, or on Windows a pipe
/// named after it, since the pipe namespace is machine-wide.
pub fn private_endpoint(dir: &std::path::Path, name: &str) -> PathBuf {
    if cfg!(windows) {
        let tag = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        PathBuf::from(format!(r"\\.\pipe\pixtuoid-{tag}-{name}"))
    } else {
        dir.join(format!("{name}.sock"))
    }
}

/// A live, shared set of connected source ids — the runtime mirror of the binary's
/// `sources::connected`. On lock poison it recovers the set via `into_inner`: the data
/// is always valid (insert/remove/contains never panic), and losing it would
/// mass-evict the office.
#[derive(Debug, Clone, Default)]
pub struct ConnectedSources(Arc<Mutex<HashSet<String>>>);

impl ConnectedSources {
    /// A gate open to `initial`.
    pub fn new(initial: HashSet<String>) -> Self {
        Self(Arc::new(Mutex::new(initial)))
    }

    fn guard(&self) -> MutexGuard<'_, HashSet<String>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether `source_id` passes the gate.
    pub fn is_connected(&self, source_id: &str) -> bool {
        self.guard().contains(source_id)
    }

    /// The set as it stands.
    pub fn snapshot(&self) -> HashSet<String> {
        self.guard().clone()
    }

    /// Open or close the gate to `source_id`.
    pub fn set(&self, source_id: &str, connected: bool) {
        let mut g = self.guard();
        if connected {
            g.insert(source_id.to_string());
        } else {
            g.remove(source_id);
        }
    }
}

/// Typed marker for "another live instance owns the hook endpoint" — bind's ONE
/// recoverable failure. `HookRouter::run` downcasts for it and subscribes to that
/// owner instead of dying. Every other bind error stays fatal → `SourceDeath`.
#[derive(Debug)]
pub struct SocketBusy {
    /// The socket/pipe path a live owner already holds.
    pub(crate) path: PathBuf,
}

impl std::fmt::Display for SocketBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "another pixtuoid instance is listening on {} — close it first, or {Repoint} a \
             different path",
            self.path.display()
        )
    }
}

impl std::error::Error for SocketBusy {}

/// Listener for the shared hook socket (Unix domain socket / Windows named
/// pipe) every CLI's hook shim connects to. Frames + decodes each payload onto
/// the tagged `AgentEvent` channel and relays it to any subscribed instance;
/// optionally attaches a pid-exit watch and the daemon presence side-channel.
#[derive(Debug)]
pub struct HookSocketListener {
    inner: imp::Listener,
    pid_watch: Option<HookPidWatch>,
    presence_tx: Option<PresenceSender>,
    connected: ConnectedSources,
}

pub(crate) type PresenceSender = crate::source::daemon::PresenceSender;

impl HookSocketListener {
    /// Bind the listener at `path`, returning [`SocketBusy`] if a live owner
    /// already holds it (the recoverable-bind case).
    ///
    /// # Errors
    ///
    /// If the socket directory is not an owner-only directory we own, the path is too long,
    /// anything but a dead owner's socket holds the path or its temp name, or the lock or bind
    /// fails. A live owner of the path yields [`SocketBusy`].
    pub async fn bind(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let inner = imp::Listener::bind(&path).await?;
        Ok(Self {
            inner,
            pid_watch: None,
            presence_tx: None,
            connected: ConnectedSources::default(),
        })
    }

    /// Attach a [`HookPidWatch`] so hook payloads carrying a `_pid` register a
    /// process-exit watch (instant `SessionEnd` on an abrupt CLI exit).
    pub(crate) fn with_pid_watch(mut self, pid_watch: Option<HookPidWatch>) -> Self {
        self.pid_watch = pid_watch;
        self
    }

    /// Attach the presence side-channel so daemon payloads decode to presence
    /// deltas (they produce no `AgentEvent`s).
    pub(crate) fn with_presence(mut self, presence_tx: Option<PresenceSender>) -> Self {
        self.presence_tx = presence_tx;
        self
    }

    /// Attach the connection gate a status reports.
    pub(crate) fn with_connected(mut self, connected: ConnectedSources) -> Self {
        self.connected = connected;
        self
    }

    /// Accept connections forever, decoding each hook payload onto `tx` (and, if
    /// wired, the pid-watch / presence side-channel) and relaying it.
    ///
    /// # Errors
    ///
    /// If the connection semaphore closes unexpectedly or, on Windows, the next pipe instance cannot be created.
    pub async fn run(self, tx: TaggedSender) -> Result<()> {
        let (pid_watch, presence_tx) = (self.pid_watch.clone(), self.presence_tx.clone());
        let relay = relay::Relay::new(self.connected.clone());
        self.serve(move |conn| {
            let (tx, pid_watch) = (tx.clone(), pid_watch.clone());
            let (presence_tx, relay) = (presence_tx.clone(), relay.clone());
            async move {
                if let Some(payload) = relay.payload_of(conn).await {
                    handle_conn(payload, tx, pid_watch, presence_tx, Some(relay)).await;
                }
            }
        })
        .await
    }

    /// Accept connections forever, each handed to `handle` under the endpoint
    /// guards, [`CONN_TIMEOUT`] and [`MAX_CONN_BYTES`]: every handler's, so
    /// none can read past them.
    pub(crate) async fn serve<F, Fut>(self, handle: F) -> Result<()>
    where
        F: Fn(HookConn) -> Fut,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        self.inner
            .serve(move |conn| handle(conn.take(MAX_CONN_BYTES)))
            .await
    }
}

/// Per-connection byte ceiling: twice the shim's stamped-line quota (`STDIN_CAP` +
/// `STAMP_HEADROOM`). `lines()` buffers until a newline, so without this
/// an adversarial client could grow the buffer unboundedly for the whole
/// `CONN_TIMEOUT` window × [`MAX_CONCURRENT_CONNS`] slots.
pub(crate) const MAX_CONN_BYTES: u64 = 2 * 1024 * 1024;

/// Breadcrumb for the silent-loss path: the per-connection budget bounds
/// `handle_conn` by DROPPING its future, so no code after the cancelled await
/// ever runs and only a `Drop` impl can record that a payload's already-decoded
/// remainder never reached the reducer. Runtime shutdown reaches this same
/// `Drop`, so the message must not assert WHICH cancellation fired. Disarmed on
/// channel-closed (receiver gone = daemon shutdown): those events are dropped on
/// purpose, not lost.
struct UndeliveredEvents {
    ids: Vec<crate::AgentId>,
    delivered: usize,
}

impl UndeliveredEvents {
    fn new(evs: &[crate::source::AgentEvent]) -> Self {
        Self {
            ids: evs.iter().map(|ev| ev.agent_id()).collect(),
            delivered: 0,
        }
    }

    fn delivered_one(&mut self) {
        self.delivered += 1;
    }

    fn disarm(&mut self) {
        self.delivered = self.ids.len();
    }
}

impl Drop for UndeliveredEvents {
    fn drop(&mut self) {
        let undelivered = &self.ids[self.delivered..];
        if undelivered.is_empty() {
            return;
        }
        let mut agents: Vec<String> = undelivered.iter().map(ToString::to_string).collect();
        // One payload's ids are adjacent by construction, so no sort is needed.
        agents.dedup();
        warn!(
            events = undelivered.len(),
            agents = %agents.join(", "),
            budget = ?CONN_TIMEOUT,
            "hook connection cancelled mid-payload; decoded events never reached the reducer"
        );
    }
}

/// Every agent a payload of `source`'s names, each once, with the channel its
/// pid came by: `handle_conn` binds each to the connection's `_pid` for the
/// abrupt-exit watch, or unbinds the ones the payload ends. The payload is a
/// sighting of that pid whatever it decodes to: registering a slot is the
/// reducer's business. Binding an agent with no slot is harmless, since its exit
/// `SessionEnd` is a reducer no-op. At most one target per agent: a payload must
/// not corroborate its own pid, and a decoded start can have its `Identity`
/// behind it.
///
/// Dispatches on the same `FocusChannel` as [`patch_identity_pids`], which
/// reads a narrower fact off it: a `ServerStamp` pid ends sessions but is no
/// focus target. A `TranscriptProbe` source is excluded on its own terms: its
/// pid comes from the CLI's own registry via `jsonl::liveness`, which drives
/// its own exit watch, so binding here would only offer a second, weaker
/// answer. omp carries BOTH reapers and no precedence is enforced: on an abrupt
/// kill this watch usually ends the slot first, and the jsonl exit path's
/// trailing rows then land on an exiting slot as no-ops.
fn bind_targets(
    source: &str,
    evs: &[AgentEvent],
) -> std::collections::BTreeMap<AgentId, FocusChannel> {
    match crate::source::registry::descriptor_for(source).map(SourceDescriptor::focus_channel) {
        Some(
            channel @ (FocusChannel::ShimStamp(_)
            | FocusChannel::PluginStamp
            | FocusChannel::ServerStamp),
        ) => evs.iter().map(|e| (e.agent_id(), channel)).collect(),
        _ => std::collections::BTreeMap::new(),
    }
}

/// Stamp the connection's peeked `_pid` onto every `Identity` event of a decoded
/// batch — the per-source decoders never see the payload's `_pid` key, so this is the
/// single patch point; [`decode_hook_object`] gives each start an `Identity` for it.
///
/// The gate is the registry's [`FocusChannel`] capability. `TranscriptProbe`
/// sources are skipped: the shim's resolved pid is the nearest non-shell ancestor, not necessarily the CLI,
/// and `resolve_pid` would take that stamp for a session the probe finds no
/// process holding. The kernel start marker (#527, so the
/// click-time guard can refuse a recycled pid) is read LAZILY on the first
/// accepting Identity, sparing the high-volume non-accepting sources a syscall.
fn patch_identity_pids(evs: &mut [AgentEvent], pid: Option<i32>) {
    let Some(pid) = pid else { return };
    let mut stamp: Option<crate::source::PidIdentity> = None;
    for ev in evs {
        if let AgentEvent::Identity { source, pid: p, .. } = ev {
            let channel = crate::source::registry::descriptor_for(source)
                .map_or(FocusChannel::Unsupported, |d| d.focus_channel());
            if channel.stamps_focus_pid() {
                *p = Some(*stamp.get_or_insert_with(|| crate::source::PidIdentity {
                    pid,
                    started: crate::source::pid_start_marker(pid),
                }));
            }
        }
    }
}

async fn handle_conn(
    stream: impl AsyncRead + Unpin,
    tx: TaggedSender,
    pid_watch: Option<HookPidWatch>,
    presence_tx: Option<PresenceSender>,
    relay: Option<relay::Relay>,
) {
    let reader = BufReader::new(stream);
    let mut lines = reader.lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                if line.trim().is_empty() {
                    continue;
                }
                let v: serde_json::Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(e) => {
                        warn!(error = %e, "malformed hook line skipped");
                        continue;
                    }
                };
                let obj = match hook_object(&v) {
                    Ok(obj) => obj,
                    Err(e) => {
                        warn!(error = %e, "hook decode error");
                        continue;
                    }
                };
                if let Some(relay) = relay.as_ref() {
                    relay.forward(&line);
                }
                // DAEMON demux, registry-DRIVEN so a 2nd daemon needs NO edit
                // here: `presence_of` returns `None` for every agent source, and
                // a daemon's payloads decode to presence deltas on the sibling
                // channel instead of `AgentEvent`s.
                if let Some(ptx) = presence_tx.as_ref()
                    && let Some((src, decoded)) = crate::source::registry::presence_of(obj)
                {
                    match decoded {
                        Ok(decoded) => {
                            if let Some(relay) =
                                relay.as_ref().filter(|_| !decoded.updates.is_empty())
                            {
                                relay.sighted(src);
                            }
                            for msg in decoded.into_msgs(src) {
                                let _ = ptx.send(msg);
                            }
                        }
                        Err(e) => warn!(error = %e, "daemon presence decode error"),
                    }
                    // A daemon produces no AgentEvents — never the agent arms.
                    continue;
                }
                // The shim-supplied CLI pid, deliberately NOT gated on `pid_watch`:
                // a platform with no exit-watch backend, or one that failed to
                // init, must not take the focus-jump pid cache down with it —
                // only the BIND below needs the watch.
                let pid = obj
                    .get(PID_STAMP)
                    .and_then(serde_json::Value::as_i64)
                    .and_then(checked_pid);
                match decode_hook_object(obj) {
                    // One payload can decode to multiple events (#221) — sent in
                    // order on the same channel, so the reducer registers with
                    // real identity before the activity event applies.
                    Ok(evs) => {
                        // Not beside the forward: a payload that decodes to
                        // nothing is no sign of its CLI.
                        let source = hook_source(obj);
                        if let (Some(relay), Some(source)) =
                            (relay.as_ref().filter(|_| !evs.is_empty()), source)
                        {
                            relay.sighted(source);
                        }
                        let mut left = Vec::new();
                        if let (Some(pid), Some(watch), Some(source)) =
                            (pid, pid_watch.as_ref(), source)
                        {
                            for (agent_id, channel) in bind_targets(source, &evs) {
                                let last = evs.iter().rfind(|ev| ev.agent_id() == agent_id);
                                if matches!(last, Some(AgentEvent::SessionEnd { .. })) {
                                    left.push((watch, pid, agent_id));
                                } else {
                                    watch.note(pid, agent_id, channel);
                                }
                            }
                        }
                        let mut evs = evs;
                        patch_identity_pids(&mut evs, pid);
                        let mut undelivered = UndeliveredEvents::new(&evs);
                        for ev in evs {
                            debug!(?ev, "hook event");
                            if tx.send((Transport::Hook, ev)).await.is_err() {
                                undelivered.disarm();
                                return;
                            }
                            undelivered.delivered_one();
                        }
                        // Past the sends: an end the connection's timeout drops is left to
                        // the process's exit.
                        for (watch, pid, agent_id) in left {
                            watch.leave(pid, agent_id);
                        }
                    }
                    Err(e) => warn!(error = %e, "hook decode error"),
                }
            }
            Ok(None) => return,
            Err(e) => {
                warn!(error = %e, "hook conn read error");
                return;
            }
        }
    }
}

/// What [`handle_conn`] sends for a connection of `bytes`.
#[cfg(all(test, feature = "harness"))]
pub(crate) async fn conn_events(bytes: &[u8]) -> Vec<AgentEvent> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    handle_conn(bytes, tx, None, None, None).await;
    let mut events = Vec::new();
    while let Ok((_, event)) = rx.try_recv() {
        events.push(event);
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentId;
    use crate::source::AgentEvent;
    use crate::source::decoder::{SOURCE_STAMP, test_decode};
    use crate::source::registry::Corroboration;
    use tokio::io::AsyncWriteExt;

    #[test]
    fn patch_identity_pids_stamps_only_identity_events() {
        let id = AgentId::from_parts("omp", "ses_x");
        let mut evs = vec![
            AgentEvent::Identity {
                agent_id: id,
                source: "omp".into(),
                session_id: "ses_x".into(),
                cwd: None,
                pid: None,
            },
            AgentEvent::ToolUseStart {
                agent_id: id,
                tool_use_id: None,
                detail: None,
                copy_id: None,
            },
        ];
        patch_identity_pids(&mut evs, Some(i32::MAX));
        assert!(
            matches!(evs[0], AgentEvent::Identity { pid: Some(p), .. } if p.pid == i32::MAX && p.started.is_none()),
            "Identity stamped"
        );
        patch_identity_pids(&mut evs, None);
        assert!(
            matches!(evs[0], AgentEvent::Identity { pid: Some(p), .. } if p.pid == i32::MAX && p.started.is_none())
        );
    }

    #[test]
    fn patch_identity_pids_stamps_only_a_focus_target() {
        for source in [
            "claude-code",
            "codex",
            "copilot",
            "opencode",
            "hermes",
            "jcode",
        ] {
            let mut evs = vec![AgentEvent::Identity {
                agent_id: AgentId::from_parts(source, "ses_t"),
                source: source.into(),
                session_id: "ses_t".into(),
                cwd: None,
                pid: None,
            }];
            patch_identity_pids(&mut evs, Some(i32::MAX));
            assert!(
                matches!(evs[0], AgentEvent::Identity { pid: None, .. }),
                "{source} Identity must stay pid: None"
            );
        }
        for source in ["antigravity", "codewhale", "reasonix", "omp"] {
            let mut evs = vec![AgentEvent::Identity {
                agent_id: AgentId::from_parts(source, "ses_t"),
                source: source.into(),
                session_id: "ses_t".into(),
                cwd: None,
                pid: None,
            }];
            patch_identity_pids(&mut evs, Some(i32::MAX));
            assert!(
                matches!(evs[0], AgentEvent::Identity { pid: Some(p), .. } if p.pid == i32::MAX && p.started.is_none()),
                "{source} Identity must be stamped"
            );
        }
    }

    /// The guard `handle_conn` relies on: a batch yields at most ONE sighting per
    /// agent, so a payload can never corroborate its own pid. Pinned directly
    /// (the handle_conn-level test would pass with the dedupe deleted); the
    /// live pin is `an_omp_session_batch_pairs_start_and_identity_and_binds_once_trusted`.
    #[test]
    fn a_batch_yields_one_bind_target_per_agent() {
        let id = AgentId::from_parts("codewhale", "sess-A");
        let batch = [
            AgentEvent::SessionStart {
                agent_id: id,
                source: "codewhale".into(),
                session_id: "sess-A".into(),
                cwd: "/r".into(),
                parent_id: None,
            },
            AgentEvent::Identity {
                agent_id: id,
                source: "codewhale".into(),
                session_id: "sess-A".into(),
                cwd: None,
                pid: None,
            },
        ];
        assert_eq!(
            bind_targets("codewhale", &batch).len(),
            1,
            "two events for one agent must collapse to one sighting"
        );
        assert_eq!(
            bind_targets("codewhale", &batch).get(&id),
            Some(&pid_watch::GUESS),
            "codewhale is ShimStamp(Twice) — its pid is a guess and needs corroborating"
        );
    }

    /// Among `ShimStamp` sources, only an `OnceViaShell` one acts on its first
    /// sighting; a `Twice` one waits for a second.
    #[test]
    fn corroboration_is_per_source() {
        let target = |source: &str| {
            let id = AgentId::from_parts(source, "s");
            let ev = AgentEvent::Identity {
                agent_id: id,
                source: source.into(),
                session_id: "s".into(),
                cwd: None,
                pid: None,
            };
            bind_targets(source, &[ev]).get(&id).copied()
        };
        assert_eq!(
            target("kimi"),
            Some(FocusChannel::ShimStamp(Corroboration::OnceViaShell))
        );
        assert_eq!(target("codewhale"), Some(pid_watch::GUESS));
        assert_eq!(target("jcode"), None);
    }

    /// A real start's batch pairs it with an `Identity`, so the collapse the guard
    /// above pinned synthetically is load-bearing — and a PluginStamp pid needs no
    /// corroboration.
    #[test]
    fn an_omp_session_batch_pairs_start_and_identity_and_binds_once_trusted() {
        let evs = test_decode(crate::source::omp::SOURCE_NAME, &serde_json::json!({
            "type": "session_start",
            "sessionFile": "/h/.omp/agent/sessions/-repo/2026-08-30T01-00-00-000Z_01a00000-0000-7000-8000-000000000001.jsonl",
            "sessionId": "01a00000-0000-7000-8000-000000000001",
            "cwd": "/repo",
        }))
        .unwrap();
        assert!(
            matches!(
                &evs[..],
                [AgentEvent::SessionStart { .. }, AgentEvent::Identity { .. }]
            ),
            "the pair this test exists for: {evs:?}"
        );
        let targets = bind_targets("omp", &evs);
        assert_eq!(targets.len(), 1, "the pair must collapse to one sighting");
        assert_eq!(
            targets.values().next(),
            Some(&pid_watch::FACT),
            "a PluginStamp pid is the CLI's own — no corroboration"
        );

        // The switch batch: the current id's Start+Identity pair still collapses
        // to one trusted sighting, and the ended id is a target too, which
        // `handle_conn` unbinds.
        let evs = test_decode(crate::source::omp::SOURCE_NAME, &serde_json::json!({
            "type": "session_switch",
            "sessionFile": "/h/.omp/agent/sessions/-repo/2026-08-30T01-00-00-000Z_01a00000-0000-7000-8000-000000000002.jsonl",
            "previousSessionFile": "/h/.omp/agent/sessions/-repo/2026-08-30T01-00-00-000Z_01a00000-0000-7000-8000-000000000001.jsonl",
            "sessionId": "01a00000-0000-7000-8000-000000000002",
            "cwd": "/repo",
        }))
        .unwrap();
        assert_eq!(
            evs.len(),
            3,
            "End(prev) + Start(cur) + Identity(cur): {evs:?}"
        );
        let targets = bind_targets("omp", &evs);
        assert_eq!(
            targets.into_values().collect::<Vec<_>>(),
            [pid_watch::FACT; 2],
            "one target per id, the ended one's included"
        );
    }

    /// omp's `/resume` opens a session another omp is still writing, and its `/new`
    /// leaves one (each observed on the 19.9.0 linux-x64 binary): a kill of the
    /// process that only opened it ends nothing, and a process that left it holds
    /// nothing.
    #[tokio::test]
    async fn a_session_ends_with_the_last_process_that_holds_it() {
        let pid_of = |child: &std::process::Child| i32::try_from(child.id()).expect("a pid");
        let session = |n: u8| format!("/h/sessions/-r/2026-12-31T00-00-00-000Z_{n}.jsonl");
        let id = |n: u8| {
            let start = serde_json::json!({"type": "session_start", "sessionFile": session(n)});
            test_decode("omp", &start).expect("a start decodes")[0].agent_id()
        };
        for leaves in [false, true] {
            let (tx, mut rx) = tokio::sync::mpsc::channel(32);
            let Some(watch) = HookPidWatch::spawn(tx.clone()) else {
                return; // no exit-watch backend on this platform — nothing to assert
            };
            let [mut writer, mut opener] = [(); 2].map(|()| crate::test_child::sleeper());
            let omp = |event: &str, pid, now, was: Option<u8>| {
                serde_json::json!({
                    SOURCE_STAMP: "omp", "type": event, "cwd": "/r", "_pid": pid,
                    "sessionFile": session(now), "previousSessionFile": was.map(session),
                })
            };
            let mut wire = vec![
                omp("session_start", pid_of(&writer), 1, None),
                omp("session_start", pid_of(&opener), 2, None),
                omp("session_switch", pid_of(&opener), 1, Some(2)),
            ];
            if leaves {
                wire.push(omp("session_switch", pid_of(&writer), 3, Some(1)));
            }
            let wire = wire.iter().map(|v| format!("{v}\n")).collect::<String>();
            handle_conn(wire.as_bytes(), tx, Some(watch.clone()), None, None).await;
            while rx.try_recv().is_ok() {}

            let witness = AgentId::from_parts("omp", "witness");
            watch.note(pid_of(&opener), witness, pid_watch::FACT);
            opener.kill().expect("kill the opener");
            let _ = opener.wait();
            let ended = pid_watch::ended_through(&mut rx, witness).await;
            assert_eq!(ended.contains(&id(1)), leaves, "leaves {leaves}: {ended:?}");
            writer.kill().expect("kill the writer");
            let _ = writer.wait();
            let last = id(if leaves { 3 } else { 1 });
            assert_eq!(pid_watch::ended_through(&mut rx, last).await, [last]);
        }
    }

    #[tokio::test]
    async fn a_process_exit_ends_a_session_whose_own_end_timed_out() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let Some(watch) = HookPidWatch::spawn(tx.clone()) else {
            return; // no exit-watch backend on this platform — nothing to assert
        };
        let mut omp = crate::test_child::sleeper();
        let line = |event: &str| {
            let v = serde_json::json!({
                SOURCE_STAMP: "omp", "type": event, "sessionId": "s", "_pid": omp.id(),
            });
            format!("{v}\n")
        };
        let (start, end) = (line("session_start"), line("session_shutdown"));
        let conn = |wire| handle_conn(wire, tx.clone(), Some(watch.clone()), None, None);
        conn(start.as_bytes()).await;
        conn(start.as_bytes()).await;
        let brief = std::time::Duration::from_millis(50);
        let sent = tokio::time::timeout(brief, conn(end.as_bytes())).await;
        assert!(sent.is_err(), "the channel is full, so the end waits");
        while rx.try_recv().is_ok() {}

        omp.kill().expect("kill omp");
        let _ = omp.wait();
        let id = AgentId::from_parts("omp", "s");
        assert_eq!(pid_watch::ended_through(&mut rx, id).await, [id]);
    }

    #[test]
    fn a_source_whose_stamp_is_untrusted_binds_nothing() {
        for source in ["claude-code", "codex"] {
            let id = AgentId::from_parts(source, "s");
            let ev = AgentEvent::SessionStart {
                agent_id: id,
                source: source.into(),
                session_id: "s".into(),
                cwd: "/r".into(),
                parent_id: None,
            };
            assert!(
                bind_targets(source, &[ev]).is_empty(),
                "{source} declares its shim stamp untrusted; it must not bind"
            );
        }
    }

    #[test]
    fn every_event_makes_its_agent_a_target() {
        let id = AgentId::from_parts("opencode", "ses_x");
        for ev in [
            AgentEvent::SessionStart {
                agent_id: id,
                source: "opencode".into(),
                session_id: "ses_x".into(),
                cwd: "/r".into(),
                parent_id: None,
            },
            AgentEvent::Identity {
                agent_id: id,
                source: "opencode".into(),
                session_id: "ses_x".into(),
                cwd: None,
                pid: None,
            },
            AgentEvent::ToolUseStart {
                agent_id: id,
                tool_use_id: None,
                detail: None,
                copy_id: None,
            },
            AgentEvent::ToolUseEnd {
                agent_id: id,
                tool_use_id: None,
            },
            AgentEvent::turn_end(id),
            AgentEvent::user_action_request(
                id,
                Some("x".into()),
                crate::source::RequestKeys::default(),
            ),
            AgentEvent::SessionEnd {
                agent_id: id,
                as_child: false,
            },
        ] {
            assert_eq!(
                bind_targets("opencode", std::slice::from_ref(&ev))
                    .into_iter()
                    .collect::<Vec<_>>(),
                [(id, FocusChannel::ServerStamp)],
                "{ev:?} must name its agent as a target; opencode's server stamps its own pid, so no corroboration"
            );
        }
    }

    use crate::test_capture::capture_warns;

    // Decodes to THREE events (Identity + ToolUsePending + ToolUseStart) — the
    // shape the mid-payload loss path needs: more than one event per payload.
    const PRE_TOOL_USE_LINE: &[u8] =
        b"{\"_pixtuoid_source\":\"claude-code\",\"hook_event_name\":\"PreToolUse\",\
        \"session_id\":\"ses-abc\",\
        \"transcript_path\":\"/p/ses-abc.jsonl\",\
        \"cwd\":\"/repo\",\
        \"tool_name\":\"Bash\",\
        \"tool_input\":{\"command\":\"ls\"},\
        \"tool_use_id\":\"t1\"}\n";

    #[tokio::test]
    async fn handle_conn_decodes_one_line_via_duplex() {
        let (mut client, server) = tokio::io::duplex(4096);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);

        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            None,
            None,
            None,
        ));
        client
            .write_all(
                b"{\"_pixtuoid_source\":\"claude-code\",\"hook_event_name\":\"SessionStart\",\"session_id\":\"s1\",\
                  \"transcript_path\":\"/Users/me/.claude/projects/x/s1.jsonl\"}\n",
            )
            .await
            .unwrap();
        drop(client);

        let (transport, ev) = rx.recv().await.expect("one decoded event");
        assert_eq!(transport, Transport::Hook);
        assert!(matches!(ev, AgentEvent::SessionStart { .. }));
        task.await.unwrap();
    }

    /// The writer is SPAWNED because the payload is ~20× the duplex buffer, so
    /// `write_all` only completes as `handle_conn` drains it: written inline,
    /// anything that stops the drain parks the await forever and the test fails
    /// by HANGING instead of asserting.
    #[tokio::test]
    async fn max_conn_bytes_leaves_headroom_over_the_shim_line_cap() {
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            None,
            None,
            None,
        ));
        let pad = "x".repeat((1 << 20) + (1 << 18));
        let line = format!(
            "{{\"_pixtuoid_source\":\"claude-code\",\"hook_event_name\":\"SessionStart\",\"session_id\":\"s1\",\
             \"transcript_path\":\"/p/s1.jsonl\",\"pad\":\"{pad}\"}}\n"
        );
        let writer = tokio::spawn(async move {
            let _ = client.write_all(line.as_bytes()).await;
            drop(client);
        });
        let (transport, ev) = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("a 1.25 MiB line must decode well inside the 2 MiB conn ceiling")
            .expect("one decoded event");
        assert_eq!(transport, Transport::Hook);
        assert!(matches!(ev, AgentEvent::SessionStart { .. }));
        writer.abort();
        task.abort();
    }

    #[tokio::test]
    async fn handle_conn_routes_openclaw_presence_to_the_side_channel_only() {
        use crate::source::daemon::DaemonPresenceUpdate;
        let (mut client, server) = tokio::io::duplex(4096);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let (ptx, mut prx) =
            tokio::sync::mpsc::unbounded_channel::<crate::source::daemon::PresenceMsg>();

        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            None,
            Some(ptx),
            None,
        ));
        client
            .write_all(
                format!(
                    "{{\"{SOURCE_STAMP}\":\"openclaw\",\"type\":\"gateway_start\",\
                     \"gatewayPort\":18789,\"_pid\":4242}}\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        client
            .write_all(
                b"{\"_pixtuoid_source\":\"claude-code\",\"hook_event_name\":\"SessionStart\",\"session_id\":\"s1\",\
                  \"transcript_path\":\"/Users/me/.claude/projects/x/s1.jsonl\"}\n",
            )
            .await
            .unwrap();
        drop(client);

        let msg = prx.recv().await.expect("one presence update");
        assert_eq!(
            msg.key.source(),
            "openclaw",
            "presence is source-tagged for N-daemon routing"
        );
        assert_eq!(
            msg.key.instance().as_str(),
            "18789",
            "the demux carries the decoder's gateway identity, so N GATEWAYS route too"
        );
        assert!(matches!(
            msg.delta,
            DaemonPresenceUpdate::GatewayUp { pid: Some(4242) }
        ));
        let seen = prx.recv().await.expect("the line's pid follows its update");
        assert!(matches!(
            seen.delta,
            DaemonPresenceUpdate::PidSeen { pid: 4242 }
        ));

        let (transport, ev) = rx.recv().await.expect("one agent event");
        assert_eq!(transport, Transport::Hook);
        assert!(matches!(ev, AgentEvent::SessionStart { .. }));
        task.await.unwrap();
        // Both lines are handled once the connection's task ends.
        assert!(
            prx.try_recv().is_err(),
            "presence carries only the openclaw line's update and pid"
        );
        assert!(
            rx.try_recv().is_err(),
            "the openclaw line emits no AgentEvent"
        );
    }

    // The INVERSE of the routing test above: it FAILS the moment an agent source
    // gains a presence decoder (a dual-natured source), the silent cross-route
    // no other test catches.
    #[tokio::test]
    async fn handle_conn_agent_source_with_pid_never_routes_to_presence() {
        let (mut client, server) = tokio::io::duplex(4096);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let (ptx, mut prx) =
            tokio::sync::mpsc::unbounded_channel::<crate::source::daemon::PresenceMsg>();

        // Spawn with the presence channel ACTIVE so the demux block is entered.
        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            None,
            Some(ptx),
            None,
        ));
        client
            .write_all(
                format!(
                    "{{\"{SOURCE_STAMP}\":\"opencode\",\"type\":\"session.execution.started\",\
                     \"data\":{{\"sessionID\":\"ses_neg\",\"location\":{{\"directory\":\"/repo\"}}}},\
                     \"_pid\":5555}}\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        drop(client);

        let (transport, ev) = rx.recv().await.expect("agent event arrived");
        assert_eq!(transport, Transport::Hook);
        assert!(
            matches!(ev, AgentEvent::SessionStart { .. }),
            "opencode session.execution.started decodes to SessionStart, got {ev:?}"
        );
        assert!(
            prx.try_recv().is_err(),
            "an agent-source payload with _pid must NOT route to presence"
        );
        task.await.unwrap();
    }

    // Deterministic by construction: nothing drains the capacity-1 channel, so
    // the second send can NEVER complete and the timeout always cancels
    // mid-payload regardless of scheduling.
    #[tokio::test]
    async fn cancelled_conn_leaves_breadcrumb_for_undelivered_events() {
        let (mut client, server) = tokio::io::duplex(4096);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(1);
        let (logs, _guard) = capture_warns();

        client.write_all(PRE_TOOL_USE_LINE).await.unwrap();

        let timed_out = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            handle_conn(server.take(MAX_CONN_BYTES), tx, None, None, None),
        )
        .await
        .is_err();
        assert!(timed_out, "second send parks on the full channel forever");

        let (_, ev) = rx.try_recv().expect("first decoded event delivered");
        assert!(matches!(ev, AgentEvent::Identity { .. }));
        assert!(
            rx.try_recv().is_err(),
            "the later events must have been dropped"
        );

        let out = logs.contents();
        assert!(
            out.contains("events=2"),
            "loss breadcrumb missing from logs: {out:?}"
        );
        assert!(
            out.contains("cancelled mid-payload"),
            "breadcrumb must report a cancellation, not assert a cause: {out:?}"
        );
        let expected = AgentId::from_parts("claude-code", "ses-abc");
        assert!(
            out.contains(&expected.to_string()),
            "breadcrumb must attribute the loss to its agent id: {out:?}"
        );
    }

    #[tokio::test]
    async fn clean_delivery_leaves_no_breadcrumb() {
        let (mut client, server) = tokio::io::duplex(4096);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let (logs, _guard) = capture_warns();

        client.write_all(PRE_TOOL_USE_LINE).await.unwrap();
        drop(client);
        handle_conn(server.take(MAX_CONN_BYTES), tx, None, None, None).await;

        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_ok());
        let out = logs.contents();
        assert!(
            !out.contains("cancelled mid-payload"),
            "fully delivered payload must not warn: {out:?}"
        );
    }

    #[tokio::test]
    async fn handle_conn_binds_pid_from_payload_so_killing_it_ends_the_agent() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let Some(watch) = HookPidWatch::spawn(tx.clone()) else {
            return; // no exit-watch backend on this platform — nothing to assert
        };
        let mut child = crate::test_child::sleeper();
        let pid = child.id();

        let (mut client, server) = tokio::io::duplex(4096);
        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            Some(watch),
            None,
            None,
        ));
        // TWO payloads: the CLI's own pid rides every hook event, and that
        // repeat is what arms the watch (#896).
        let line = format!(
            "{{\"{SOURCE_STAMP}\":\"codewhale\",\"event\":\"session_start\",\
             \"session_id\":\"sess_t\",\"cwd\":\"/repo\",\"_pid\":{pid}}}\n\
             {{\"{SOURCE_STAMP}\":\"codewhale\",\"event\":\"tool_call_before\",\
             \"session_id\":\"sess_t\",\"cwd\":\"/repo\",\"tool\":\"read_file\",\"_pid\":{pid}}}\n"
        );
        client.write_all(line.as_bytes()).await.unwrap();

        drop(client);
        task.await.unwrap();

        child.kill().expect("kill the watched child");
        let _ = child.wait();
        let expected = AgentId::from_parts("codewhale", "sess_t");
        assert_eq!(
            pid_watch::ended_through(&mut rx, expected).await,
            [expected],
            "no agent but the payload-bound one ends with its pid"
        );
    }

    /// The #896 shape at this seam: ONE payload carrying a `_pid`, then that pid
    /// dies. A single sighting of a shim-guessed pid must end nothing. (The
    /// batch-dedupe guard itself is pinned by `a_batch_yields_one_bind_target_per_agent`
    /// and exercised for real by omp's paired session batches —
    /// `an_omp_session_batch_pairs_start_and_identity_and_binds_once_trusted`.)
    #[tokio::test]
    async fn handle_conn_a_single_sighting_dying_ends_nothing() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let Some(watch) = HookPidWatch::spawn(tx.clone()) else {
            return; // no exit-watch backend on this platform — nothing to assert
        };
        let mut wrapper = crate::test_child::sleeper();
        let pid = wrapper.id();

        let (mut client, server) = tokio::io::duplex(4096);
        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            Some(watch.clone()),
            None,
            None,
        ));
        let line = format!(
            "{{\"{SOURCE_STAMP}\":\"codewhale\",\"event\":\"tool_call_before\",\
             \"session_id\":\"sess-A\",\"cwd\":\"/repo\",\
             \"tool\":\"read_file\",\"_pid\":{pid}}}\n"
        );
        client.write_all(line.as_bytes()).await.unwrap();
        drop(client);
        task.await.unwrap();
        let witness = AgentId::from_parts("opencode", "ses_witness");
        watch.note(
            i32::try_from(pid).expect("pid fits i32"),
            witness,
            pid_watch::FACT,
        );

        wrapper.kill().expect("kill the wrapper");
        let _ = wrapper.wait();
        assert_eq!(
            pid_watch::ended_through(&mut rx, witness).await,
            [witness],
            "a single payload's pid must not end the session when it dies"
        );
    }

    /// The kimi counterpart: its failed `-p` turn exits the process, so the only
    /// pid sighting is the one `SessionStart` carried, and its death must end the
    /// session (`OnceViaShell`).
    #[tokio::test]
    async fn handle_conn_a_single_kimi_sighting_dying_ends_the_session() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let Some(watch) = HookPidWatch::spawn(tx.clone()) else {
            return; // no exit-watch backend on this platform — nothing to assert
        };
        let mut cli = crate::test_child::sleeper();
        let pid = cli.id();

        let (mut client, server) = tokio::io::duplex(4096);
        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            Some(watch),
            None,
            None,
        ));
        let line = format!(
            "{{\"{SOURCE_STAMP}\":\"kimi\",\"hook_event_name\":\"SessionStart\",\
             \"session_id\":\"s\",\"cwd\":\"/repo\",\"_pid\":{pid}}}\n"
        );
        client.write_all(line.as_bytes()).await.unwrap();
        drop(client);
        task.await.unwrap();

        cli.kill().expect("kill the cli");
        let _ = cli.wait();
        let kimi = AgentId::from_parts("kimi", "s");
        assert_eq!(pid_watch::ended_through(&mut rx, kimi).await, [kimi]);
    }

    #[tokio::test]
    async fn handle_conn_never_stamps_a_transcript_family_identity_pid() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let (mut client, server) = tokio::io::duplex(4096);
        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            None,
            None,
            None,
        ));
        let me = std::process::id();
        let line = format!(
            "{{\"_pixtuoid_source\":\"claude-code\",\"hook_event_name\":\"PreToolUse\",\"session_id\":\"ses-cc\",\
             \"transcript_path\":\"/p/a.jsonl\",\"cwd\":\"/repo\",\
             \"tool_name\":\"Bash\",\"tool_use_id\":\"t1\",\"_pid\":{me}}}\n"
        );
        client.write_all(line.as_bytes()).await.unwrap();
        drop(client);
        task.await.unwrap();

        let (_, ev) = rx
            .recv()
            .await
            .expect("the Identity ahead of the tool event");
        assert!(
            matches!(&ev, AgentEvent::Identity { source, pid: None, .. } if source == "claude-code"),
            "CC Identity must stay pid: None through the socket loop, got {ev:?}"
        );
        let (_, ev) = rx.recv().await.expect("the paired pre-use");
        assert!(
            matches!(ev, AgentEvent::ToolUsePending { .. }),
            "got {ev:?}"
        );
        let (_, ev) = rx.recv().await.expect("the paired ToolUseStart");
        assert!(matches!(ev, AgentEvent::ToolUseStart { .. }), "got {ev:?}");
    }

    /// What a click focuses on a session resumed as soon as it ended, which no tool
    /// call has named yet.
    #[cfg(feature = "harness")]
    #[tokio::test]
    async fn a_recorded_start_leaves_its_pid_on_its_slot() {
        use crate::harness::{HOOK_PAYLOADS, WireLine, fixtures_dir, sources_root};
        let now = std::time::SystemTime::UNIX_EPOCH;
        let stamped = crate::source::registry::REGISTRY
            .iter()
            .filter(|d| d.focus_channel().stamps_focus_pid())
            .map(|d| d.name);
        for source in stamped {
            let recording = fixtures_dir(&sources_root(), source)
                .join("tool-run-hermetic")
                .join(HOOK_PAYLOADS);
            let lines = WireLine::read_recorded(&recording).unwrap();
            let start = lines[0].as_str();
            let payload: serde_json::Value = serde_json::from_str(start).unwrap();
            let mut scene = crate::state::SceneState::uniform(1);
            let mut reducer = crate::state::reducer::Reducer::new();
            let events = conn_events(start.as_bytes()).await;
            let ended = AgentEvent::SessionEnd {
                agent_id: events[0].agent_id(),
                as_child: false,
            };
            for event in std::iter::once(ended).chain(events) {
                reducer.apply(&mut scene, event, now, Transport::Hook);
            }
            let pids: Vec<_> = (scene.agents.values())
                .map(|slot| slot.pid.map(|p| i64::from(p.pid)))
                .collect();
            let recorded = payload[PID_STAMP].as_i64().expect(source);
            assert_eq!(pids, [Some(recorded)], "{source}");
        }
    }

    #[tokio::test]
    async fn handle_conn_stamps_identity_pid_even_without_a_pid_watch() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let (mut client, server) = tokio::io::duplex(4096);
        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            None,
            None,
            None,
        ));
        // i32::MAX as the pid: the stamp path does a REAL kernel marker read,
        // and an allocatable pid can be a live process on a busy CI host — an
        // unallocatable one guarantees `started: None`.
        let line = format!(
            "{{\"{SOURCE_STAMP}\":\"codewhale\",\"event\":\"tool_call_before\",\
             \"session_id\":\"sess_t\",\"cwd\":\"/repo\",\"tool\":\"bash\",\"_pid\":{}}}\n",
            i32::MAX
        );
        client.write_all(line.as_bytes()).await.unwrap();
        drop(client);
        task.await.unwrap();

        let (_, ev) = rx
            .recv()
            .await
            .expect("the Identity ahead of the tool event");
        assert!(
            matches!(&ev, AgentEvent::Identity { source, pid: Some(p), .. }
                if source == "codewhale" && p.pid == i32::MAX && p.started.is_none()),
            "hook-family Identity must carry the peeked pid without a watch \
             (and no start marker for a pid that does not exist), got {ev:?}"
        );
    }

    #[tokio::test]
    async fn handle_conn_skips_valid_json_with_unsupported_event_and_emits_nothing() {
        let (mut client, server) = tokio::io::duplex(4096);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let (logs, _guard) = capture_warns();

        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            None,
            None,
            None,
        ));
        client
            .write_all(b"{\"_pixtuoid_source\":\"claude-code\",\"hook_event_name\":\"BogusEvent\",\"session_id\":\"s1\"}\n")
            .await
            .unwrap();
        client
            .write_all(
                b"{\"_pixtuoid_source\":\"claude-code\",\"hook_event_name\":\"SessionStart\",\"session_id\":\"s2\",\
                  \"transcript_path\":\"/Users/me/.claude/projects/x/s2.jsonl\"}\n",
            )
            .await
            .unwrap();
        drop(client);
        task.await.unwrap();

        let (_, ev) = rx.try_recv().expect("the valid SessionStart");
        assert!(matches!(ev, AgentEvent::SessionStart { .. }), "got {ev:?}");
        assert!(
            rx.try_recv().is_err(),
            "the unsupported-event line must emit no AgentEvent"
        );
        assert!(
            logs.contents().contains("hook decode error"),
            "the bail must log a decode error: {:?}",
            logs.contents()
        );
    }

    #[tokio::test]
    async fn handle_conn_silently_skips_blank_lines_without_a_malformed_warning() {
        let (mut client, server) = tokio::io::duplex(4096);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let (logs, _guard) = capture_warns();

        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            None,
            None,
            None,
        ));
        client.write_all(b"   \n").await.unwrap();
        client
            .write_all(
                b"{\"_pixtuoid_source\":\"claude-code\",\"hook_event_name\":\"SessionStart\",\"session_id\":\"s1\",\
                  \"transcript_path\":\"/Users/me/.claude/projects/x/s1.jsonl\"}\n",
            )
            .await
            .unwrap();
        drop(client);
        task.await.unwrap();

        let (_, ev) = rx.try_recv().expect("the valid SessionStart");
        assert!(matches!(ev, AgentEvent::SessionStart { .. }), "got {ev:?}");
        assert!(
            rx.try_recv().is_err(),
            "only the SessionStart, the blank line produces nothing"
        );
        assert!(
            !logs.contents().contains("malformed hook line skipped"),
            "a blank line must skip before from_str — no malformed warning: {:?}",
            logs.contents()
        );
    }

    #[tokio::test]
    async fn handle_conn_malformed_openclaw_presence_continues_without_falling_through() {
        let (mut client, server) = tokio::io::duplex(4096);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        let (ptx, mut prx) =
            tokio::sync::mpsc::unbounded_channel::<crate::source::daemon::PresenceMsg>();

        let task = tokio::spawn(handle_conn(
            server.take(MAX_CONN_BYTES),
            tx,
            None,
            Some(ptx),
            None,
        ));
        // An object without `type` — the openclaw decoder errs on it.
        client
            .write_all(format!("{{\"{SOURCE_STAMP}\":\"openclaw\"}}\n").as_bytes())
            .await
            .unwrap();
        client
            .write_all(
                b"{\"_pixtuoid_source\":\"claude-code\",\"hook_event_name\":\"SessionStart\",\"session_id\":\"s1\",\
                  \"transcript_path\":\"/Users/me/.claude/projects/x/s1.jsonl\"}\n",
            )
            .await
            .unwrap();
        drop(client);
        task.await.unwrap();

        assert!(
            prx.try_recv().is_err(),
            "a daemon decode failure must emit no presence message"
        );
        let (transport, ev) = rx.try_recv().expect("the valid CC SessionStart");
        assert_eq!(transport, Transport::Hook);
        assert!(matches!(ev, AgentEvent::SessionStart { .. }), "got {ev:?}");
        assert!(
            rx.try_recv().is_err(),
            "the malformed openclaw line emits no AgentEvent"
        );
    }

    #[tokio::test]
    async fn channel_closed_shutdown_leaves_no_breadcrumb() {
        let (mut client, server) = tokio::io::duplex(4096);
        let (tx, rx) = tokio::sync::mpsc::channel::<(Transport, AgentEvent)>(8);
        drop(rx); // receiver gone = daemon shutdown
        let (logs, _guard) = capture_warns();

        client.write_all(PRE_TOOL_USE_LINE).await.unwrap();
        handle_conn(server.take(MAX_CONN_BYTES), tx, None, None, None).await;

        let out = logs.contents();
        assert!(
            !out.contains("cancelled mid-payload"),
            "shutdown drop is deliberate, not a loss: {out:?}"
        );
    }
}
