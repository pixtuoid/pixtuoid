//! Crash reporting: the panic hook that restores the terminal, appends a
//! timestamped backtrace to [`crate::run_log::crash_log_path`], and prints a
//! pre-filled GitHub issue URL.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};

pub(crate) fn install_crash_hook() {
    // stderr's color rule, so a launcher reading the notice through a pipe gets
    // plain text.
    let color = crate::term::stderr_color();
    std::panic::set_hook(Box::new(move |info| {
        let version = env!("CARGO_PKG_VERSION");
        let crash_path = crate::run_log::crash_log_path();
        #[expect(
            clippy::disallowed_methods,
            reason = "the crash report is stamped in the user's own zone"
        )]
        let timestamp = jiff::Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::system())
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string();

        let panic_msg = extract_panic_message(info);
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_default();

        let bt = std::backtrace::Backtrace::force_capture();
        let bt_str = bt.to_string();

        let mut report = String::new();
        report.push_str(&format!("pixtuoid v{version} crashed at {timestamp}\n"));
        report.push_str(&format!("{panic_msg}\n  at {location}\n\n"));
        report.push_str(&bt_str);
        report.push('\n');

        // Owner-only: a backtrace carries the same project paths and agent ids
        // the runtime log does.
        let saved = crate::run_log::open_private_append(&crash_path, std::fs::OpenOptions::new())
            .and_then(|mut f| std::io::Write::write_all(&mut f, report.as_bytes()));

        // Held, or the painter's next frame, on a thread that has not panicked,
        // lands on the restored shell. Taken once the report is saved: a write to a
        // reader that stopped holds it without end.
        let mut out = std::io::stdout().lock();
        // stdout is the stream `setup_terminal` ENTERED the alt screen on, so the
        // restore must go there — on stderr, `pixtuoid run 2>/dev/null` strands it.
        let _ = crate::tui::unwind_terminal_modes(&mut out, crossterm::terminal::disable_raw_mode);

        let issue_url = build_issue_url(version, &location, &bt_str);

        // The payload and the path are text we don't control, so stripped
        // before they reach the terminal; the URL is percent-encoded already.
        let (msg, path) = (
            crate::strip_lines(&panic_msg, "\n  "),
            crate::display_path(&crash_path),
        );
        let sgr = |code: &'static str| if color { code } else { "" };
        let (red, dim, bold, underline, off) = (
            sgr("\x1b[1;31m"),
            sgr("\x1b[2m"),
            sgr("\x1b[1m"),
            sgr("\x1b[4m"),
            sgr("\x1b[0m"),
        );
        let saved_note = match saved {
            Ok(()) => format!(
                "\x20 Full backtrace saved to {dim}{path}{off}\n\
                 \x20 {dim}(attach it if asked, without the paths and names you'd rather not post){off}\n\n"
            ),
            Err(e) => format!(
                "\x20 Couldn't save the full backtrace to {dim}{path}{off}: {}\n\n",
                crate::strip_control_chars(&e.to_string())
            ),
        };
        let notice = format!(
            "\n{red}pixtuoid v{version} crashed — sorry about that.{off}\n\n\
             \x20 {dim}{msg}{off}\n\
             \x20 {dim}at {location}{off}\n\n\
             \x20 {bold}Help fix it{off} — open this link to start a bug report\n\
             \x20 (the place in the code is filled in; say what you were doing, and add the\n\
             \x20 message above if nothing in it is private):\n\n\
             \x20 {underline}{issue_url}{off}\n\n\
             {saved_note}"
        );
        // Not `eprintln!`: a panic inside the hook aborts the process.
        let _ = std::io::Write::write_all(&mut std::io::stderr(), notice.as_bytes());
        // Released here, the lock lets a waiting frame out before the abort; an
        // unwinding build goes on, and prints.
        if cfg!(panic = "abort") {
            std::mem::forget(out);
        }
    }));
}

fn extract_panic_message(info: &std::panic::PanicHookInfo<'_>) -> String {
    if let Some(s) = info.payload().downcast_ref::<&str>() {
        return (*s).to_string();
    }
    if let Some(s) = info.payload().downcast_ref::<String>() {
        return s.clone();
    }
    "unknown panic".to_string()
}

/// Low enough for a signed-out user, who reaches the form through a login link
/// that encodes this one again: GitHub refuses a URL past a limit it doesn't state
/// (<https://docs.github.com/en/issues/tracking-your-work-with-issues/using-issues/creating-an-issue#creating-an-issue-from-a-url-query>).
const MAX_URL_LEN: usize = 4000;

/// Ends a trace the link has no room for.
const TRUNCATED: &str = "...truncated";

/// The bug form's link, with what a public issue may show filled in. The panic
/// message isn't: a formatted one can hold any path, name or text of the user's.
fn build_issue_url(version: &str, location: &str, backtrace: &str) -> String {
    let public = public_location(location);
    // With blank issues off, a link that names no form opens the template picker
    // and loses its text (https://github.com/orgs/community/discussions/148713).
    let mut url = format!(
        "{}/issues/new?template=bug_report.yml&title={}&version={}&logs={}",
        pixtuoid_scene::hit::REPO_URL,
        percent_encode(&format!("Crash at {public}")),
        percent_encode(version),
        percent_encode(&format!(
            "{}/{}\n{public}\n\n",
            std::env::consts::OS,
            std::env::consts::ARCH
        )),
    );
    // Left out: a development build's `at <file>` lines, which can hold the home
    // folder, and the functions std has no name for, which on Windows is all of
    // ours, since no release carries the symbol file.
    let functions = backtrace
        .lines()
        .filter(|line| !line.trim_start().starts_with("at ") && !line.ends_with("<unknown>"));
    for function in functions {
        let line = percent_encode(&format!("{function}\n"));
        if url.len() + line.len() + TRUNCATED.len() > MAX_URL_LEN {
            url.push_str(TRUNCATED);
            break;
        }
        url.push_str(&line);
    }
    url
}

/// `location` without the folders of whoever built the binary: a dependency's is
/// absolute, under their home folder, unless cargo trims it, which is off by
/// default (<https://doc.rust-lang.org/cargo/reference/profiles.html#trim-paths>).
/// An absolute path in neither layout below keeps no folder, since any of them
/// could be the user's.
fn public_location(location: &str) -> String {
    let parts: Vec<&str> = location.split(['/', '\\']).collect();
    let absolute = parts[0].is_empty() || parts[0].ends_with(':');
    let first = match parts.as_slice() {
        _ if !absolute => 0,
        // `/rustc/<hash>/library/…`, the standard library.
        ["", "rustc", _, _, ..] => 3,
        // `registry/src/<registry>/<crate>/…`, a dependency.
        _ => parts
            .windows(2)
            .rposition(|pair| pair == ["registry", "src"])
            .map(|at| at + 3)
            .filter(|&at| at < parts.len())
            .unwrap_or(parts.len() - 1),
    };
    parts[first..].join("/")
}

fn percent_encode(s: &str) -> String {
    /// All but the unreserved characters
    /// (<https://www.rfc-editor.org/rfc/rfc3986#section-2.3>).
    const ESCAPED: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    utf8_percent_encode(s, ESCAPED).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `name`'s path as libtest's `--exact` reads it: the module path less the
    /// crate, so a re-exec still finds the test after this module moves.
    #[cfg(unix)]
    fn this_test(name: &str) -> String {
        let module = module_path!()
            .split_once("::")
            .map_or(module_path!(), |(_, m)| m);
        format!("{module}::{name}")
    }

    /// Unix-only, and so is every test that reads it: crossterm dispatches on a
    /// PROCESS-GLOBAL ansi-support flag rather than on the writer, and under
    /// `windows-test` that flag is false — the sequences go to the real console,
    /// so no writer, in-memory or piped, ever sees a byte to assert on.
    #[cfg(unix)]
    const LEAVE_ALT_SCREEN: &str = "\x1b[?1049l";

    /// The notice colors as the one stream rule says for stderr, re-exec'd as
    /// the stream test is: plain into a pipe unless `$CLICOLOR_FORCE` forces it,
    /// and colored on a terminal even with stdout a pipe.
    #[cfg(unix)]
    #[test]
    fn the_crash_notice_colors_by_the_one_stream_rule() {
        const CHILD: &str = "PIXTUOID_CRASH_HOOK_COLOR_CHILD";
        if std::env::var_os(CHILD).is_some() {
            install_crash_hook();
            panic!("deliberate panic: the crash-hook color probe");
        }
        let state = tempfile::tempdir().unwrap();
        let child = |force: Option<&str>| {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args([
                    "--exact",
                    &this_test("the_crash_notice_colors_by_the_one_stream_rule"),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("XDG_STATE_HOME", state.path())
                .env("TERM", "xterm-256color")
                .env_remove("NO_COLOR")
                .env_remove("CLICOLOR_FORCE")
                .env_remove("FORCE_COLOR");
            if let Some(force) = force {
                child.env("CLICOLOR_FORCE", force);
            }
            child
        };
        for (force, colored) in [(None, false), (Some("1"), true)] {
            let stderr =
                String::from_utf8_lossy(&child(force).output().unwrap().stderr).into_owned();
            assert!(stderr.contains("crashed"), "{stderr:?}");
            assert_eq!(stderr.contains('\u{1b}'), colored, "{force:?}: {stderr:?}");
        }

        let pty = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize::default())
            .unwrap();
        let tty = pty.master.tty_name().expect("the pty's name");
        let mut reader = pty.master.try_clone_reader().unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = std::io::Read::read_to_end(&mut reader, &mut out);
            let _ = sent.send(out);
        });
        let mut on_tty = child(None);
        on_tty.stdout(std::process::Stdio::piped()).stderr(
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(tty)
                .unwrap(),
        );
        let mut run = on_tty.spawn().unwrap();
        drop((on_tty, pty.slave));
        run.wait().unwrap();
        let stderr = received
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the pty's output");
        let stderr = String::from_utf8_lossy(&stderr);
        assert!(
            stderr.contains("crashed") && stderr.contains('\u{1b}'),
            "{stderr:?}"
        );
    }

    /// The panic hook is process-global and writes to a real fd, so the only way
    /// to observe which stream it chose is from outside: re-exec this test binary
    /// with the child marker, let a real panic fire the hook, read the pipes apart.
    #[cfg(unix)]
    #[test]
    fn the_hook_restores_on_stdout_and_keeps_the_report_on_stderr() {
        const CHILD: &str = "PIXTUOID_CRASH_HOOK_STREAM_CHILD";
        if std::env::var_os(CHILD).is_some() {
            install_crash_hook();
            panic!("deliberate panic: the crash-hook stream probe");
        }
        // Isolated XDG_STATE_HOME so the child's crash.log never lands in the
        // developer's real ~/.local/state.
        let state = tempfile::tempdir().unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &this_test("the_hook_restores_on_stdout_and_keeps_the_report_on_stderr"),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("XDG_STATE_HOME", state.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stdout.contains(LEAVE_ALT_SCREEN),
            "the alt screen is ENTERED on stdout (tui::setup_terminal), so the panic \
             restore must go there — on stderr, `pixtuoid run 2>/dev/null` strands it.\n\
             stdout: {stdout:?}"
        );
        assert!(
            !stderr.contains(LEAVE_ALT_SCREEN),
            "stderr is the human-readable channel, not the terminal-mode one: {stderr:?}"
        );
        assert!(
            stderr.contains("crashed"),
            "the crash report itself still belongs on stderr: {stderr:?}"
        );
    }

    /// A thread parked in a write no one reads holds stdout for good.
    #[cfg(unix)]
    #[test]
    fn the_report_is_saved_while_another_thread_holds_stdout() {
        const CHILD: &str = "PIXTUOID_CRASH_HOOK_HELD_STDOUT_CHILD";
        if std::env::var_os(CHILD).is_some() {
            install_crash_hook();
            let (held, holds) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _stdout = std::io::stdout().lock();
                held.send(()).unwrap();
                loop {
                    std::thread::park();
                }
            });
            holds.recv().unwrap();
            panic!("deliberate panic: the crash-hook held-stdout probe");
        }
        let state = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &this_test("the_report_is_saved_while_another_thread_holds_stdout"),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("XDG_STATE_HOME", state.path())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let log = state.path().join("pixtuoid/crash.log");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let saved = || std::fs::read_to_string(&log).is_ok_and(|t| t.contains("held-stdout probe"));
        while !saved() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let saved = saved();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(saved, "no report at {}", log.display());
    }

    /// The painter runs on while the hook reports another thread's panic.
    #[cfg(unix)]
    #[test]
    fn no_frame_lands_between_the_restore_and_the_notice() {
        const CHILD: &str = "PIXTUOID_CRASH_HOOK_PAINTER_CHILD";
        const FRAME: &str = "<frame>";
        if std::env::var_os(CHILD).is_some() {
            install_crash_hook();
            let (painting, painted) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                loop {
                    let _ = std::io::Write::write_all(&mut std::io::stdout(), FRAME.as_bytes());
                    let _ = painting.send(());
                }
            });
            painted.recv().unwrap();
            panic!("deliberate panic: the crash-hook painter probe");
        }
        let state = tempfile::tempdir().unwrap();
        // One pipe, so the two streams keep their order.
        let (mut said, tx) = std::io::pipe().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                &this_test("no_frame_lands_between_the_restore_and_the_notice"),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("XDG_STATE_HOME", state.path())
            .stdout(tx.try_clone().unwrap())
            .stderr(tx);
        let mut running = child.spawn().unwrap();
        // It holds this process's ends of the pipe.
        drop(child);
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut said, &mut out).unwrap();
        running.wait().unwrap();
        let out = String::from_utf8_lossy(&out);
        let (_, after) = out.split_once(LEAVE_ALT_SCREEN).expect("the restore");
        let (between, _) = after.split_once("crashed").expect("the notice");
        assert!(!between.contains(FRAME), "{between:?}");
    }

    /// The notice points at the crash log only when it was written; one that
    /// can't be is said to be unsaved, with why.
    #[cfg(unix)]
    #[test]
    fn the_hook_points_at_the_backtrace_only_when_it_saved_it() {
        const CHILD: &str = "PIXTUOID_CRASH_HOOK_SAVE_CHILD";
        if std::env::var_os(CHILD).is_some() {
            install_crash_hook();
            panic!("deliberate panic: the crash-hook save probe");
        }
        let tmp = tempfile::tempdir().unwrap();
        let writable = tmp.path().join("writable");
        // A file where the state dir goes, so the crash log's dir can't be made.
        let blocked = tmp.path().join("blocked");
        std::fs::write(&blocked, "").unwrap();
        for (state, saved) in [(writable, true), (blocked, false)] {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &this_test("the_hook_points_at_the_backtrace_only_when_it_saved_it"),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("XDG_STATE_HOME", &state)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert_eq!(stderr.contains("saved to"), saved, "{stderr:?}");
            assert_eq!(
                stderr.contains("Couldn't save the full backtrace"),
                !saved,
                "{stderr:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_hook_strips_the_payload_and_survives_a_broken_stderr() {
        const CHILD: &str = "PIXTUOID_CRASH_HOOK_PAYLOAD_CHILD";
        const PAYLOAD: &str = "\u{1b}]0;pwned\u{7}\u{202e}";
        /// libtest's exit status for a run with a failed test.
        const LIBTEST_FAILED: i32 = 101;
        if std::env::var_os(CHILD).is_some() {
            install_crash_hook();
            panic!("deliberate panic {PAYLOAD}\nsecond line");
        }
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join(format!("state{PAYLOAD}"));
        let child = || {
            let mut c = std::process::Command::new(std::env::current_exe().unwrap());
            c.args([
                "--exact",
                &this_test("the_hook_strips_the_payload_and_survives_a_broken_stderr"),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("XDG_STATE_HOME", &state);
            c
        };

        let out = child().output().unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("deliberate panic ]0;pwned\n  second line"),
            "{stderr:?}"
        );
        assert!(
            stderr.contains("state]0;pwned/pixtuoid/crash.log"),
            "{stderr:?}"
        );
        assert!(
            !stderr.contains(PAYLOAD) && !stderr.contains('\u{202e}'),
            "{stderr:?}"
        );
        // The payload is in the message and in the state dir's name.
        let link = stderr.lines().find(|line| line.contains("/issues/new?"));
        let link = link.expect("the notice has the link");
        assert!(link.contains("title=Crash%20at%20"), "{link}");
        assert!(!link.contains("pwned"), "{link}");

        // A reader-gone pipe, not a closed fd: std swallows EBADF on stderr.
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let status = child()
            .stdout(std::process::Stdio::null())
            .stderr(writer)
            .status()
            .unwrap();
        assert_eq!(
            status.code(),
            Some(LIBTEST_FAILED),
            "a failed write in the hook is a second panic, and that aborts: {status:?}"
        );
    }

    #[test]
    fn the_issue_link_names_the_bug_form_and_fills_only_its_text_fields() {
        const FORM: &str = "bug_report.yml";
        let yaml = crate::test_io::repo_file(&format!(".github/ISSUE_TEMPLATE/{FORM}"));
        let form = crate::install::merge::single_yaml_doc(&yaml, FORM)
            .unwrap()
            .unwrap();
        let text_fields: Vec<&str> = form["body"]
            .as_sequence()
            .unwrap()
            .iter()
            .filter(|field| matches!(field["type"].as_str(), Some("input" | "textarea")))
            .filter_map(|field| field.as_mapping_get("id")?.as_str())
            .collect();

        let url = build_issue_url("0.4.0", "file.rs:1:1", "bt");
        let query = url
            .strip_prefix(&format!("{}/issues/new?", pixtuoid_scene::hit::REPO_URL))
            .unwrap();
        let params: Vec<(&str, &str)> = query
            .split('&')
            .map(|param| param.split_once('=').unwrap())
            .collect();
        let logs = percent_encode(&format!(
            "{}/{}\nfile.rs:1:1\n\nbt\n",
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
        let title = percent_encode("Crash at file.rs:1:1");
        let fields = [("version", "0.4.0"), ("logs", &logs)];
        assert_eq!(params[..2], [("template", FORM), ("title", &title)]);
        assert_eq!(params[2..], fields);
        for (name, _) in fields {
            assert!(
                text_fields.contains(&name),
                "{FORM} has no text field `{name}`: {text_fields:?}"
            );
        }
    }

    #[test]
    fn the_issue_link_shortens_every_absolute_location() {
        for (location, public) in [
            ("crates/app/src/c.rs:1:2", "crates/app/src/c.rs:1:2"),
            (
                "/home/ada/.cargo/registry/src/index/dep-1.0.0/src/a/b.rs:1:2",
                "dep-1.0.0/src/a/b.rs:1:2",
            ),
            (
                "C:/Users/ada/.cargo/registry/src/index/dep-1.0.0/src/a/b.rs:1:2",
                "dep-1.0.0/src/a/b.rs:1:2",
            ),
            (
                "/rustc/20ddd0171/library/core/src/cell.rs:1:2",
                "library/core/src/cell.rs:1:2",
            ),
            (
                "/home/ada/.rustup/toolchains/t/lib/rustlib/src/rust/library/core/src/cell.rs:1:2",
                "cell.rs:1:2",
            ),
            (
                "/home/ada/.cargo/git/checkouts/dep-1a2b/3c4d/src/b.rs:1:2",
                "b.rs:1:2",
            ),
            ("/home/ada/work/dep/src/b.rs:1:2", "b.rs:1:2"),
            ("/home/ada/src/app/target/out/gen.rs:1:2", "gen.rs:1:2"),
            ("/home/ada/registry/src/gen.rs:1:2", "gen.rs:1:2"),
        ] {
            let public = percent_encode(public);
            for location in [location, &location.replace('/', "\\")] {
                let url = build_issue_url("0.4.0", location, "bt");
                for before in ["title=Crash%20at%20", "%0A"] {
                    assert!(
                        url.contains(&format!("{before}{public}")),
                        "{location}: {url}"
                    );
                }
                assert!(!url.contains("ada"), "{location}: {url}");
            }
        }
    }

    #[test]
    fn the_issue_link_leaves_the_files_out_of_a_real_trace() {
        let trace = std::backtrace::Backtrace::force_capture().to_string();
        assert!(trace.contains(".rs:"), "a test build names files: {trace}");
        let url = build_issue_url("0.4.0", "file:1:1", &trace);
        assert!(!url.contains(".rs"), "{url}");
        assert!(url.contains("backtrace"), "the functions stay: {url}");
    }

    #[test]
    fn the_issue_link_leaves_out_functions_without_a_name() {
        let url = build_issue_url("0.4.0", "f.rs:1:1", "   0: <unknown>\n   1: main\n");
        assert!(url.ends_with(&percent_encode("\n\n   1: main\n")), "{url}");
    }

    #[test]
    fn the_issue_link_escapes_what_a_functions_name_holds() {
        let frame = "1: a_b::run::<dyn Iterator<Item = &u8>>::{closure#0}\n";
        let url = build_issue_url("0.4.0", "f.rs:1:1", frame);
        let escaped = "%0A1%3A%20a_b%3A%3Arun%3A%3A%3Cdyn%20Iterator%3CItem%20%3D%20%26u8%3E%3E%3A%3A%7Bclosure%230%7D%0A";
        assert!(url.ends_with(escaped), "{url}");
    }

    #[test]
    fn the_issue_link_is_cut_at_a_whole_frame() {
        const FRAME: &str = "  1: <T as Frame>::call\n";
        let frame = percent_encode(FRAME);
        // Every room the last frame can leave, the marker's own included.
        for pad in 0..frame.len() {
            let url = build_issue_url(&"0".repeat(pad), "f.rs:1:1", &FRAME.repeat(MAX_URL_LEN));
            assert!(url.len() <= MAX_URL_LEN, "{}", url.len());
            assert!(url.len() + frame.len() > MAX_URL_LEN, "{}", url.len());
            assert!(url.ends_with(&format!("{frame}{TRUNCATED}")), "{url}");
        }
    }
}
