//! Focus-jump: click a sprite → the terminal app hosting that agent comes to the
//! foreground. `resolve_pid` (slot cache → per-source probe) → `ancestor_walk`
//! (pid → the first *focusable* ancestor, i.e. the terminal GUI app) → per-OS
//! `activate`. App-level only by design — no tab/pane precision.
//! The one exception is a session the Claude desktop app hosts, which its own
//! link opens ([`desktop_link`]).
//!
//! ONE failure rule (user-directed, no fallbacks): any miss — no pid, walk
//! reaches pid 1, remote agent, activation denied, unsupported compositor — is a
//! SILENT no-op with a `tracing::debug!` breadcrumb.
//!
//! KNOWN common miss (#538): an agent inside a terminal MULTIPLEXER. The
//! multiplexer SERVER is daemonized and owns no GUI surface, so the walk
//! dead-ends at pid 1.
//!
//! Lives in the BINARY (invariant #1: core/scene stay window-free); the walker
//! is PURE over an injected [`ProcessTable`], the per-OS glue thin.

use pixtuoid_core::AgentSlot;
use pixtuoid_core::source::claude_code::SOURCE_NAME;
use pixtuoid_core::source::registry;
use pixtuoid_core::state::SceneState;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::detect_channel;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

/// The process-tree view `ancestor_walk` needs — injected so the walk is a pure
/// function. Deliberately BUNDLES the kernel reads (`ppid`/`start_time`) with
/// the window-ownership probe (`focusable`): one trait = one mock across 3 OSes.
/// Split it only when tab-precision lands and forces a terminal classifier — not
/// before (YAGNI).
pub(crate) trait ProcessTable {
    /// Parent pid, `None` when the process is gone / unreadable.
    fn ppid(&self, pid: i32) -> Option<i32>;
    /// Whether this pid owns a focusable surface (a regular GUI app on macOS,
    /// a top-level window on Windows/X11).
    fn focusable(&self, pid: i32) -> bool;
    /// Kernel start marker for `pid` — the identity half of the recycle guard.
    /// The default rides the SAME core read the hook stamp used, so equality
    /// means "same incarnation"; mock tables override it.
    fn start_time(&self, pid: i32) -> Option<u64> {
        pixtuoid_core::source::pid_start_marker(pid)
    }
}

/// Walk `ppid` upward from `start` until the first focusable ancestor.
/// Stops at pid ≤ 1 (launchd/init — headless/SSH chains end here) and on a
/// cycle (a corrupt/racing table must terminate, never loop).
pub(crate) fn ancestor_walk(table: &impl ProcessTable, start: i32) -> Option<i32> {
    let mut seen = std::collections::HashSet::new();
    let mut pid = start;
    while pid > 1 && seen.insert(pid) {
        if table.focusable(pid) {
            return Some(pid);
        }
        pid = table.ppid(pid)?;
    }
    None
}

/// Each probe-backed source's click-time paths, as its row's
/// `FocusProbe::paths` resolves them in this process's environment: a click
/// reads where the source found the session, and doctor reports these same
/// paths.
pub(crate) struct FocusPaths(Vec<(&'static str, Vec<std::path::PathBuf>)>);

impl FocusPaths {
    /// The paths this process's environment resolves.
    pub(crate) fn from_env() -> Self {
        Self(
            registry::REGISTRY
                .iter()
                .filter_map(|d| Some((d.name, (d.focus_probe()?.paths)().ok()?)))
                .collect(),
        )
    }

    fn of(&self, source: &str) -> &[std::path::PathBuf] {
        self.0
            .iter()
            .find(|(s, _)| *s == source)
            .map_or(&[], |(_, paths)| paths)
    }
}

/// Resolve the agent's OS pid. Precedence: the slot's cached pid (hook-family
/// sources) → the transcript-family point queries (CC registry / Codex fd probe)
/// → None. Two click-time recycle guards on the cached path: an EXITING slot
/// refuses outright (its process is going or gone), and a cached start marker
/// must match the kernel's CURRENT marker for that pid — a mismatch means the
/// pid was recycled after an abrupt death (a missing read means gone on unix;
/// a Windows marker outlives the process while a handle is open). A cache
/// stamped WITHOUT a marker skips the check — an unguarded pid.
pub(crate) fn resolve_pid(
    slot: &AgentSlot,
    paths: &FocusPaths,
    table: &impl ProcessTable,
) -> Option<i32> {
    if slot.exiting_at.is_some() {
        tracing::debug!(agent = ?&*slot.label, "focus: refused — agent is exiting");
        return None;
    }
    if let Some(cached) = slot.pid {
        if let Some(stamped) = cached.started
            && table.start_time(cached.pid) != Some(stamped)
        {
            tracing::debug!(
                agent = ?&*slot.label,
                pid = cached.pid,
                "focus: refused — cached pid gone or recycled (start marker mismatch)"
            );
            return None;
        }
        return Some(cached.pid);
    }
    // Deliberately NO FocusChannel read: a channel gate ahead of the probe
    // severed omp's the day it became PluginStamp (its stamp-less shapes —
    // `--no-extensions`, a session predating the bridge install — resolve only
    // here).
    let probe = registry::descriptor_for(&slot.source)?.focus_probe()?;
    paths
        .of(&slot.source)
        .iter()
        .find_map(|path| (probe.pid_for_session)(path, &slot.session_id))
}

/// The painter-agnostic focus dispatch: ANY painter's trigger resolves + walks +
/// activates through this ONE entry with the real OS table.
pub(crate) fn focus_slot(slot: &AgentSlot) {
    focus_agent(
        slot,
        &FocusPaths::from_env(),
        &OsProcessTable,
        crate::open_url,
        activate_os,
    );
}

/// The slot a click on `slot` is carried out on: a Claude Code subagent has no
/// process of its own to find, so it is reached through its session, or is its
/// own target once that session is gone.
pub(crate) fn focus_target<'a>(scene: &'a SceneState, slot: &'a AgentSlot) -> &'a AgentSlot {
    if &*slot.source != SOURCE_NAME {
        return slot;
    }
    // Bounded by the office, so a corrupt parent cycle ends.
    std::iter::successors(Some(slot), |s| scene.agents.get(&s.parent_id?))
        .take(scene.agents.len())
        .last()
        .unwrap_or(slot)
}

/// The link that opens the session `pid` runs, when the Claude desktop app
/// hosts it: every session there is a child of the one app, so raising the app
/// shows whichever was open. The app gives the same link as a session's own.
/// Claude Code's undocumented registry entry (`<pid>.json`) names the session;
/// anything unexpected in it is a miss, and the click raises the app.
fn desktop_link(slot: &AgentSlot, paths: &FocusPaths, pid: i32) -> Option<String> {
    if &*slot.source != SOURCE_NAME {
        return None;
    }
    let entry = paths
        .of(SOURCE_NAME)
        .iter()
        .find_map(|dir| std::fs::read(dir.join(format!("{pid}.json"))).ok())?;
    let entry = serde_json::from_slice::<serde_json::Value>(&entry).ok()?;
    if entry.get("sessionId")?.as_str()? != &*slot.session_id
        || entry.get("entrypoint")?.as_str()? != "claude-desktop"
    {
        return None;
    }
    let session = entry.get("hostSessionId")?.as_str()?;
    // The id goes into a URL, so it may hold nothing a URL reads as structure.
    let id = session.strip_prefix("local_")?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .then(|| format!("claude://claude.ai/epitaxy/{session}"))
}

/// The ONE caller of the per-OS glue. `open` and `activate` are injected so
/// dispatch tests never touch the OS; production passes [`crate::open_url`] and
/// [`activate_os`].
pub(crate) fn focus_agent(
    slot: &AgentSlot,
    paths: &FocusPaths,
    table: &impl ProcessTable,
    open: impl FnOnce(&str),
    activate: impl FnOnce(i32) -> bool,
) {
    let Some(pid) = resolve_pid(slot, paths, table) else {
        tracing::debug!(agent = ?&*slot.label, "focus: no pid resolved");
        return;
    };
    if let Some(link) = desktop_link(slot, paths, pid) {
        open(&link);
        return;
    }
    let Some(app_pid) = ancestor_walk(table, pid) else {
        tracing::debug!(agent = ?&*slot.label, pid, "focus: no focusable ancestor");
        return;
    };
    if !activate(app_pid) {
        tracing::debug!(agent = ?&*slot.label, app_pid, "focus: activation declined");
    }
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{OsProcessTable, activate_os};
#[cfg(target_os = "macos")]
pub(crate) use macos::{OsProcessTable, activate_os};
#[cfg(windows)]
pub(crate) use windows::{OsProcessTable, activate_os};

/// No focus glue on this OS: nothing is focusable, so every click is the
/// module's silent no-op.
#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(crate) struct OsProcessTable;

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
impl ProcessTable for OsProcessTable {
    fn ppid(&self, _pid: i32) -> Option<i32> {
        None
    }

    fn focusable(&self, _pid: i32) -> bool {
        false
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub(crate) fn activate_os(_pid: i32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct MockTable {
        parents: HashMap<i32, i32>,
        focusable: Vec<i32>,
        /// pid → current kernel start marker; empty = every pid reads `None`.
        started: HashMap<i32, u64>,
    }
    impl ProcessTable for MockTable {
        fn ppid(&self, pid: i32) -> Option<i32> {
            self.parents.get(&pid).copied()
        }
        fn focusable(&self, pid: i32) -> bool {
            self.focusable.contains(&pid)
        }
        fn start_time(&self, pid: i32) -> Option<u64> {
            self.started.get(&pid).copied()
        }
    }

    #[test]
    fn walk_finds_the_first_focusable_ancestor() {
        // cc(300) → zsh(200) → iTerm2(100, GUI) → launchd(1)
        let t = MockTable {
            parents: HashMap::from([(300, 200), (200, 100), (100, 1)]),
            focusable: vec![100],
            started: HashMap::new(),
        };
        assert_eq!(ancestor_walk(&t, 300), Some(100));
    }

    #[test]
    fn walk_stops_at_pid_1_without_a_hit() {
        // ssh chain: cc(300) → sshd(200) → launchd(1), nothing focusable.
        let t = MockTable {
            parents: HashMap::from([(300, 200), (200, 1)]),
            focusable: vec![],
            started: HashMap::new(),
        };
        assert_eq!(ancestor_walk(&t, 300), None);
    }

    #[test]
    fn walk_terminates_on_a_cycle() {
        // Corrupt/racing table: 300 → 200 → 300 → …
        let t = MockTable {
            parents: HashMap::from([(300, 200), (200, 300)]),
            focusable: vec![],
            started: HashMap::new(),
        };
        assert_eq!(ancestor_walk(&t, 300), None);
        let t2 = MockTable {
            parents: HashMap::from([(300, 300)]),
            focusable: vec![],
            started: HashMap::new(),
        };
        assert_eq!(ancestor_walk(&t2, 300), None);
    }

    #[test]
    fn walk_of_a_dead_pid_is_a_silent_miss() {
        let t = MockTable {
            parents: HashMap::new(),
            focusable: vec![],
            started: HashMap::new(),
        };
        assert_eq!(ancestor_walk(&t, 4242), None);
    }

    #[test]
    fn walk_start_itself_can_be_the_focusable_app() {
        let t = MockTable {
            parents: HashMap::new(),
            focusable: vec![300],
            started: HashMap::new(),
        };
        assert_eq!(ancestor_walk(&t, 300), Some(300));
    }

    fn pid_id(pid: i32, started: Option<u64>) -> pixtuoid_core::source::PidIdentity {
        pixtuoid_core::source::PidIdentity::new(pid, started)
    }

    fn slot(
        source: &str,
        session_id: &str,
        pid: Option<pixtuoid_core::source::PidIdentity>,
    ) -> AgentSlot {
        use pixtuoid_core::state::ActivityState;
        use std::sync::Arc;
        use std::time::SystemTime;
        let now = SystemTime::UNIX_EPOCH;
        AgentSlot {
            agent_id: pixtuoid_core::AgentId::from_parts(source, session_id),
            source: Arc::from(source),
            session_id: Arc::from(session_id),
            cwd: Arc::from(std::path::PathBuf::from("/w").as_path()),
            label: "x".into(),
            state: ActivityState::Idle,
            state_started_at: now,
            last_event_at: now,
            created_at: now,
            arrived_at: Some(now),
            exiting_at: None,
            desk: Some(pixtuoid_core::FloorDesk::new(0, 0)),
            tool_call_count: 0,
            running_ms: 0,
            unknown_cwd: false,
            parent_id: None,
            pid,
            model: None,
            effort: None,
            ultracode: false,
            tokens_used: 0,
            last_usage: None,
        }
    }

    #[test]
    fn a_click_looks_up_claude_code_and_codex_pids_where_their_env_points() {
        let home = tempfile::tempdir().expect("home");
        let (cc, codex) = (home.path().join("cc"), home.path().join("codex"));
        std::fs::create_dir_all(&codex).expect("CODEX_HOME exists");
        let paths = temp_env::with_vars(
            [
                ("CLAUDE_CONFIG_DIR", Some(&cc)),
                ("CODEX_HOME", Some(&codex)),
            ],
            FocusPaths::from_env,
        );
        assert_eq!(paths.of("claude-code"), [cc.join("sessions")]);
        assert_eq!(paths.of("codex"), [codex.join("sessions")]);
    }

    /// The click's own join: a slot's source names its paths, and its probe
    /// reads them. grok's binds on pid-alive alone (its `pid_for_session` test).
    #[cfg(unix)]
    #[test]
    fn a_probe_backed_slot_resolves_its_pid_through_its_sources_paths() {
        let root = tempfile::tempdir().unwrap();
        let registry = root.path().join("active_sessions.json");
        let me = std::process::id();
        std::fs::write(
            &registry,
            format!(r#"[{{"session_id":"focus-grok","pid":{me},"cwd":"/r/a"}}]"#),
        )
        .unwrap();
        let paths = FocusPaths(vec![("grok", vec![registry])]);
        let table = empty_table();
        assert_eq!(
            resolve_pid(&slot("grok", "focus-grok", None), &paths, &table),
            Some(me as i32)
        );
        assert_eq!(
            resolve_pid(&slot("grok", "unknown", None), &paths, &table),
            None
        );
    }

    /// No probe paths: the probe is never reached, so no source resolves a pid.
    fn no_paths() -> FocusPaths {
        FocusPaths(Vec::new())
    }

    fn empty_table() -> MockTable {
        MockTable {
            parents: HashMap::new(),
            focusable: vec![],
            started: HashMap::new(),
        }
    }

    #[test]
    fn resolve_pid_prefers_the_slot_cache() {
        // Markerless cache (no marker was readable): the identity check is skipped.
        let s = slot("dsh", "ses_a", Some(pid_id(4242, None)));
        assert_eq!(resolve_pid(&s, &no_paths(), &empty_table()), Some(4242));
    }

    #[test]
    fn resolve_pid_verifies_the_start_marker_when_stamped() {
        let s = slot("dsh", "ses_a", Some(pid_id(4242, Some(1_000))));
        let mut t = empty_table();
        t.started.insert(4242, 1_000);
        assert_eq!(resolve_pid(&s, &no_paths(), &t), Some(4242));
    }

    #[test]
    fn resolve_pid_refuses_a_recycled_or_dead_pid() {
        let s = slot("dsh", "ses_a", Some(pid_id(4242, Some(1_000))));
        let mut t = empty_table();
        t.started.insert(4242, 2_000);
        assert_eq!(resolve_pid(&s, &no_paths(), &t), None, "recycled → refuse");
        assert_eq!(
            resolve_pid(&s, &no_paths(), &empty_table()),
            None,
            "dead → refuse"
        );
    }

    #[test]
    fn resolve_pid_refuses_an_exiting_slot() {
        let mut s = slot("dsh", "ses_a", Some(pid_id(4242, None)));
        s.exiting_at = Some(std::time::SystemTime::UNIX_EPOCH);
        assert_eq!(resolve_pid(&s, &no_paths(), &empty_table()), None);
    }

    #[test]
    fn resolve_pid_misses_when_no_channel_exists() {
        let s = slot("kimi", "ses_b", None);
        assert_eq!(resolve_pid(&s, &no_paths(), &empty_table()), None);
        let r = slot("some-remote", "ses_c", None);
        assert_eq!(resolve_pid(&r, &no_paths(), &empty_table()), None);
        let a = slot("copilot", "ses_d", None);
        assert_eq!(resolve_pid(&a, &no_paths(), &empty_table()), None);
    }

    #[test]
    fn focus_agent_activates_the_walked_ancestor_and_only_then() {
        let t = MockTable {
            parents: HashMap::from([(4242, 100)]),
            focusable: vec![100],
            started: HashMap::new(),
        };
        let mut activated = None;
        focus_agent(
            &slot("dsh", "s", Some(pid_id(4242, None))),
            &no_paths(),
            &t,
            no_link,
            |p| {
                activated = Some(p);
                true
            },
        );
        assert_eq!(activated, Some(100), "the terminal app pid is activated");

        let mut called = false;
        focus_agent(&slot("kimi", "s", None), &no_paths(), &t, no_link, |_| {
            called = true;
            true
        });
        assert!(!called, "silent no-op without a pid");
    }

    #[test]
    fn focus_agent_no_focusable_ancestor_never_activates() {
        let t = MockTable {
            parents: HashMap::new(),
            focusable: vec![],
            started: HashMap::new(),
        };
        let mut activated: Option<i32> = None;
        focus_agent(
            &slot("dsh", "s", Some(pid_id(4242, None))),
            &no_paths(),
            &t,
            no_link,
            |p| {
                activated = Some(p);
                true
            },
        );
        assert_eq!(activated, None, "no focusable ancestor ⇒ nothing activated");
    }

    fn no_link(url: &str) {
        panic!("opened {url}");
    }

    const HOST_SESSION: &str = "local_00000000-0000-4000-8000-000000000001";

    /// What a click on a `source` agent of pid 4242, hosted by the app of pid
    /// 100, does with `entry` registered for that pid: the links opened and the
    /// app activated.
    fn click_registered(source: &str, entry: &str) -> (Vec<String>, Option<i32>) {
        let sessions = tempfile::tempdir().expect("sessions dir");
        std::fs::write(sessions.path().join("4242.json"), entry).expect("registry entry");
        let paths = FocusPaths(vec![(SOURCE_NAME, vec![sessions.path().to_owned()])]);
        let table = MockTable {
            parents: HashMap::from([(4242, 100)]),
            focusable: vec![100],
            started: HashMap::new(),
        };
        let (mut opened, mut activated) = (Vec::new(), None);
        focus_agent(
            &slot(source, "s", Some(pid_id(4242, None))),
            &paths,
            &table,
            |url| opened.push(url.to_owned()),
            |pid| {
                activated = Some(pid);
                true
            },
        );
        (opened, activated)
    }

    fn entry(entrypoint: &str, host_session: &str) -> String {
        format!(
            r#"{{"sessionId":"s","entrypoint":"{entrypoint}","hostSessionId":"{host_session}"}}"#
        )
    }

    #[test]
    fn a_claude_desktop_session_opens_by_its_own_link() {
        assert_eq!(
            click_registered(SOURCE_NAME, &entry("claude-desktop", HOST_SESSION)),
            (
                vec![format!("claude://claude.ai/epitaxy/{HOST_SESSION}")],
                None
            )
        );
    }

    /// Whatever names no desktop session raises the hosting app, as before.
    #[test]
    fn a_session_the_desktop_app_does_not_host_activates_its_app() {
        for (source, entry) in [
            (SOURCE_NAME, entry("cli", HOST_SESSION)),
            (SOURCE_NAME, r#"{"pid":4242}"#.to_owned()),
            (SOURCE_NAME, "not json".to_owned()),
            (SOURCE_NAME, entry("claude-desktop", "")),
            (SOURCE_NAME, entry("claude-desktop", "local_")),
            (SOURCE_NAME, entry("claude-desktop", "local_a/../new?q=x")),
            ("dsh", entry("claude-desktop", HOST_SESSION)),
            (
                SOURCE_NAME,
                entry("claude-desktop", HOST_SESSION).replace(r#""s""#, r#""another""#),
            ),
        ] {
            assert_eq!(
                click_registered(source, &entry),
                (vec![], Some(100)),
                "{source}: {entry}"
            );
        }
    }

    /// `(id, parent)` rows of `source` as an office.
    fn office(source: &str, rows: &[(&str, Option<&str>)]) -> SceneState {
        let mut scene = SceneState::uniform(rows.len());
        for (id, parent) in rows {
            let mut s = slot(source, id, None);
            s.parent_id = parent.map(|p| pixtuoid_core::AgentId::from_parts(source, p));
            scene.agents.insert(s.agent_id, s);
        }
        scene
    }

    fn target_of(source: &str, scene: &SceneState, id: &str) -> String {
        let id = pixtuoid_core::AgentId::from_parts(source, id);
        focus_target(scene, &scene.agents[&id])
            .session_id
            .to_string()
    }

    #[test]
    fn a_claude_code_subagent_is_focused_through_its_session() {
        let rows = [
            ("s", None),
            ("agent-a", Some("s")),
            ("agent-b", Some("agent-a")),
        ];
        let scene = office(SOURCE_NAME, &rows);
        for id in ["s", "agent-a", "agent-b"] {
            assert_eq!(target_of(SOURCE_NAME, &scene, id), "s", "from {id}");
        }
        let scene = office("codex", &rows);
        assert_eq!(
            target_of("codex", &scene, "agent-b"),
            "agent-b",
            "another CLI's child is probed as itself"
        );
    }

    #[test]
    fn a_subagent_with_no_live_session_is_its_own_target() {
        let scene = office(SOURCE_NAME, &[("agent-a", Some("gone"))]);
        assert_eq!(target_of(SOURCE_NAME, &scene, "agent-a"), "agent-a");
        let cycle = office(SOURCE_NAME, &[("a", Some("b")), ("b", Some("a"))]);
        target_of(SOURCE_NAME, &cycle, "a");
    }

    /// Each hop of the walk is the OS table's real answer: a child it is asked
    /// about names this process. The child lives until its stdin closes.
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn the_os_table_names_a_childs_parent() {
        let reader = if cfg!(windows) { "cmd.exe" } else { "cat" };
        let mut child = std::process::Command::new(reader)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("a child");
        let pid = i32::try_from(child.id()).expect("a pid");
        let parent = OsProcessTable.ppid(pid);
        drop(child.stdin.take());
        child.wait().expect("the child exits");
        let me = i32::try_from(std::process::id()).expect("a pid");
        assert_eq!(parent, Some(me));
    }
}

/// Live dogfood (manual, `--ignored`): walks THIS test process's own ancestor
/// chain with the real OS table and activates the terminal app it finds. On
/// Windows, alt-tab away after launching: run from the hosting terminal the
/// first unattached attempt wins and the AttachThreadInput retry never runs.
#[cfg(all(test, any(target_os = "macos", windows)))]
mod live_dogfood {
    use super::*;

    #[test]
    #[ignore = "live: activates the real terminal hosting this test run"]
    fn walk_own_chain_and_activate_the_terminal() {
        let me = std::process::id() as i32;
        let app = ancestor_walk(&OsProcessTable, me)
            .expect("a GUI ancestor (terminal app) above this test process");
        assert!(
            activate_os(app),
            "the OS accepted the activation for pid {app}"
        );
    }
}
