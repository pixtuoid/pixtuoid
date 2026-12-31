//! The `hooks` category: whether a hook can get from an agent CLI to an office,
//! which a written config does not prove and a shim that exits 0 whatever
//! happened never says.
//!
//! Two probes. The shim runs against a throwaway listener, so the running office
//! sees nothing of it, and the endpoint's owner reports what reached it. Whether a
//! CLI's environment resolves the same endpoint is not observable from here: a
//! misdirected hook reaches nobody, so the report states the endpoint instead.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use pixtuoid_core::source::claude_code::{ClaudeCodeSource, SOURCE_NAME};
use pixtuoid_core::source::hook::{self, EndpointStatus, HookSocketListener, OwnerStatus};
use tokio::io::AsyncWriteExt;

use super::{
    CONT_INDENT, Category, CategoryStatus, DETAIL_INDENT, DoctorSourceRow, Ink, SOURCE_W,
    ShownPath, sanitize,
};
use crate::install::io::{HOOK_BIN, SHORT_RUN_LIMIT};
use crate::install::target::{Target, by_source};
use crate::install::verify::ShimRef;
use crate::panels::widgets::fmt_age;

/// The shim has exited, so the line already sits at the listener.
const EVENT_WAIT: Duration = Duration::from_secs(1);
/// The shim's watchdog can drop a send under load, which is no broken install.
const ATTEMPTS: usize = 2;
const EVENT_BACKLOG: usize = 8;

/// Enough of Claude Code's wire to decode: the probe is of the shim's transport.
const PROBE_PAYLOAD: &[u8] =
    br#"{"hook_event_name":"SessionStart","session_id":"pixtuoid-doctor","cwd":""}"#;

#[derive(Debug, PartialEq, Eq)]
enum ShimProbe {
    Delivered,
    /// A hook run the same way delivers nothing.
    Failed(String),
    /// Says nothing either way about the shim.
    NotTested(String),
}

/// One shim the probe ran.
struct ProbedShim {
    path: ShownPath,
    probed: ShimProbe,
    /// The sources whose installs name it by its absolute path, so a connect can
    /// re-point them.
    named_by: BTreeSet<&'static str>,
}

pub(super) struct Delivery {
    shims: Vec<ProbedShim>,
    /// Why no shim could be found to try.
    unlocated: Option<String>,
    /// An install's hook names the bare `pixtuoid-hook`, and no absolute entry of this
    /// PATH holds it.
    bare_off_path: bool,
    endpoint: ShownPath,
    status: EndpointStatus,
}

impl Delivery {
    #[cfg(test)]
    pub(super) fn idle() -> Self {
        Self {
            shims: vec![ProbedShim {
                path: ShownPath::new("/bin/pixtuoid-hook"),
                probed: ShimProbe::Delivered,
                named_by: BTreeSet::new(),
            }],
            unlocated: None,
            bare_off_path: false,
            endpoint: ShownPath::new("/tmp/pixtuoid.sock"),
            status: EndpointStatus::Absent,
        }
    }

    /// The one shim `shim`, which `source` names and which would not run.
    #[cfg(test)]
    pub(super) fn failing(shim: &str, source: &'static str) -> Self {
        Self {
            shims: vec![ProbedShim {
                path: ShownPath::new(shim),
                probed: ShimProbe::Failed("it would not run".into()),
                named_by: BTreeSet::from([source]),
            }],
            ..Self::idle()
        }
    }

    #[cfg(test)]
    pub(super) fn hostile(evil: &str) -> Self {
        Self {
            shims: vec![
                ProbedShim {
                    path: ShownPath::new(evil),
                    probed: ShimProbe::Failed(evil.into()),
                    named_by: BTreeSet::new(),
                },
                ProbedShim {
                    path: ShownPath::new(evil),
                    probed: ShimProbe::NotTested(evil.into()),
                    named_by: BTreeSet::new(),
                },
            ],
            unlocated: Some(evil.into()),
            endpoint: ShownPath::new(evil),
            status: EndpointStatus::Unbindable(evil.into()),
            ..Self::idle()
        }
    }
}

/// The absolute shim each install names, with the sources naming it, and whether
/// any names the bare `pixtuoid-hook`.
fn shims_of(rows: &[DoctorSourceRow]) -> (BTreeMap<PathBuf, BTreeSet<&'static str>>, bool) {
    let mut named: BTreeMap<PathBuf, BTreeSet<&'static str>> = BTreeMap::new();
    let mut bare = false;
    for row in rows {
        let Some(install) = &row.diag.install else {
            continue;
        };
        for shim in &install.shims {
            match shim {
                ShimRef::Absolute(path) => {
                    named.entry(path.clone()).or_default().insert(row.desc.name);
                }
                ShimRef::BareName => bare = true,
                ShimRef::Unknown => {}
            }
        }
    }
    (named, bare)
}

/// All probing, no formatting.
///
/// # Errors
///
/// If no tokio runtime can be built.
pub(super) fn collect(rows: &[DoctorSourceRow]) -> anyhow::Result<Delivery> {
    let runtime = super::runtime()?;
    let (mut named, bare) = shims_of(rows);
    let mut unlocated = None;
    // A bare hook is what an absolute PATH entry holds, never the installer's
    // override or sibling.
    let on_path = bare.then(crate::install::io::hook_on_path).flatten();
    if let Some(path) = &on_path {
        named.entry(path.clone()).or_default();
    } else if bare || named.is_empty() {
        match crate::install::located_shim() {
            Ok(path) => {
                named.entry(path).or_default();
            }
            Err(e) => unlocated = Some(format!("{e:#}")),
        }
    }
    let endpoint = ClaudeCodeSource::default_socket_path();
    let shims = named
        .into_iter()
        .map(|(path, named_by)| ProbedShim {
            probed: runtime.block_on(probe(&path, &endpoint, SHORT_RUN_LIMIT)),
            path: ShownPath::new(path),
            named_by,
        })
        .collect();
    Ok(Delivery {
        shims,
        unlocated,
        bare_off_path: bare && on_path.is_none(),
        status: runtime.block_on(hook::endpoint_status(&endpoint)),
        endpoint: ShownPath::new(endpoint),
    })
}

/// The whole file name: a stem would pass the `pixtuoid-hook.sh` a user wrote.
fn named_as_the_shim(path: &Path) -> bool {
    let shim = crate::install::io::hook_sibling_name();
    path.file_name().is_some_and(|name| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(&shim)
        } else {
            name == shim.as_str()
        }
    })
}

/// Run `shim` as a hook would, against a listener beside `endpoint` only it
/// knows about. The real listener and decoder on purpose. The path must be
/// absolute and named as the shim before anything runs: a hand-edited config can
/// name anything, and this feeds it an invented event.
async fn probe(shim: &Path, endpoint: &Path, exit_deadline: Duration) -> ShimProbe {
    if !shim.is_absolute() {
        return ShimProbe::NotTested(
            "its path is relative, so what runs depends on where the CLI runs it".into(),
        );
    }
    if !named_as_the_shim(shim) {
        let name = crate::install::io::hook_sibling_name();
        return ShimProbe::NotTested(format!("it is not named {name}"));
    }
    let dir = match throwaway_beside(endpoint) {
        Ok(dir) => dir,
        Err(e) => return ShimProbe::NotTested(format!("no temp dir: {e:#}")),
    };
    let throwaway = hook::private_endpoint(dir.path(), "p");
    let listener = match HookSocketListener::bind(&throwaway).await {
        Ok(listener) => listener,
        Err(e) => return ShimProbe::NotTested(format!("no throwaway endpoint: {e:#}")),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(EVENT_BACKLOG);
    let serving = tokio::spawn(listener.run(tx));
    let mut verdict = ShimProbe::Failed("it exited 0 and delivered nothing".into());
    for _ in 0..ATTEMPTS {
        match run_once(shim, &throwaway, exit_deadline).await {
            Err(why) => {
                verdict = ShimProbe::Failed(why);
                break;
            }
            Ok(()) => {
                if matches!(
                    tokio::time::timeout(EVENT_WAIT, rx.recv()).await,
                    Ok(Some(_))
                ) {
                    verdict = ShimProbe::Delivered;
                    break;
                }
            }
        }
    }
    serving.abort();
    verdict
}

/// A temp dir where `endpoint` binds, so the throwaway endpoint meets its
/// conditions (that dir, its owner, its room in `sun_path`) rather than TMPDIR's.
#[cfg(unix)]
fn throwaway_beside(endpoint: &Path) -> anyhow::Result<tempfile::TempDir> {
    throwaway_vetted(endpoint, hook::vet_owned_tmp_path)
}

/// [`throwaway_beside`] with the owned fallback dir's guard injected, so a
/// test needn't touch the real one.
#[cfg(unix)]
fn throwaway_vetted(
    endpoint: &Path,
    vet: impl FnOnce(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<tempfile::TempDir> {
    use anyhow::Context as _;
    // Made as the office's bind makes it, where the endpoint is the owned fallback.
    vet(endpoint)?;
    let parent = endpoint.parent().context("the endpoint names no file")?;
    Ok(tempfile::Builder::new().prefix("px").tempdir_in(parent)?)
}

/// [`hook::private_endpoint`] makes the dir only a pipe's name here.
#[cfg(windows)]
fn throwaway_beside(_: &Path) -> anyhow::Result<tempfile::TempDir> {
    Ok(tempfile::Builder::new().prefix("px").tempdir()?)
}

/// One run to a clean exit, which the shim's contract promises, so anything else
/// is the OS refusing it or a file that is no shim.
async fn run_once(shim: &Path, endpoint: &Path, exit_deadline: Duration) -> Result<(), String> {
    let mut command =
        tokio::process::Command::from(crate::install::shim_command(shim, SOURCE_NAME));
    let mut child = command
        .env(hook::SOCKET_ENV, endpoint)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("it would not run: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        // A write error is the child leaving, which its status reports.
        let _ = stdin.write_all(PROBE_PAYLOAD).await;
    }
    match tokio::time::timeout(exit_deadline, child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(format!("it ended with {status}")),
        Ok(Err(e)) => Err(format!("could not wait for it: {e}")),
        Err(_) => Err(format!("it did not exit within {exit_deadline:?}")),
    }
}

fn shim_row(ProbedShim { path, probed, .. }: &ProbedShim, ink: &Ink) -> String {
    let outcome = match probed {
        // homebrew-core contract: the formula's `test do` matches this text in
        // `pixtuoid doctor`'s stdout, so a reword changes packaging-build's
        // pixtuoid.rb with it, and homebrew-core's copy after the release that
        // ships it (CONTRIBUTING.md#releasing).
        ShimProbe::Delivered => "delivered a test event".to_string(),
        ShimProbe::Failed(why) => ink.bad(&format!("failed: {}", sanitize(why))),
        ShimProbe::NotTested(why) => ink.warn(&format!("not tested: {}", sanitize(why))),
    };
    format!("{DETAIL_INDENT}shim  {path} {outcome}")
}

/// A source's row in a live owner's report, and whether the office lags the disk: a
/// connect or disconnect from a shell reaches a running office's gate only at its next
/// launch, and nothing else says why it stays empty, or keeps showing the source.
fn source_row(row: &DoctorSourceRow, status: &OwnerStatus) -> Option<(String, bool)> {
    let name = row.desc.name;
    let seen = status.last_hook_ago_ms.get(name);
    let gated = !status.connected.contains(name);
    let lagging = row.connected == gated;
    if !((row.connected && row.has_target) || seen.is_some() || lagging) {
        return None;
    }
    let state = if lagging && row.connected {
        "connected after this instance started: restart it to see its agents".to_string()
    } else if lagging {
        "disconnected after this instance started: restart it to hide its agents".to_string()
    } else if let Some(ms) = seen {
        let age = fmt_age(Duration::from_millis(*ms));
        let gate = if gated {
            ", dropped: not connected"
        } else {
            ""
        };
        format!("last hook {age} ago{gate}")
    } else if let Some(step) = by_source(name).and_then(Target::step) {
        format!("no hooks yet \u{2014} {step}")
    } else {
        "no hooks yet".to_string()
    };
    Some((format!("{DETAIL_INDENT}{name:<SOURCE_W$} {state}"), lagging))
}

/// What repairs `failing`: a connect re-points a source's sound install that names
/// one at this pixtuoid's shim; a broken install's fix is the one the sources
/// category prints for it, its connect or its by-hand issue; then reinstalling
/// pixtuoid. A bare-named shim is PATH's, which no connect moves.
fn failed_shim_fix(failing: &[&ProbedShim], rows: &[DoctorSourceRow]) -> String {
    let reinstall = format!("reinstall pixtuoid (for cargo: `cargo install --force {HOOK_BIN}`)");
    let naming: Vec<&DoctorSourceRow> = rows
        .iter()
        .filter(|row| {
            failing
                .iter()
                .any(|shim| shim.named_by.contains(row.desc.name))
        })
        .collect();
    let reconnect: Vec<&str> = naming
        .iter()
        .filter(|row| !row.diag.is_broken() && row.state() == crate::sources::ConnState::Connected)
        .map(|row| row.desc.name)
        .collect();
    if !reconnect.is_empty() {
        format!(
            "{}; if it still fails, {reinstall}",
            crate::sources::connect_command(&reconnect)
        )
    } else if naming.iter().any(|row| {
        row.reconnects()
            || row
                .diag
                .broken_install()
                .is_some_and(|install| install.repair() == crate::install::verify::Repair::ByHand)
    }) {
        format!("if it still fails after the fix above, {reinstall}")
    } else {
        reinstall
    }
}

pub(super) fn hooks_category(d: &Delivery, rows: &[DoctorSourceRow], ink: &Ink) -> Category {
    let mut details: Vec<String> = d.shims.iter().map(|shim| shim_row(shim, ink)).collect();
    if let Some(why) = &d.unlocated {
        details.push(format!(
            "{DETAIL_INDENT}shim  {}",
            ink.warn(&format!("not found: {}", sanitize(why)))
        ));
    }
    if d.bare_off_path {
        details.push(format!(
            "{DETAIL_INDENT}shim  {}",
            ink.warn(&format!(
                "a hook runs the bare `{HOOK_BIN}`, which is under no absolute entry of \
                 this PATH; a CLI on the same PATH may not find it"
            ))
        ));
    }

    let endpoint = &d.endpoint;
    let mut lagging = false;
    let (owner, owner_sound) = match &d.status {
        EndpointStatus::Live(status) => {
            details.push(format!(
                "{DETAIL_INDENT}instance  held the endpoint for {}",
                fmt_age(Duration::from_millis(status.held_for_ms))
            ));
            for (row, lags) in rows.iter().filter_map(|row| source_row(row, status)) {
                lagging |= lags;
                details.push(row);
            }
            (format!("instance live on {endpoint}"), true)
        }
        EndpointStatus::Absent => {
            details.push(format!(
                "{DETAIL_INDENT}no instance: hooks are dropped until `pixtuoid` runs"
            ));
            details.push(format!(
                "{CONT_INDENT}\u{21b3} if pixtuoid is running, it and this shell resolve different \
                 endpoints: run doctor from the shell your CLI runs in"
            ));
            (format!("no instance on {endpoint}"), true)
        }
        EndpointStatus::Unbindable(why) => {
            details.push(format!("{DETAIL_INDENT}{}", ink.warn(&sanitize(why))));
            (format!("no instance can bind {endpoint}"), false)
        }
        EndpointStatus::Denied => {
            details.push(format!(
                "{DETAIL_INDENT}{}",
                ink.warn("this user may not connect, so its hooks reach no instance there")
            ));
            (format!("access denied on {endpoint}"), false)
        }
        EndpointStatus::Silent => {
            details.push(format!(
                "{DETAIL_INDENT}{}",
                ink.warn(
                    "it gave no status: restart it (one that lost its endpoint gets no hooks)"
                )
            ));
            (format!("instance on {endpoint} is not answering"), false)
        }
    };

    let failing: Vec<&ProbedShim> = d
        .shims
        .iter()
        .filter(|shim| matches!(shim.probed, ShimProbe::Failed(_)))
        .collect();
    let failed = !failing.is_empty();
    let delivers = d.unlocated.is_none()
        && !d.shims.is_empty()
        && d.shims
            .iter()
            .all(|shim| shim.probed == ShimProbe::Delivered);
    if failed {
        details.push(ink.hint(&format!(
            "{DETAIL_INDENT}\u{2192} fix: {}",
            failed_shim_fix(&failing, rows)
        )));
    }
    let status = if failed {
        CategoryStatus::Broken
    } else if !delivers || !owner_sound || lagging || d.bare_off_path {
        CategoryStatus::Warn
    } else {
        CategoryStatus::Ok
    };
    let shim = match (failed, delivers) {
        (true, _) => "shim cannot deliver",
        (false, true) => "shim delivers",
        (false, false) => "shim not tested",
    };
    Category {
        status,
        name: "hooks",
        summary: format!("{shim} \u{b7} {owner}"),
        details,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use pixtuoid_core::source::registry;

    use super::super::SourceDiagnostics;
    use super::*;

    const INK: Ink = Ink { on: false };

    fn row(source: &str, connected: bool) -> DoctorSourceRow {
        DoctorSourceRow {
            desc: registry::descriptor_for(source).expect("a registered source"),
            connected,
            cli_present: true,
            has_target: by_source(source).is_some(),
            installed_version: crate::doctor::InstalledVersion::Unasked,
            diag: SourceDiagnostics::default(),
        }
    }

    fn live(connected: &[&str], seen: &[(&str, u64)]) -> EndpointStatus {
        EndpointStatus::Live(OwnerStatus {
            held_for_ms: 7_380_000,
            connected: connected.iter().map(ToString::to_string).collect(),
            last_hook_ago_ms: seen
                .iter()
                .map(|(name, ms)| ((*name).to_string(), *ms))
                .collect::<BTreeMap<_, _>>(),
        })
    }

    fn category(status: EndpointStatus, rows: &[DoctorSourceRow]) -> (CategoryStatus, String) {
        let d = Delivery {
            status,
            ..Delivery::idle()
        };
        let c = hooks_category(&d, rows, &INK);
        let text = format!("{} {}\n{}", c.name, c.summary, c.details.join("\n"));
        (c.status, text)
    }

    #[test]
    fn a_healthy_office_reads_each_sources_last_hook() {
        let rows = [row("claude-code", true), row("antigravity", true)];
        let (status, text) = category(
            live(
                &["claude-code", "antigravity"],
                &[("claude-code", 3000), ("no-such-source", 1)],
            ),
            &rows,
        );
        assert_eq!(status, CategoryStatus::Ok, "{text}");
        assert!(text.contains("shim delivers"), "{text}");
        assert!(text.contains("delivered a test event"), "{text}");
        assert!(text.contains("instance live on"), "{text}");
        assert!(text.contains("held the endpoint for 2h"), "{text}");
        assert!(text.contains("last hook 3s ago"), "{text}");
        assert!(text.contains("no hooks yet"), "{text}");
        assert!(
            !text.contains("no-such-source"),
            "a name from the wire is never printed: {text}"
        );
    }

    #[test]
    fn a_silent_source_gets_its_targets_own_next_step() {
        let rows = [row("codex", true)];
        let (status, text) = category(live(&["codex"], &[]), &rows);
        assert_eq!(status, CategoryStatus::Ok, "an unused CLI is no fault");
        assert!(
            text.contains(crate::install::target::CODEX.step().unwrap()),
            "{text}"
        );
    }

    #[test]
    fn a_silent_source_gets_the_restart_its_pickup_needs() {
        let rows = [row("codewhale", true), row("jcode", true)];
        let (_, text) = category(live(&["codewhale", "jcode"], &[]), &rows);
        let line = |name: &str| {
            text.lines()
                .find(|l| l.trim_start().starts_with(name))
                .unwrap_or_else(|| panic!("no {name} row: {text}"))
                .to_owned()
        };
        let restart = crate::install::target::RESTART_STEP;
        assert!(
            line("codewhale").ends_with(&format!("no hooks yet \u{2014} {restart}")),
            "{text}"
        );
        assert!(
            line("jcode").ends_with("no hooks yet"),
            "a CLI that watches: {text}"
        );
    }

    #[test]
    fn a_source_with_no_install_and_no_hook_stays_out_of_the_report() {
        // Copilot is connected with no hooks to install.
        let rows = [row("antigravity", false), row("copilot", true)];
        let (_, text) = category(live(&["copilot"], &[]), &rows);
        assert!(
            !text.contains("antigravity") && !text.contains("copilot"),
            "{text}"
        );
    }

    #[test]
    fn an_office_behind_the_disk_is_told_to_restart() {
        let rows = [row("antigravity", true)];
        let (status, text) = category(live(&["codex"], &[("antigravity", 5)]), &rows);
        assert_eq!(status, CategoryStatus::Warn, "{text}");
        assert!(
            text.contains("connected after this instance started"),
            "{text}"
        );
    }

    #[test]
    fn an_office_still_showing_a_disconnected_source_is_told_to_restart() {
        let rows = [
            row("kimi", false),
            row("claude-code", false),
            row("codex", true),
        ];
        let (status, text) = category(
            live(&["kimi", "claude-code", "codex"], &[("kimi", 5)]),
            &rows,
        );
        assert_eq!(status, CategoryStatus::Warn, "{text}");
        for (name, lags) in [("kimi", true), ("claude-code", true), ("codex", false)] {
            let told = text.lines().any(|l| {
                l.trim_start().starts_with(name)
                    && l.contains("disconnected after this instance started")
            });
            assert_eq!(told, lags, "{name}: {text}");
        }
    }

    #[test]
    fn a_source_the_panel_disconnected_is_no_lag() {
        let rows = [row("antigravity", false)];
        let (status, text) = category(live(&[], &[("antigravity", 5)]), &rows);
        assert_eq!(status, CategoryStatus::Ok, "{text}");
        assert!(text.contains("dropped: not connected"), "{text}");
    }

    #[test]
    fn no_office_is_no_issue_and_says_what_a_mismatch_would_look_like() {
        let (status, text) = category(EndpointStatus::Absent, &[]);
        assert_eq!(status, CategoryStatus::Ok, "{text}");
        assert!(text.contains("no instance on"), "{text}");
        assert!(text.contains("dropped until"), "{text}");
        assert!(text.contains("resolve different endpoints"), "{text}");
    }

    #[test]
    fn an_owner_it_cannot_read_is_a_warning_and_delivery_still_shows() {
        for (status, says) in [
            (EndpointStatus::Silent, "gave no status"),
            (EndpointStatus::Denied, "may not connect"),
            (EndpointStatus::Unbindable("refusing".into()), "refusing"),
        ] {
            let (verdict, text) = category(status, &[]);
            assert_eq!(verdict, CategoryStatus::Warn, "{text}");
            assert!(text.contains(says), "{text}");
            assert!(
                text.contains("delivered a test event"),
                "an unreadable owner must not hide the shim's verdict: {text}"
            );
        }
    }

    #[test]
    fn a_failed_shim_is_broken_and_an_untested_one_only_warns() {
        let failing = |named_by: &[&'static str]| Delivery {
            shims: vec![ProbedShim {
                path: ShownPath::new("/x/pixtuoid-hook"),
                probed: ShimProbe::Failed("it ended with signal: 9".into()),
                named_by: named_by.iter().copied().collect(),
            }],
            ..Delivery::idle()
        };
        let failed = failing(&[]);
        let c = hooks_category(&failed, &[], &INK);
        assert_eq!(c.status, CategoryStatus::Broken);
        assert!(c.summary.contains("shim cannot deliver"), "{}", c.summary);
        assert!(c.details.join("\n").contains("signal: 9"));
        let fix = |d: &Delivery, rows: &[DoctorSourceRow]| {
            hooks_category(d, rows, &INK).details.last().cloned()
        };
        assert_eq!(
            fix(&failed, &[]).as_deref(),
            Some(
                "      \u{2192} fix: reinstall pixtuoid (for cargo: `cargo install --force \
                 pixtuoid-hook`)"
            ),
            "no source runs it, so only a reinstall repairs it"
        );
        // A sound install whose shim fails: the sources category prescribes nothing.
        let named_by_codex = failing(&["codex"]);
        assert_eq!(
            fix(&named_by_codex, &[row("codex", true)]).as_deref(),
            Some(
                "      \u{2192} fix: run `pixtuoid connect codex`; if it still fails, reinstall \
                 pixtuoid (for cargo: `cargo install --force pixtuoid-hook`)"
            )
        );
        // A broken one's fix is the sources category's, by hand here, which a
        // connect is not.
        let mut by_hand = row("codex", true);
        by_hand.diag.install = Some(crate::install::verify::SchemaVerifyResult {
            by_hand: vec!["config unreadable: /x (denied); fix it by hand".into()],
            ..Default::default()
        });
        assert_eq!(
            fix(&named_by_codex, &[by_hand]).as_deref(),
            Some(
                "      \u{2192} fix: if it still fails after the fix above, reinstall pixtuoid \
                 (for cargo: `cargo install --force pixtuoid-hook`)"
            )
        );
        // A hook naming the bare shim runs PATH's, which no connect re-points.
        let mut bare = row("claude-code", true);
        bare.diag.install = Some(crate::install::verify::SchemaVerifyResult {
            shims: vec![ShimRef::BareName],
            ..Default::default()
        });
        assert_eq!(
            fix(&failed, &[bare]).as_deref(),
            Some(
                "      \u{2192} fix: reinstall pixtuoid (for cargo: `cargo install --force \
                 pixtuoid-hook`)"
            )
        );

        for d in [
            Delivery {
                shims: vec![ProbedShim {
                    path: ShownPath::new("/x/log-hook.sh"),
                    probed: ShimProbe::NotTested("it is not named pixtuoid-hook".into()),
                    named_by: BTreeSet::new(),
                }],
                ..Delivery::idle()
            },
            Delivery {
                shims: vec![],
                unlocated: Some("could not locate pixtuoid-hook".into()),
                ..Delivery::idle()
            },
            Delivery {
                bare_off_path: true,
                ..Delivery::idle()
            },
        ] {
            let c = hooks_category(&d, &[], &INK);
            assert_eq!(c.status, CategoryStatus::Warn, "{}", c.details.join("\n"));
        }
    }

    #[test]
    fn the_shim_set_is_every_install_s_and_their_bare_names_are_flagged() {
        let mut one = row("claude-code", true);
        one.diag.install = Some(crate::install::verify::SchemaVerifyResult {
            shims: vec![ShimRef::BareName, ShimRef::Unknown],
            ..Default::default()
        });
        let mut two = row("codex", true);
        two.diag.install = Some(crate::install::verify::SchemaVerifyResult {
            shims: vec![
                ShimRef::Absolute("/a/pixtuoid-hook".into()),
                ShimRef::Absolute("/a/pixtuoid-hook".into()),
            ],
            ..Default::default()
        });
        assert_eq!(
            shims_of(&[one, two, row("antigravity", false)]),
            (
                BTreeMap::from([(PathBuf::from("/a/pixtuoid-hook"), BTreeSet::from(["codex"]))]),
                true
            ),
            "a bare name is PATH's shim, which no install names"
        );
    }

    // PATH, not the override, is what a bare hook runs.
    #[cfg(unix)]
    #[test]
    fn a_bare_hook_is_probed_at_what_path_finds() {
        let (bin, other) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let on_path = stand_in(bin.path(), "exit 3");
        let override_shim = stand_in(other.path(), "exit 4");
        let endpoint = hook::private_endpoint(bin.path(), "none");
        let mut bare = row("claude-code", true);
        bare.diag.install = Some(crate::install::verify::SchemaVerifyResult {
            shims: vec![ShimRef::BareName],
            ..Default::default()
        });
        let d = temp_env::with_vars(
            [
                ("PATH", Some(bin.path().as_os_str())),
                ("PIXTUOID_HOOK", Some(override_shim.as_os_str())),
                (hook::SOCKET_ENV, Some(endpoint.as_os_str())),
            ],
            || collect(&[bare]).unwrap(),
        );
        assert!(!d.bare_off_path);
        let [
            ProbedShim {
                path,
                probed,
                named_by,
            },
        ] = d.shims.as_slice()
        else {
            panic!("one shim, got {}", d.shims.len());
        };
        assert_eq!(path.to_string(), ShownPath::new(&on_path).to_string());
        assert!(
            named_by.is_empty(),
            "no install names PATH's shim: {named_by:?}"
        );
        assert!(
            matches!(probed, ShimProbe::Failed(why) if why.contains('3')),
            "{probed:?}"
        );
    }

    #[tokio::test]
    async fn a_file_of_another_name_is_never_run() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["log-hook.sh", "pixtuoid-hook.sh", "pixtuoid-hook.bak"] {
            assert!(matches!(
                probe(&dir.path().join(name), &beside(dir.path()), EVENT_WAIT).await,
                ShimProbe::NotTested(why) if why.contains("not named")
            ));
        }
    }

    #[tokio::test]
    async fn a_relative_path_is_never_run() {
        let relative = Path::new("bin").join(crate::install::io::hook_sibling_name());
        assert!(matches!(
            probe(&relative, &beside(Path::new("bin")), EVENT_WAIT).await,
            ShimProbe::NotTested(why) if why.contains("relative")
        ));
    }

    /// Where the endpoint is the owned fallback a fresh machine never made, the
    /// probe makes it as the office's bind would.
    #[cfg(unix)]
    #[test]
    fn a_probe_beside_a_fresh_owned_fallback_makes_it() {
        let tmp = tempfile::tempdir().unwrap();
        let owned = tmp.path().join("pixtuoid-42");
        let uid = rustix::process::getuid().as_raw();
        let vet = |path: &Path| hook::vet_owned_tmp_path_in(path, &owned, uid);
        let dir =
            throwaway_vetted(&owned.join("pixtuoid.sock"), vet).expect("a dir beside the endpoint");
        assert_eq!(dir.path().parent(), Some(owned.as_path()));
    }

    /// An endpoint in `dir`, so no probe here touches the real one's dir.
    fn beside(dir: &Path) -> PathBuf {
        hook::private_endpoint(dir, "real")
    }

    /// A stand-in named as the shim is, so the name check passes it.
    #[cfg(unix)]
    fn stand_in(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(crate::install::io::hook_sibling_name());
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_shim_that_ends_badly_fails_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let verdict = probe(
            &stand_in(dir.path(), "exit 3"),
            &beside(dir.path()),
            SHORT_RUN_LIMIT,
        )
        .await;
        assert!(
            matches!(&verdict, ShimProbe::Failed(why) if why.contains('3')),
            "{verdict:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_shim_that_delivers_nothing_fails_after_its_retry() {
        let dir = tempfile::tempdir().unwrap();
        let runs = dir.path().join("runs");
        let body = format!("echo >> '{}'", runs.display());
        let verdict = probe(
            &stand_in(dir.path(), &body),
            &beside(dir.path()),
            SHORT_RUN_LIMIT,
        )
        .await;
        assert!(
            matches!(&verdict, ShimProbe::Failed(why) if why.contains("delivered nothing")),
            "{verdict:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&runs).unwrap().lines().count(),
            ATTEMPTS
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_shim_that_hangs_is_killed_at_the_deadline() {
        const SHORT: Duration = Duration::from_millis(100);
        let dir = tempfile::tempdir().unwrap();
        let verdict = probe(
            &stand_in(dir.path(), "exec sleep 600"),
            &beside(dir.path()),
            SHORT,
        )
        .await;
        assert!(
            matches!(&verdict, ShimProbe::Failed(why) if why.contains("did not exit")),
            "{verdict:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_file_that_will_not_run_fails() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = stand_in(dir.path(), "exit 0");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let verdict = probe(&path, &beside(dir.path()), SHORT_RUN_LIMIT).await;
        assert!(
            matches!(&verdict, ShimProbe::Failed(why) if why.contains("would not run")),
            "{verdict:?}"
        );
    }

    #[tokio::test]
    async fn a_shim_that_is_gone_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(crate::install::io::hook_sibling_name());
        let verdict = probe(&path, &beside(dir.path()), SHORT_RUN_LIMIT).await;
        assert!(
            matches!(&verdict, ShimProbe::Failed(why) if why.contains("would not run")),
            "{verdict:?}"
        );
    }
}
