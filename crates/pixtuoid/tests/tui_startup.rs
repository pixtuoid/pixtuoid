//! The TUI on a real pty, with this test playing the terminal: it answers the
//! startup queries, types and pastes.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, ExitStatus, NativePtySystem, PtySize, PtySystem};

mod common;

/// Each startup query the terminal answers, with the reply of a truecolor
/// terminal that keeps synchronized output (DECRQSS, <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Device-Control-functions>;
/// DECRQM and DA1, <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Functions-using-CSI-_-ordered-by-the-final-character_s_>).
/// The SGR reply's text ends in `m`, the office's mute key. The last is the
/// end of the graphics probe, which kitty's replies answer.
const ANSWERS: [(&[u8], &[u8]); 4] = [
    (b"\x1bP$qm\x1b\\", b"\x1bP1$r0;48;2;1;2;3m\x1b\\"),
    (b"\x1b[?2026$p", b"\x1b[?2026;2$y"),
    (b"\x1b[c", b"\x1b[?62;22c"),
    (
        b"\x1b[5n",
        b"\x1bP>|kitty(0.51.1)\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[6;41;17t\x1b[0n",
    ),
];
/// [`ANSWERS`]' rows.
const DECRQSS: usize = 0;
const DECRQM: usize = 1;
const DA1: usize = 2;
/// How far the terminal is: each reply lands this long after its query. Slower
/// than a terrestrial round trip, the slow link the query budget is sized for.
const LINK_RTT: Duration = Duration::from_millis(500);
/// Of one length, so that the reader's `tail` holds any that a read cuts.
type ModeSequence = [u8; 8];
/// crossterm's `EnterAlternateScreen` and `LeaveAlternateScreen`, around each
/// query and around the office.
const ALT_SCREEN: &[u8] = b"\x1b[?1049h";
const LEFT_ALT_SCREEN: &ModeSequence = b"\x1b[?1049l";
/// The first of crossterm's `EnableMouseCapture`, which only the office's setup
/// writes: the startup is past its queries.
const MOUSE_SET: &[u8] = b"\x1b[?1000h";
/// `tui`'s `BEGIN_SYNC` and `END_SYNC`, which the office writes only around a
/// frame until it quits.
const FRAME: &ModeSequence = b"\x1b[?2026h";
const FRAME_END: &ModeSequence = b"\x1b[?2026l";
// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-Bracketed-Paste-Mode>
const PASTE_SET: &ModeSequence = b"\x1b[?2004h";
const PASTE_RESET: &ModeSequence = b"\x1b[?2004l";
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-FocusIn_FocusOut>
const FOCUS_SET: &ModeSequence = b"\x1b[?1004h";
const FOCUS_RESET: &ModeSequence = b"\x1b[?1004l";
const FOCUS_IN: &[u8] = b"\x1b[I";
/// A size the office lays out in.
const SIZE: PtySize = PtySize {
    rows: 40,
    cols: 120,
    pixel_width: 0,
    pixel_height: 0,
};
/// How long the office may take to start and to exit once told to, and `doctor`
/// to report.
const BUDGET: Duration = Duration::from_secs(20);
/// How long a typed `q` gets to quit the office before it is typed again: one
/// typed before the office reads input is discarded with what the startup left.
const RETYPE: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(20);

/// The reply to each [`ANSWERS`] row asked.
type Answer = fn(usize) -> Vec<u8>;

/// What the terminal has seen of the office's output.
#[derive(Default)]
struct Seen {
    /// The [`ANSWERS`] rows asked, in order.
    asked: Vec<usize>,
    /// Replies not yet sent.
    pending: usize,
    started: bool,
    painted: bool,
    bracketed_paste: bool,
}

/// What a run of the office showed.
struct Run {
    asked: Vec<usize>,
    status: ExitStatus,
    seeded: String,
    config: String,
}

/// The office's process, killed if the test ends before it exits.
struct Reaped(Box<dyn portable_pty::Child + Send + Sync>);

impl Drop for Reaped {
    fn drop(&mut self) {
        if self.0.try_wait().is_ok_and(|status| status.is_none()) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// The earliest [`ANSWERS`] query in `out`: its row and where it ends.
fn next_query(out: &[u8]) -> Option<(usize, usize)> {
    ANSWERS
        .iter()
        .enumerate()
        .filter_map(|(row, (query, _))| {
            let at = out.windows(query.len()).position(|w| w == *query)?;
            Some((at, row, at + query.len()))
        })
        .min()
        .map(|(_, row, end)| (row, end))
}

/// Wait until `done` holds, for at most [`BUDGET`].
fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + BUDGET;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(POLL);
    }
}

/// The office's config under `home`, seeded with this version already seen,
/// so the run has nothing of its own to save; and what it was seeded with.
fn seed_config(home: &std::path::Path) -> (std::path::PathBuf, String) {
    let config = home.join(".config/pixtuoid/config.toml");
    std::fs::create_dir_all(config.parent().expect("config dir")).expect("config dir");
    let seeded = format!("last-seen-version = \"{}\"\n", env!("CARGO_PKG_VERSION"));
    std::fs::write(&config, &seeded).expect("seed config");
    (config, seeded)
}

/// `run`, for a pty to start.
fn on_pty(run: &std::process::Command) -> CommandBuilder {
    let mut on_pty = CommandBuilder::new(run.get_program());
    on_pty.args(run.get_args());
    on_pty.env_clear();
    for (key, value) in run.get_envs() {
        if let Some(value) = value {
            on_pty.env(key, value);
        }
    }
    on_pty
}

/// What `out` writes to the terminal's normal screen: all but what stands
/// between [`ALT_SCREEN`] and [`LEFT_ALT_SCREEN`].
fn on_the_normal_screen(mut out: &[u8]) -> Vec<u8> {
    let at = |bytes: &[u8], mark: &[u8]| bytes.windows(mark.len()).position(|w| w == mark);
    let mut normal = Vec::new();
    while let Some(entered) = at(out, ALT_SCREEN) {
        normal.extend_from_slice(&out[..entered]);
        out = &out[entered..];
        out = at(out, LEFT_ALT_SCREEN).map_or(&[], |left| &out[left + LEFT_ALT_SCREEN.len()..]);
    }
    normal.extend_from_slice(out);
    normal
}

/// The office running on a pty, this test its terminal.
struct Office {
    /// What the terminal types: when, the bytes, and whether they answer a query.
    send: mpsc::Sender<(Instant, Vec<u8>, bool)>,
    master: Box<dyn portable_pty::MasterPty + Send>,
    /// After the terminal, so it drops after it: it leads its session, and on
    /// macOS such a process can't end before the terminal reads what it wrote
    /// or closes
    /// (<https://github.com/apple-oss-distributions/xnu/blob/f6217f891ac0bb64f3d375211650a4c1ff8ca1ea/bsd/kern/kern_exit.c#L2296-L2330>).
    child: Reaped,
    seen: Arc<Mutex<Seen>>,
    /// Whether the terminal reads no more: its pty closed, or it `stalled`.
    closed: Arc<AtomicBool>,
    /// Set, the terminal stops reading at its next read, its pty still open.
    stalled: Arc<AtomicBool>,
    /// Every byte the office has written.
    wrote: Arc<Mutex<Vec<u8>>>,
    /// Whether it has left the alternate screen.
    left: Arc<AtomicBool>,
    scanner: std::thread::JoinHandle<()>,
    replier: std::thread::JoinHandle<()>,
}

impl Office {
    /// Start `run` (an [`common::isolated`] `run`) on a pty whose terminal
    /// replies with `answer`, each reply `link_rtt` after its query, in order,
    /// and wait until the office is past its queries and every reply is in.
    /// Over ssh, where a `run` that names no look doesn't ask for graphics: the
    /// truecolor and sync queries are its whole startup.
    fn start(mut run: std::process::Command, link_rtt: Duration, answer: Answer) -> Self {
        run.env("TERM", "xterm-256color")
            .env("SSH_CONNECTION", "10.0.0.2 51234 10.0.0.1 22");
        let pty = NativePtySystem::default().openpty(SIZE).expect("openpty");
        let child = Reaped(
            pty.slave
                .spawn_command(on_pty(&run))
                .expect("spawn pixtuoid run"),
        );
        drop(pty.slave);

        let seen = Arc::new(Mutex::new(Seen::default()));
        let (send, sends) = mpsc::channel::<(Instant, Vec<u8>, bool)>();
        let mut writer = pty.master.take_writer().expect("pty writer");
        let replier = {
            let seen = Arc::clone(&seen);
            std::thread::spawn(move || {
                for (due, bytes, reply) in sends {
                    std::thread::sleep(due.saturating_duration_since(Instant::now()));
                    if writer
                        .write_all(&bytes)
                        .and_then(|()| writer.flush())
                        .is_err()
                    {
                        return;
                    }
                    if reply {
                        seen.lock().expect("seen").pending -= 1;
                    }
                }
            })
        };
        let mut reader = pty.master.try_clone_reader().expect("pty reader");
        let closed = Arc::new(AtomicBool::new(false));
        let stalled = Arc::new(AtomicBool::new(false));
        let wrote = Arc::new(Mutex::new(Vec::new()));
        let left = Arc::new(AtomicBool::new(false));
        let scanner = {
            let (seen, send, closed, stalled, wrote, left) = (
                Arc::clone(&seen),
                send.clone(),
                Arc::clone(&closed),
                Arc::clone(&stalled),
                Arc::clone(&wrote),
                Arc::clone(&left),
            );
            std::thread::spawn(move || {
                let (mut out, mut chunk, mut scanned) = (Vec::new(), [0u8; 4096], 0);
                // The last bytes of the read before, so a sequence a read cuts is
                // still seen.
                let mut tail = Vec::new();
                while !stalled.load(Ordering::Relaxed)
                    && let Ok(n @ 1..) = reader.read(&mut chunk)
                {
                    wrote.lock().expect("wrote").extend_from_slice(&chunk[..n]);
                    tail.extend_from_slice(&chunk[..n]);
                    let last = |seq: &ModeSequence| tail.windows(seq.len()).rposition(|w| w == seq);
                    let left_alt = last(LEFT_ALT_SCREEN).is_some();
                    let (set, reset) = (last(PASTE_SET), last(PASTE_RESET));
                    let started = {
                        let mut s = seen.lock().expect("seen");
                        s.painted |= last(FRAME).is_some();
                        if set != reset {
                            s.bracketed_paste = set > reset;
                        }
                        s.started
                    };
                    tail.drain(..tail.len().saturating_sub(size_of::<ModeSequence>()));
                    if started {
                        left.fetch_or(left_alt, Ordering::Relaxed);
                        continue;
                    }
                    out.extend_from_slice(&chunk[..n]);
                    while let Some((row, end)) = next_query(&out[scanned..]) {
                        let mut s = seen.lock().expect("seen");
                        s.asked.push(row);
                        s.pending += 1;
                        let _ = send.send((Instant::now() + link_rtt, answer(row), true));
                        scanned += end;
                    }
                    if out.windows(MOUSE_SET.len()).any(|w| w == MOUSE_SET) {
                        seen.lock().expect("seen").started = true;
                    }
                }
                closed.store(true, Ordering::Relaxed);
            })
        };

        wait_for("the office past its queries, every reply sent", || {
            let s = seen.lock().expect("seen");
            s.started && s.pending == 0
        });
        Self {
            child,
            master: pty.master,
            send,
            seen,
            closed,
            stalled,
            wrote,
            left,
            scanner,
            replier,
        }
    }

    /// Type `key` until `done` holds: one typed before the office reads input
    /// is discarded with what the startup left.
    fn type_until(&mut self, key: &[u8], what: &str, mut done: impl FnMut(&mut Self) -> bool) {
        let deadline = Instant::now() + BUDGET;
        loop {
            self.send
                .send((Instant::now(), key.to_vec(), false))
                .expect("type");
            let retype = Instant::now() + RETYPE;
            while Instant::now() < retype {
                if done(self) {
                    return;
                }
                std::thread::sleep(POLL);
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
        }
    }

    /// A terminal brackets a paste only while the office asks.
    fn paste(&self, text: &[u8]) {
        let bytes = if self.seen.lock().expect("seen").bracketed_paste {
            [PASTE_START, text, PASTE_END].concat()
        } else {
            text.to_vec()
        };
        self.send
            .send((Instant::now(), bytes, false))
            .expect("paste");
    }

    /// How the office ended, once it has.
    fn exited(&mut self) -> Option<ExitStatus> {
        self.child.0.try_wait().expect("try_wait")
    }

    /// Wait for the pty to close, and the startup queries the office asked.
    fn finish(self) -> Vec<usize> {
        let Self {
            send,
            seen,
            closed,
            scanner,
            replier,
            ..
        } = self;
        drop(send);
        wait_for("the pty to close", || closed.load(Ordering::Relaxed));
        scanner.join().expect("scanner");
        replier.join().expect("replier");
        std::mem::take(&mut seen.lock().expect("seen").asked)
    }
}

/// Start the office on a pty whose terminal replies with `answer` (see
/// [`Office::start`]); once it is past its queries and every reply is in, type
/// `q` until it quits.
fn run_office(link_rtt: Duration, answer: Answer) -> Run {
    let home = tempfile::tempdir().expect("home");
    let (config, seeded) = seed_config(home.path());
    let mut office = Office::start(common::isolated(&["run"], home.path()), link_rtt, answer);
    // Each `q` lands behind every reply, so the office dispatches any reply
    // that reached it as keys before it quits.
    let mut status = None;
    office.type_until(b"q", "the office to quit on q", |office| {
        status = office.exited();
        status.is_some()
    });
    Run {
        asked: office.finish(),
        status: status.expect("the office quit"),
        seeded,
        config: std::fs::read_to_string(&config).expect("config"),
    }
}

/// [`ANSWERS`]' reply to `row`'s query.
fn reply(row: usize) -> Vec<u8> {
    ANSWERS[row].1.to_vec()
}

/// Each `hooks.json` under `dir`: what a Claude Code connect writes before its
/// CLI registers the plugin.
fn hooks_files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).expect("a readable home").flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(hooks_files(&path));
        } else if path.file_name().is_some_and(|name| name == "hooks.json") {
            found.push(path);
        }
    }
    found
}

/// A first run's connect runs off the office's loop: while its host CLI hangs,
/// a resize still repaints, and a quit, by signal or by key, ends the office at
/// once, the CLI's job with it, and only once the killed connect has put back
/// the hooks it wrote.
#[test]
fn a_hung_connect_leaves_the_office_live_and_a_quit_takes_its_cli() {
    for by_signal in [true, false] {
        let home = tempfile::tempdir().expect("home");
        seed_config(home.path());
        // Claude Code's home, so the onboarding offers it, checked.
        std::fs::create_dir_all(home.path().join(".claude")).expect("claude home");
        let run = common::isolated(&["run"], home.path());
        let job = home.path().join("job.pid");
        let claude = home.path().join(".fake-bin/claude");
        std::fs::write(
            &claude,
            format!(
                "#!/bin/sh\nsleep 600 &\necho $! > '{}'\nwait\n",
                job.display()
            ),
        )
        .expect("a hung claude");
        let mut office = Office::start(run, Duration::ZERO, reply);
        office.type_until(b"\r", "the connect's CLI", |_| {
            std::fs::read_to_string(&job).is_ok_and(|pid| !pid.trim().is_empty())
        });
        assert!(
            !hooks_files(home.path()).is_empty(),
            "its hooks, written first"
        );

        let painted = office.wrote.lock().expect("wrote").len();
        office
            .master
            .resize(PtySize { cols: 100, ..SIZE })
            .expect("resize");
        wait_for("a repaint while the CLI hangs", || {
            office.wrote.lock().expect("wrote").len() > painted
        });

        let quit_at = Instant::now();
        let status = if by_signal {
            let pid = office.child.0.process_id().expect("its pid");
            // SAFETY: signalling the office this test spawned and still owns.
            unsafe {
                libc::kill(i32::try_from(pid).expect("a pid"), libc::SIGTERM);
            }
            let mut status = None;
            wait_for("the office to end on SIGTERM", || {
                status = office.exited();
                status.is_some()
            });
            status.expect("ended")
        } else {
            let mut status = None;
            office.type_until(b"q", "the office to quit on q", |office| {
                status = office.exited();
                status.is_some()
            });
            status.expect("ended")
        };
        assert!(quit_at.elapsed() < BUDGET);
        let left = Arc::clone(&office.left);
        // SAFETY: `strsignal` returns a static string for a valid signal.
        let sigterm = unsafe { std::ffi::CStr::from_ptr(libc::strsignal(libc::SIGTERM)) };
        let want = by_signal.then(|| sigterm.to_string_lossy().into_owned());
        assert_eq!(status.signal().map(str::to_owned), want, "{status}");
        let pid = std::fs::read_to_string(&job).expect("its pid");
        wait_for("the CLI's job to die with the office", || {
            !std::process::Command::new("kill")
                .args(["-0", pid.trim()])
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        });
        assert_eq!(
            hooks_files(home.path()),
            Vec::<std::path::PathBuf>::new(),
            "the office ended before the killed connect put its hooks back"
        );
        office.finish();
        // Its teardown ran before the end: a quit's own kill never cut it short.
        assert!(
            left.load(Ordering::Relaxed),
            "the office ended on its alternate screen"
        );
    }
}

/// A quit signal ends the office, its terminal out of raw mode, though the
/// terminal reads no more, which holds a frame's write, and would the restore's
/// at its exit (`run_tui`'s `quitting`).
#[test]
fn a_signal_ends_the_office_on_a_terminal_that_reads_no_more() {
    let home = tempfile::tempdir().expect("home");
    seed_config(home.path());
    let office = common::isolated(&["run"], home.path());
    let pid = home.path().join("office.pid");
    // Under a shell, as from a prompt: leading the session itself, it couldn't
    // end here on macOS ([`Office::child`]).
    let mut run = std::process::Command::new("/bin/sh");
    run.args(["-c", r#"sh -c 'echo $$ > "$0"; exec "$@"' "$@"; :"#, "sh"])
        .arg(&pid)
        .arg(office.get_program())
        .args(office.get_args())
        .envs((office.get_envs()).filter_map(|(key, value)| Some((key, value?))));
    let office = Office::start(run, Duration::ZERO, reply);
    office.stalled.store(true, Ordering::Relaxed);
    wait_for("the terminal to stop reading", || {
        office.closed.load(Ordering::Relaxed)
    });
    // Full, it holds the office's next write, a frame's or the restore's.
    let mut pty = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(office.master.tty_name().expect("the pty's name"))
        .expect("the office's side of the pty");
    let mut full = || matches!(pty.write(&[0; 4096]), Err(e) if e.kind() == ErrorKind::WouldBlock);
    // Twice: Linux makes room behind the write, as it moves the bytes to the
    // reader's side
    // (<https://github.com/torvalds/linux/blob/v6.17/drivers/tty/tty_buffer.c#L462-L505>).
    wait_for("the terminal to fill up", || {
        full() && {
            std::thread::sleep(POLL);
            full()
        }
    });

    let out_of_raw = || {
        let both = libc::ICANON | libc::ECHO;
        let modes = office.master.get_termios().expect("the pty's modes");
        modes.local_flags.bits() & both == both
    };
    assert!(!out_of_raw(), "premise: the office has its terminal raw");

    let pid = std::fs::read_to_string(&pid).expect("its pid");
    let pid = pid.trim().parse().expect("a pid");
    // SAFETY: signals the office this test spawned, which its shell reaps.
    let signal = |sig| unsafe { libc::kill(pid, sig) };
    signal(libc::SIGTERM);
    wait_for("the office to end on SIGTERM", || signal(0) != 0);
    assert!(out_of_raw(), "the shell's terminal is left raw");
}

/// A terminal across a slow link answers the startup queries late, yet within
/// the budget each query waits: none of their bytes reaches the office as a
/// key, so the office stays muted and its config untouched.
#[test]
fn a_slow_terminals_startup_replies_never_reach_the_office_as_keys() {
    assert!(
        LINK_RTT < pixtuoid::dev::QUERY_TIMEOUT,
        "the query budget no longer covers the link this test models"
    );
    let run = run_office(LINK_RTT, reply);
    assert_eq!(
        run.config, run.seeded,
        "a late reply reached the office as keys"
    );
    assert!(run.status.success(), "{:?}", run.status);
    assert_eq!(
        run.asked,
        [DECRQSS, DA1, DECRQM, DA1],
        "the truecolor then the sync query, each ending on DA1"
    );
}

/// Bytes queued behind the last probe's DA1, which it never reads, are
/// discarded before the office reads its first key.
#[test]
fn bytes_queued_behind_the_last_reply_never_reach_the_office_as_keys() {
    let run = run_office(LINK_RTT, |row| {
        let mut reply = ANSWERS[row].1.to_vec();
        if row == DECRQM {
            reply.extend_from_slice(ANSWERS[DA1].1);
            // The probe stops at the read that brings DA1 in, a chunk at most:
            // past it, wherever the chunk cuts them, a whole stale reply stays.
            let stale = ANSWERS[DECRQSS].1;
            let mut tail = Vec::new();
            while tail.len() < pixtuoid::dev::TTY_READ_CHUNK + 2 * stale.len() {
                tail.extend_from_slice(stale);
            }
            reply.extend(tail);
        }
        reply
    });
    assert_eq!(
        run.config, run.seeded,
        "a stale reply reached the office as keys"
    );
    assert!(run.status.success(), "{:?}", run.status);
}

/// A link slower than one budget but within two: the truecolor probe gives up,
/// and its late reply, DA1 included, ends the sync probe's read rather than
/// reaching the office as keys; the sync probe's own late reply (CSI only)
/// lands after the flush, where crossterm keeps it as an internal event.
#[test]
fn a_reply_that_outlives_its_probe_is_read_by_the_next_one() {
    let run = run_office(pixtuoid::dev::QUERY_TIMEOUT * 3 / 2, reply);
    assert_eq!(
        run.config, run.seeded,
        "a reply that outlived its probe reached the office as keys"
    );
    assert!(run.status.success(), "{:?}", run.status);
    assert_eq!(
        run.asked,
        [DECRQSS, DA1, DECRQM, DA1],
        "the sync query, asked after the truecolor one went unanswered"
    );
}

#[test]
fn a_paste_never_reaches_the_office_as_keys() {
    let home = tempfile::tempdir().expect("home");
    let (config, seeded) = seed_config(home.path());
    let run = common::isolated(&["run"], home.path());
    let mut office = Office::start(run, Duration::ZERO, reply);
    // Past the discard of what the startup left, so the paste is read.
    wait_for("a frame", || office.seen.lock().expect("seen").painted);

    office.paste(b"quit\r");
    // Volume down: a key that unmutes would open the machine's sound device.
    office
        .send
        .send((Instant::now(), b"-".to_vec(), false))
        .expect("type");
    wait_for("the volume typed after the paste to be saved", || {
        assert!(
            office.exited().is_none(),
            "a pasted `q` reached the office as a key"
        );
        std::fs::read_to_string(&config).expect("config") != seeded
    });

    office.type_until(b"q", "the office to quit on q", |office| {
        office.exited().is_some()
    });
    let seen = Arc::clone(&office.seen);
    office.finish();
    assert!(
        !seen.lock().expect("seen").bracketed_paste,
        "the office left bracketed paste set"
    );
}

/// On the focus tmux reports, the office sends every picture again, though
/// paused it changes none (`run_tui`'s `Event::FocusGained` says why). Outside
/// tmux it asks for no such report.
#[test]
fn a_focus_regained_inside_tmux_sends_every_picture_again() {
    for tmux in [true, false] {
        let home = tempfile::tempdir().expect("home");
        seed_config(home.path());
        let mut run = common::isolated(&["run", "--look", "cutaway"], home.path());
        if tmux {
            run.env("TMUX", "/nowhere,1,0");
        }
        let mut office = Office::start(run, Duration::ZERO, reply);
        // Whole, it has sent every picture, and what is typed is past the discard
        // of what the startup left.
        wait_for("a whole frame", || {
            let wrote = office.wrote.lock().expect("wrote");
            wrote.windows(FRAME_END.len()).any(|w| w == FRAME_END)
        });
        let pictures = |wrote: &[u8]| -> BTreeSet<String> {
            let wrote = String::from_utf8_lossy(wrote);
            let placed = wrote.split("a=T,U=1,i=").skip(1);
            placed
                .filter_map(|rest| Some(rest.split_once(',')?.0.to_string()))
                .collect()
        };
        let (every, before) = {
            let wrote = office.wrote.lock().expect("wrote");
            (pictures(&wrote), wrote.len())
        };
        assert!(
            !every.is_empty(),
            "premise: it draws through kitty's images"
        );
        if tmux {
            // Paused by the time the focus is read, so no picture comes of a
            // change.
            let typed = [b"p", FOCUS_IN].concat();
            (office.send)
                .send((Instant::now(), typed, false))
                .expect("type");
            wait_for("every picture again", || {
                pictures(&office.wrote.lock().expect("wrote")[before..]).is_superset(&every)
            });
        }

        office.type_until(b"q", "the office to quit on q", |office| {
            office.exited().is_some()
        });
        let wrote = Arc::clone(&office.wrote);
        office.finish();
        let wrote = wrote.lock().expect("wrote");
        let last = |seq: &ModeSequence| wrote.windows(seq.len()).rposition(|w| w == seq);
        assert_eq!(last(FOCUS_SET).is_some(), tmux, "in tmux: {tmux}");
        assert!(last(FOCUS_SET) < last(FOCUS_RESET), "in tmux: {tmux}");
    }
}

/// The office reads its keys from its terminal when its stdin is something
/// else, and when it is the terminal by the name macOS's kqueue can't watch.
#[test]
fn a_redirected_stdin_leaves_the_office_its_keys() {
    for stdin in ["/dev/null", "/dev/tty"] {
        let home = tempfile::tempdir().expect("home");
        seed_config(home.path());
        let run = common::isolated(&["run"], home.path());
        let mut shell = std::process::Command::new("/bin/sh");
        shell
            .args(["-c", &format!("exec \"$0\" \"$@\" < {stdin}")])
            .arg(run.get_program())
            .args(run.get_args());
        shell.envs(
            run.get_envs()
                .filter_map(|(key, value)| Some((key, value?))),
        );
        let mut office = Office::start(shell, Duration::ZERO, reply);
        let mut status = None;
        office.type_until(b"q", "the office to quit on q", |office| {
            status = office.exited();
            status.is_some()
        });
        office.finish();
        let status = status.expect("the office quit");
        assert!(status.success(), "stdin from {stdin}: {status:?}");
    }
}

/// Apple's Terminal prints the text of a question it doesn't parse
/// (<https://garrett.damore.org/2025/12/macos-terminal-still-missing-mark-apple.html>).
/// This terminal answers nothing, so each question runs out its budget.
#[test]
fn a_question_the_terminal_prints_never_stays_on_the_normal_screen() {
    let out = doctor_on_a_terminal(&["doctor"], SIZE, "", silence);
    let normal = on_the_normal_screen(&out);
    for question in [ANSWERS[DECRQSS].0, b"\x1b_Ga=q,"] {
        let asked = question.escape_ascii();
        let holds = |bytes: &[u8]| bytes.windows(question.len()).any(|w| w == question);
        assert!(holds(&out), "doctor never asked {asked}");
        assert!(!holds(&normal), "asked on the user's own screen: {asked}");
    }
    let normal = String::from_utf8_lossy(&normal);
    assert!(
        normal.contains("focus-jump"),
        "the report stayed on the alternate screen: {normal}"
    );
}

/// `--protocol` draws on a terminal that answers nothing, its cell read from
/// the window's size, and over a config that names the classic.
#[test]
fn a_named_protocol_draws_on_a_terminal_that_answers_nothing() {
    let size = PtySize {
        pixel_width: SIZE.cols * 10,
        pixel_height: SIZE.rows * 20,
        ..SIZE
    };
    let args = ["doctor", "--protocol", "kitty"];
    let out = doctor_on_a_terminal(&args, size, CLASSIC, silence);
    let report = String::from_utf8_lossy(&out);
    assert!(
        report.contains("graphics: kitty (forced by --protocol) on a 10x20 cell"),
        "{report}"
    );
    assert!(!report.contains("`run` paints classic"), "{report}");
}

/// Over a config that names the classic, `doctor` answers for a bare `run`, and
/// with a `--look` for a `run` with that.
#[test]
fn doctor_answers_for_a_run_with_its_own_look() {
    for (args, paints_classic) in [
        (&["doctor"][..], true),
        (&["doctor", "--look", "cutaway"], false),
    ] {
        let out = doctor_on_a_terminal(args, SIZE, CLASSIC, reply);
        let report = String::from_utf8_lossy(&out);
        assert!(report.contains("graphics: kitty"), "{args:?}: {report}");
        assert_eq!(
            report.contains("`run` paints classic"),
            paints_classic,
            "{args:?}: {report}"
        );
    }
}

/// A config that names the classic.
const CLASSIC: &str = "look = \"classic\"\n";

/// The [`Answer`] of a terminal that answers nothing.
fn silence(_: usize) -> Vec<u8> {
    Vec::new()
}

/// What `args`' doctor, reading `config`, writes to a `size`d terminal that
/// replies with `answer`.
fn doctor_on_a_terminal(args: &[&str], size: PtySize, config: &str, answer: Answer) -> Vec<u8> {
    let home = tempfile::tempdir().expect("home");
    let (path, _) = seed_config(home.path());
    std::fs::write(path, config).expect("config");
    let mut doctor = common::isolated(args, home.path());
    doctor.env("TERM", "xterm-256color");
    let pty = NativePtySystem::default().openpty(size).expect("openpty");
    let mut reader = pty.master.try_clone_reader().expect("pty reader");
    let mut writer = pty.master.take_writer().expect("pty writer");
    let (sent, received) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut out, mut chunk, mut scanned) = (Vec::new(), [0u8; 4096], 0);
        // A pty whose last writer left may end in an error, `out` kept.
        while let Ok(n @ 1..) = reader.read(&mut chunk) {
            out.extend_from_slice(&chunk[..n]);
            while let Some((row, end)) = next_query(&out[scanned..]) {
                let _ = writer.write_all(&answer(row)).and_then(|()| writer.flush());
                scanned += end;
            }
        }
        let _ = sent.send(out);
    });
    let _doctor = Reaped(
        pty.slave
            .spawn_command(on_pty(&doctor))
            .expect("spawn pixtuoid doctor"),
    );
    drop(pty.slave);

    received.recv_timeout(BUDGET).expect("doctor's output")
}
