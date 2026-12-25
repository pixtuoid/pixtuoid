//! Process-level contracts of the REAL `pixtuoid` binary — anything that only
//! holds once clap, config resolution, and the runtime are wired together, which
//! no in-process test can reach. Keep new tests to that bar rather than letting
//! this become a general binary-test dumping ground.
//!
//! Determinism: the goldens are a function of the REGISTRY, not of what's
//! installed on the test machine — SO LONG AS the environment is fully isolated,
//! which is why every arm clears the env and points HOME at an empty tempdir.
//! Every row is then `connected: false` (no hooks installed, no flag set), so
//! `cli_present` is the only field that varies,
//! and it splits on registry shape: a target-bearing source probes absent in the
//! empty HOME → `false`, a no-target one has no target to probe → `true`.
//! Unix-only: the Windows home-var isolation differs and can't be verified here.
#![cfg(unix)]

mod common;

#[test]
fn sources_json_lists_every_source_in_an_isolated_home() {
    let home = tempfile::tempdir().expect("tempdir");

    let output = common::isolated(&["sources", "--json"], home.path())
        .output()
        .expect("run pixtuoid sources --json");

    assert!(
        output.status.success(),
        "sources --json exited non-zero: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    // A `.json` golden compares structurally (key-order-insensitive), so a serde
    // field reorder doesn't churn it; update with `SNAPSHOTS=overwrite`.
    let golden = snapbox::Data::read_from(
        std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/snapshots/cli/sources.json"
        )),
        None,
    );
    snapbox::assert_data_eq!(stdout, golden.raw());
}

/// The `--json` DELIVERY contract, not just its row shape: a FAILING
/// `connect`/`disconnect` still prints the `OutcomeRow` array to STDOUT and
/// exits NON-ZERO, so a `$?`-checking caller (Raycast recovers the rows from a
/// rejected `execFile` via `stdout.startsWith("[")`) gets BOTH the per-source
/// detail and a real error signal. Invisible to the row-shape schema goldens.
#[test]
fn a_failing_connect_emits_the_outcome_rows_and_exits_nonzero() {
    let home = tempfile::tempdir().expect("tempdir");
    // Block claude-code's hook install deterministically: its plugin dir as a
    // regular FILE makes writing the hooks file error.
    let pixtuoid_config = home.path().join(".config").join("pixtuoid");
    std::fs::create_dir_all(&pixtuoid_config).expect("pixtuoid config dir");
    std::fs::write(pixtuoid_config.join("claude-plugin"), b"not a directory")
        .expect("seed the plugin dir as a file");

    let output = common::isolated(&["connect", "claude-code", "--json"], home.path())
        .output()
        .expect("run pixtuoid connect --json");

    assert!(
        !output.status.success(),
        "a failing connect must exit non-zero (the $?-checking caller's signal); stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("utf-8 stdout");
    let rows: Vec<serde_json::Value> = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!("failing connect must still print the OutcomeRow array to stdout: {e}: {stdout:?}")
    });
    assert_eq!(
        rows.len(),
        1,
        "exactly one OutcomeRow per requested id: {rows:?}"
    );
    assert_eq!(
        rows[0]["id"], "claude-code",
        "the row names the requested id"
    );
    assert_eq!(
        rows[0]["outcome"], "failed",
        "a blocked install surfaces as `failed`, never a clean success: {rows:?}"
    );
}

/// Writing to another tool's config is opt-in, so `setup` alone connects
/// nothing, and the plain reports show what `setup --yes` left. The fake
/// `claude` enables no plugin, so it leaves an install `doctor` must call broken.
#[test]
fn setup_connects_only_on_yes_and_the_plain_reports_show_it() {
    let home = tempfile::tempdir().expect("tempdir");
    // Claude Code counts as detected by its `~/.claude` dir alone.
    std::fs::create_dir_all(home.path().join(".claude")).expect("seed ~/.claude");
    let stdout = |args: &[&str]| {
        let output = common::isolated(args, home.path())
            .output()
            .expect("run pixtuoid");
        assert!(output.status.success(), "{args:?}: {output:?}");
        String::from_utf8(output.stdout).expect("utf-8 stdout")
    };
    let state = |id: &str| {
        let list = stdout(&["sources"]);
        let (_, state) = list
            .lines()
            .find_map(|row| row.split_once(id))
            .expect("a row for the id");
        state.trim().to_owned()
    };

    let preview = stdout(&["setup"]);
    assert!(preview.contains("claude-code"), "{preview}");
    assert_eq!(state("claude-code"), "disconnected");

    stdout(&["setup", "--yes"]);
    assert_eq!(state("claude-code"), "connected");
    assert_eq!(state("codex"), "not installed");
    let report = stdout(&["doctor"]);
    assert!(
        report.contains("fix: run `pixtuoid connect claude-code`"),
        "{report}"
    );
}

/// The gate's own announcement, the constant message `runtime/gate.rs` logs.
/// Paired by literal because an integration test cannot see the binary's
/// internals; the negative arm below is what fails if the two drift apart.
const GATE_DROP_MSG: &str = "dropping events: source not connected";

/// Everything a caller needs to tell "the gate kept the scene empty" apart from
/// "the replay never happened" — an assertion of ABSENCE is only evidence when
/// the thing that should have produced presence demonstrably reached the code.
struct Replay {
    out: String,
    /// The child's stderr, which carries the gate's announcement. It must not
    /// share `out`'s file: two handles on one `NamedTempFile` keep independent
    /// offsets and overwrite each other.
    err: String,
    /// Whether the fixture is readable under the WATCHED sessions root.
    fixture_landed: bool,
}

/// `Child::drop` neither kills nor waits, so any panic between spawn and the
/// explicit kill would orphan a `run --headless` loop — which exits only on
/// a quit signal or when its reader leaves — reparented to init and writing to an already-deleted temp file.
struct Reaped(std::process::Child);

impl Drop for Reaped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Run a headless pixtuoid against an isolated everything and drip a real Codex
/// rollout into its sessions root. The ids `pixtuoid connect` installs first are
/// the ONLY difference between the two arms below, so any behavioural difference
/// is attributable to them alone — which is why the log level is fixed here rather
/// than varied per arm.
fn headless_replay(connect: &[&str]) -> Replay {
    use std::io::Write;

    // Read the fixture BEFORE spawning, so a read panic stays on the near side
    // of the kill.
    let capture = pixtuoid_core::harness::sources_root().join("codex/fixtures/permission-hermetic");
    let fixture = pixtuoid_core::harness::transcript_in("codex", &capture)
        .unwrap_or_else(|found| panic!("one codex rollout, found {found:?}"));
    let body = std::fs::read_to_string(&fixture).expect("committed permission-hermetic fixture");

    let home = tempfile::tempdir().expect("home");
    let cfg = tempfile::tempdir().expect("config");
    let sessions = home.path().join(".codex/sessions");
    std::fs::create_dir_all(&sessions).expect("sessions");
    std::fs::create_dir_all(home.path().join(".claude/projects")).expect("projects");
    let out = tempfile::NamedTempFile::new().expect("stdout file");
    let err = tempfile::NamedTempFile::new().expect("stderr file");

    for id in connect {
        // The rollout rides the transcript, so the shim the hooks name never runs.
        let done = common::isolated(&["connect", id], home.path())
            .env("XDG_CONFIG_HOME", cfg.path())
            .env("PIXTUOID_HOOK", "/usr/bin/true")
            .output()
            .expect("run pixtuoid connect");
        assert!(
            done.status.success(),
            "connect {id}: {}{}",
            String::from_utf8_lossy(&done.stdout),
            String::from_utf8_lossy(&done.stderr)
        );
    }

    // Isolate the SOCKET too, and not merely for hygiene: on the default socket
    // a live CC session's hook traffic on the developer's machine lands in this
    // run's scene, and the negative arm would see a sprite unrelated to Codex.
    let sock = home.path().join("hook.sock");

    // `debug` is required, not incidental: the gate's announcement is the only
    // observable proof of WHY a scene stayed empty.
    let child = common::isolated(&["run", "--headless"], home.path())
        .args(["--log-level", "debug"])
        .env("XDG_CONFIG_HOME", cfg.path())
        .env("PIXTUOID_SOCKET", &sock)
        .stdout(out.reopen().expect("stdout handle"))
        .stderr(err.reopen().expect("stderr handle"))
        .spawn()
        .expect("spawn pixtuoid run --headless");
    let mut child = Reaped(child);

    // Startup slack for the watcher to bind, not a path selector: the rollout is
    // picked up whether it arrives as an append or is already present.
    std::thread::sleep(std::time::Duration::from_millis(200));

    let landed =
        sessions.join("rollout-2026-01-01T00-00-00-0a0a0a0a-0b0b-0c0c-0d0d-0e0e0e0e0e0e.jsonl");
    let mut f = std::fs::File::create(&landed).unwrap();
    f.write_all(body.as_bytes()).unwrap();
    f.sync_all().unwrap();
    drop(f);

    // Poll until the run has DECIDED, so both arms exit on a POSITIVE signal
    // rather than waiting out a fixed timeout to conclude an absence. `if let
    // Ok` rather than `unwrap_or_default`: a torn read mid-write must not blank
    // an already-good buffer.
    let deadline = std::time::Instant::now() + STARTS_WITHIN;
    let (mut seen_out, mut seen_err) = (String::new(), String::new());
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if let Ok(s) = std::fs::read_to_string(out.path()) {
            seen_out = s;
        }
        if let Ok(s) = std::fs::read_to_string(err.path()) {
            seen_err = s;
        }
        // Each arm waits for ALL the evidence it will assert: the gate announces
        // the drop before the summary loop has printed its first line, so
        // breaking on the announcement alone returns an empty stdout and reds
        // the very assertion it was meant to satisfy.
        let rendered = seen_out.contains("cx·");
        let gated = seen_err.contains(GATE_DROP_MSG) && seen_out.contains("agents=[");
        if rendered || gated {
            break;
        }
    }

    let _ = child.0.kill();
    let _ = child.0.wait();
    Replay {
        out: seen_out,
        err: seen_err,
        fixture_landed: landed.metadata().is_ok_and(|m| m.len() > 0),
    }
}

#[test]
fn connected_codex_rollout_becomes_a_sprite() {
    let r = headless_replay(&["codex"]);
    assert!(
        r.fixture_landed,
        "the fixture must reach the watched sessions root\nstderr:\n{}",
        r.err
    );
    assert!(
        r.out.contains("cx·"),
        "a connected Codex rollout must render a cx· sprite\nstdout:\n{}\nstderr:\n{}",
        r.out,
        r.err
    );
    assert!(
        !r.err.contains(GATE_DROP_MSG),
        "a CONNECTED source must not be announced as gated\nstderr:\n{}",
        r.err
    );
}

/// The same rollout with codex unconnected renders nothing — and, crucially, for
/// the RIGHT reason. Asserting only the absence would be satisfied by any
/// breakage that stopped the rollout reaching the watcher at all, so what this
/// pins is the gate's own announcement plus the fixture-landed check.
#[test]
fn disconnected_codex_rollout_is_dropped_by_the_gate() {
    let r = headless_replay(&[]);
    assert!(
        r.fixture_landed,
        "the fixture must reach the watched sessions root\nstderr:\n{}",
        r.err
    );
    assert!(
        r.err.contains(GATE_DROP_MSG) && r.err.contains("codex"),
        "the gate must announce dropping codex's events\nstderr:\n{}",
        r.err
    );
    assert!(
        !r.out.contains("cx·"),
        "a DISCONNECTED Codex rollout must render no sprite\nstdout:\n{}",
        r.out
    );
    assert!(
        r.out.contains("agents=[]"),
        "the run must still be alive and reporting an empty scene\nstdout:\n{}",
        r.out
    );
}

/// Room for a headless run to start on a loaded machine.
const STARTS_WITHIN: std::time::Duration = std::time::Duration::from_secs(20);

/// The text a headless run writes to `at`, once it holds `needle`.
fn text_once_it_says(at: &std::path::Path, needle: &str) -> String {
    let deadline = std::time::Instant::now() + STARTS_WITHIN;
    loop {
        let text = std::fs::read_to_string(at).unwrap_or_default();
        if text.contains(needle) {
            return text;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "never said {needle:?}:\n{text}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// The faulty line of another CLI's config can hold an API key, so whatever
/// pixtuoid prints or logs about it says where it is, never what it holds.
#[test]
fn a_broken_codex_config_is_reported_without_its_faulty_line() {
    const KEY: &str = "made-up-key";
    let home = tempfile::tempdir().expect("home");
    let pixtuoid = |args: &[&str]| {
        let mut cmd = common::isolated(args, home.path());
        cmd.env("PIXTUOID_HOOK", "/usr/bin/true");
        cmd
    };
    let connected = pixtuoid(&["connect", "codex"]).output().expect("connect");
    assert!(connected.status.success(), "{connected:?}");
    let codex = home.path().join(".codex");
    std::fs::create_dir_all(&codex).expect("codex home");
    std::fs::write(
        codex.join("config.toml"),
        format!("[mcp_servers.tracker.env]\nTOKEN = \"old\"\nTOKEN = \"{KEY}\"\n"),
    )
    .expect("a broken config");

    let err = tempfile::NamedTempFile::new().expect("stderr file");
    let run = pixtuoid(&["run", "--headless"])
        .stdout(std::process::Stdio::null())
        .stderr(err.reopen().expect("stderr handle"))
        .spawn()
        .expect("spawn pixtuoid run --headless");
    let run = Reaped(run);
    let log = text_once_it_says(err.path(), "could not re-copy the plugin to this build");
    drop(run);

    let mut reports = vec![("the log".to_owned(), log)];
    for args in [
        &["doctor"][..],
        &["connect", "codex"],
        &["connect", "codex", "--json"],
        &["disconnect", "codex"],
        &["disconnect", "codex", "--json"],
    ] {
        let out = pixtuoid(args).output().expect("run pixtuoid");
        let said = [out.stdout, out.stderr].concat();
        reports.push((args.join(" "), String::from_utf8_lossy(&said).into_owned()));
    }
    for (what, said) in reports {
        assert!(
            said.contains("line 3, column 1"),
            "{what} says where:\n{said}"
        );
        assert!(!said.contains(KEY), "{what} quotes the line:\n{said}");
    }
}

/// A quit signal ends a headless run through its unwind (the loop logs its
/// shutdown) and then the kernel's own verdict: the process dies BY the signal,
/// so a parent shell reads an interrupt rather than a clean exit.
#[test]
fn a_quit_signal_unwinds_a_headless_run_then_ends_it_by_that_signal() {
    use std::os::unix::process::ExitStatusExt;

    let home = tempfile::tempdir().expect("home");
    let out = tempfile::NamedTempFile::new().expect("stdout file");
    let err = tempfile::NamedTempFile::new().expect("stderr file");
    let child = common::isolated(&["run", "--headless"], home.path())
        .args(["--log-level", "info"])
        .env("PIXTUOID_SOCKET", home.path().join("hook.sock"))
        .stdout(out.reopen().expect("stdout handle"))
        .stderr(err.reopen().expect("stderr handle"))
        .spawn()
        .expect("spawn pixtuoid run --headless");
    let mut child = Reaped(child);

    // The first summary line prints from inside the loop, past the arming.
    text_once_it_says(out.path(), "agents=[");

    // SAFETY: signalling a child this test spawned and still owns.
    unsafe {
        libc::kill(child.0.id().cast_signed(), libc::SIGTERM);
    }
    let status = child.0.wait().expect("wait");

    let stderr = std::fs::read_to_string(err.path()).unwrap_or_default();
    assert!(stderr.contains("shutting down"), "no unwind ran:\n{stderr}");
    assert_eq!(status.signal(), Some(libc::SIGTERM), "status {status:?}");
}

/// A read a stalled disk holds forever, here the reducer's of the day's count
/// from a FIFO no one writes, keeps a quit from ending the run only as long as
/// the exit's own bounds: the run still dies by its signal.
#[test]
fn a_quit_leaves_a_stalled_read_behind_and_still_ends_by_its_signal() {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::ExitStatusExt;
    /// Far past the exit's own bounds, and short of the hang this pins.
    const STALLED_EXIT_WITHIN: std::time::Duration = std::time::Duration::from_secs(10);

    let home = tempfile::tempdir().expect("home");
    let state = home.path().join(".local/state/pixtuoid");
    std::fs::create_dir_all(&state).expect("state dir");
    let fifo = state.join("today.json");
    let at = std::ffi::CString::new(fifo.as_os_str().as_bytes()).expect("no NUL");
    // SAFETY: `at` is a NUL-terminated path this test owns.
    assert_eq!(unsafe { libc::mkfifo(at.as_ptr(), 0o600) }, 0, "mkfifo");
    let err = tempfile::NamedTempFile::new().expect("stderr file");
    let child = common::isolated(&["run", "--headless"], home.path())
        .args(["--log-level", "info"])
        .stdout(std::process::Stdio::null())
        .stderr(err.reopen().expect("stderr handle"))
        .spawn()
        .expect("spawn pixtuoid run --headless");
    let mut child = Reaped(child);

    // Logged past the arming, so the signal is the run's to handle.
    text_once_it_says(err.path(), "headless mode");
    let deadline = std::time::Instant::now() + STARTS_WITHIN;
    // A nonblocking open for writing fails until a reader waits on the FIFO,
    // and held open, never written, it keeps that read waiting
    // (https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html#tag_17_372_03,
    // "When opening a FIFO";
    // https://pubs.opengroup.org/onlinepubs/9799919799/functions/read.html#tag_17_476_03,
    // "an empty pipe or FIFO").
    let _held = loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo)
        {
            Ok(writer) => break writer,
            Err(_) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "nothing read the count"
                );
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    };

    // SAFETY: signalling a child this test spawned and still owns.
    unsafe {
        libc::kill(child.0.id().cast_signed(), libc::SIGTERM);
    }
    let quit = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.0.try_wait().expect("wait") {
            break status;
        }
        assert!(
            quit.elapsed() < STALLED_EXIT_WITHIN,
            "the exit waited on the stalled read"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(status.signal(), Some(libc::SIGTERM), "status {status:?}");
}
