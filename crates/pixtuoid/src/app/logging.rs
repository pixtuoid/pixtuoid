//! Logging bootstrap: installs the tracing subscriber over the sink
//! [`crate::run_log`] opens.

use std::fmt::Write as _;
use std::io::Write;
use std::path::Path;

use crate::cli::LogLevel;
use crate::doctor::DriftSeen;
use crate::run_log::LogLocation;
use std::time::SystemTime;
use tracing_appender::non_blocking::{NonBlocking, WorkerGuard};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::Layer;

const FILE_FLOOR: LogLevel = LogLevel::Warn;
const VERBOSE: [LogLevel; 2] = [LogLevel::Debug, LogLevel::Trace];

/// Install the global tracing subscriber, and return what its drift layer
/// sees and the guard that flushes its sink. A `file_log` run (the TUI, and `floating`, a long-running GUI whose
/// launching terminal would just collect noise) logs to a file — the alternate
/// screen owns the terminal, so the log file is the only place a runtime error
/// can surface — at [`FILE_FLOOR`] and above. A stricter --log-level records
/// less; a [`VERBOSE`] one, or a $PIXTUOID_LOG file, records at --log-level; a
/// set $RUST_LOG that parses replaces the level in every case, and one that
/// doesn't is ignored. Every other mode goes to stderr.
pub(crate) fn init(file_log: bool, log_level: LogLevel) -> (DriftSeen, Option<LogFlush>) {
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let rust_log = pixtuoid_core::platform::text_env("RUST_LOG");
    let log_at = LogLocation::from_env();
    let explicit_log_file = matches!(log_at, LogLocation::File(_));
    let drift = DriftSeen::default();
    let registry = tracing_subscriber::registry().with(drift.layer());

    if file_log {
        let filter = filter_at(
            rust_log.as_deref(),
            file_level(log_level, explicit_log_file),
        );
        match log_at.open_sink(SystemTime::now()) {
            Ok(f) => {
                let (sink, flush) = queued(f);
                registry
                    .with(
                        fmt_layer()
                            .with_ansi(false)
                            .with_writer(sink)
                            .with_filter(filter),
                    )
                    .init();
                (drift, Some(flush))
            }
            Err((path, e)) => {
                // The footer's "see log" advice would point at nothing — say so on
                // the pre-altscreen stderr channel rather than degrading silently.
                let _ = writeln!(std::io::stderr(), "{}", log_open_failure(&path, &e));
                registry.init();
                (drift, None)
            }
        }
    } else {
        let (sink, flush) = queued(std::io::stderr());
        registry
            .with(
                fmt_layer()
                    .with_ansi(crate::term::stderr_color())
                    .with_writer(sink)
                    .with_filter(filter_at(rust_log.as_deref(), log_level)),
            )
            .init();
        (drift, Some(flush))
    }
}

/// The level a `file_log` run's file records at where `$RUST_LOG` sets none.
fn file_level(log_level: LogLevel, explicit_log_file: bool) -> LogLevel {
    if VERBOSE.contains(&log_level) || explicit_log_file {
        log_level
    } else {
        log_level.min(FILE_FLOOR)
    }
}

/// `$RUST_LOG`'s directives, or `level` where it sets none or doesn't parse.
fn filter_at(rust_log: Option<&str>, level: LogLevel) -> EnvFilter {
    EnvFilter::try_new(filter_directives(rust_log, level.as_str()))
        .unwrap_or_else(|_| EnvFilter::new(level.as_str()))
}

/// `writer` behind a queue only its worker thread writes from, so a stalled
/// reader or a hung disk parks that thread, never a `tracing` caller (the
/// reducer's task, a painter's loop, a quit's own `shutting down`). A line that
/// finds the queue full is dropped: the queue's lossy default.
fn queued(writer: impl Write + Send + 'static) -> (NonBlocking, LogFlush) {
    let (sink, guard) = tracing_appender::non_blocking(writer);
    (sink, LogFlush(Some(guard)))
}

/// The queue's guard, whose drop flushes what is queued, so it outlives every
/// runtime. Its own drop runs [within](crate::within)
/// [`EXIT_WAIT`](crate::EXIT_WAIT): with the queue full it `println!`s
/// (tracing-appender 0.2.5, `src/non_blocking.rs:296`), which waits for good
/// on a stalled stdout, and a quit must still end.
pub(crate) struct LogFlush(Option<WorkerGuard>);

impl Drop for LogFlush {
    fn drop(&mut self) {
        if let Some(guard) = self.0.take() {
            crate::within("log-flush", crate::EXIT_WAIT, move || drop(guard));
        }
    }
}

/// The formatting layer, its field values escaped by [`EscapedFields`] and its
/// internal-error report off: on a failed write that report is an
/// `eprintln!`, which panics when stderr is the pipe that failed, and lands on
/// the TUI's alternate screen when the log file is.
pub(crate) fn fmt_layer<S>() -> tracing_subscriber::fmt::Layer<S, EscapedFields>
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    tracing_subscriber::fmt::layer()
        .fmt_fields(EscapedFields)
        .log_internal_errors(false)
}

/// The default field layout with every value's [terminal-unsafe] characters
/// escaped as `char::escape_debug` writes them, so a `%` field is as safe as a
/// `?` one: the default escapes only the message, and of it only some controls
/// (<https://github.com/tokio-rs/tracing/blob/tracing-subscriber-0.3.23/tracing-subscriber/src/fmt/format/escape.rs#L24-L41>).
/// It works on each value, not
/// on the written line, where the formatter's own SGR would look injected.
///
/// [terminal-unsafe]: pixtuoid_core::source::decoder::is_terminal_unsafe
pub(crate) struct EscapedFields;

impl<'w> tracing_subscriber::fmt::FormatFields<'w> for EscapedFields {
    fn format_fields<R: tracing_subscriber::field::RecordFields>(
        &self,
        writer: tracing_subscriber::fmt::format::Writer<'w>,
        fields: R,
    ) -> std::fmt::Result {
        use tracing_subscriber::field::VisitOutput;
        let mut visitor = Escaping(tracing_subscriber::fmt::format::DefaultVisitor::new(
            writer, true,
        ));
        fields.record(&mut visitor);
        visitor.0.finish()
    }
}

/// Hands the default visitor each value escaped. The `record_*` it does not
/// override fall to `record_debug`.
struct Escaping<'w>(tracing_subscriber::fmt::format::DefaultVisitor<'w>);

impl tracing::field::Visit for Escaping<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.record_debug(field, &Escaped(value));
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        // The default writes a message `str` as its Display, any other as its
        // Debug, which escapes these already.
        if field.name() == "message" {
            self.0
                .record_debug(field, &Escaped(&format_args!("{value}")));
        } else {
            self.0.record_str(field, value);
        }
    }

    fn record_error(
        &mut self,
        field: &tracing::field::Field,
        value: &(dyn std::error::Error + 'static),
    ) {
        self.0.record_error(field, &EscapedChain::of(value));
    }
}

/// An error chain with each link's Display escaped, for the default visitor to
/// list as it lists any chain: its own escaping misses bidi and `\n`.
#[derive(Debug)]
struct EscapedChain(String, Option<Box<EscapedChain>>);

impl EscapedChain {
    fn of(e: &(dyn std::error::Error + 'static)) -> Self {
        Self(
            format!("{:?}", Escaped(&format_args!("{e}"))),
            e.source().map(|s| Box::new(Self::of(s))),
        )
    }
}

impl std::fmt::Display for EscapedChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for EscapedChain {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.1.as_deref().map(|e| e as _)
    }
}

/// A value whose Debug writes through [`EscapingWriter`].
struct Escaped<'a>(&'a dyn std::fmt::Debug);

impl std::fmt::Debug for Escaped<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(EscapingWriter(f), "{:?}", self.0)
    }
}

struct EscapingWriter<'a, 'b>(&'a mut std::fmt::Formatter<'b>);

impl std::fmt::Write for EscapingWriter<'_, '_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let mut clean = 0;
        for (at, c) in s.char_indices() {
            if pixtuoid_core::source::decoder::is_terminal_unsafe(c) {
                self.0.write_str(&s[clean..at])?;
                write!(self.0, "{}", c.escape_debug())?;
                clean = at + c.len_utf8();
            }
        }
        self.0.write_str(&s[clean..])
    }
}

/// The tracing directive string to build the `EnvFilter` from: a NON-EMPTY
/// `RUST_LOG` wins, otherwise the requested `log_level`. An empty `RUST_LOG` is
/// treated as unset — left as-is it parses to zero directives (everything OFF) and
/// silently defeats logging.
fn filter_directives<'a>(rust_log: Option<&'a str>, log_level: &'a str) -> &'a str {
    match rust_log {
        Some(v) if !v.is_empty() => v,
        _ => log_level,
    }
}

/// The path is [`LogLocation::from_env`]'s, which env decides, so it is stripped
/// before it reaches the terminal.
fn log_open_failure(path: &Path, e: &std::io::Error) -> String {
    format!(
        "⚠ pixtuoid: cannot open log file {} ({e}) — runtime warnings will not be recorded",
        crate::display_path(path)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_logs_at_its_floor_or_a_stricter_level_unless_verbose_or_named() {
        assert_eq!(file_level(LogLevel::Info, false), FILE_FLOOR);
        assert_eq!(file_level(LogLevel::Error, false), LogLevel::Error);
        for verbose in VERBOSE {
            assert_eq!(file_level(verbose, false), verbose);
        }
        assert_eq!(file_level(LogLevel::Info, true), LogLevel::Info);
    }

    #[test]
    fn a_rust_log_that_does_not_parse_leaves_the_level_its_run_asked() {
        assert_eq!(
            filter_at(Some("pixtuoid=verbose"), LogLevel::Error).to_string(),
            "error"
        );
        assert_eq!(
            filter_at(Some("pixtuoid=debug"), LogLevel::Error).to_string(),
            "pixtuoid=debug"
        );
    }

    /// docs/CONFIGURATION.md states the file's floor, and the levels that
    /// raise it, as text no build reaches.
    #[test]
    fn the_docs_state_the_log_files_levels() {
        let doc = crate::test_io::repo_prose("docs/CONFIGURATION.md");
        let [verbose, more] = VERBOSE.map(LogLevel::as_str);
        for says in [
            format!("| Level | `{}` and above.", FILE_FLOOR.as_str()),
            format!("With `--log-level {verbose}` or `{more}`, or a `$PIXTUOID_LOG` file,"),
        ] {
            assert!(
                doc.contains(&says),
                "CONFIGURATION.md no longer says {says:?}"
            );
        }
    }

    #[test]
    fn the_log_open_failure_notice_strips_the_path() {
        let notice = log_open_failure(
            Path::new("/tmp/\u{1b}]0;pwned\u{7}\u{202e}.log"),
            &std::io::ErrorKind::PermissionDenied.into(),
        );
        assert_eq!(crate::strip_control_chars(&notice), notice);
        assert!(notice.contains("/tmp/]0;pwned.log"), "{notice:?}");
    }

    /// Every character a field value is escaped of.
    fn terminal_unsafe() -> String {
        ('\0'..='\u{2069}')
            .filter(|c| pixtuoid_core::source::decoder::is_terminal_unsafe(*c))
            .collect()
    }

    /// An error and its source, which the default formatter lists.
    #[derive(Debug)]
    struct Caused(String, std::io::Error);

    impl std::fmt::Display for Caused {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for Caused {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.1)
        }
    }

    /// Whatever carries a value (a `%` or `?` field, a bare `str`, the message
    /// as arguments or a `str`, a span's field, an error or its cause), it
    /// reaches the log escaped, not dropped.
    #[test]
    fn every_field_value_is_escaped_whatever_carries_it() {
        let hostile = terminal_unsafe();
        let escaped: String = hostile.chars().flat_map(char::escape_debug).collect();
        let error = Caused(hostile.clone(), std::io::Error::other(hostile.clone()));
        let cause = Caused("outer".to_owned(), std::io::Error::other(hostile.clone()));
        let out = crate::test_capture::capture(|| {
            let span = tracing::warn_span!("span", field = %hostile);
            let _in = span.enter();
            tracing::warn!(
                display = %hostile,
                debug = ?hostile,
                bare = hostile.as_str(),
                "message {hostile}"
            );
            tracing::warn!(
                error = &error as &(dyn std::error::Error + 'static),
                "error"
            );
            tracing::warn!(
                error = &cause as &(dyn std::error::Error + 'static),
                "cause"
            );
            tracing::warn!(message = hostile.as_str());
        });
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 4, "a value broke its line: {out:?}");
        for line in lines {
            assert!(
                !line
                    .chars()
                    .any(pixtuoid_core::source::decoder::is_terminal_unsafe),
                "{line:?}"
            );
        }
        for carrier in [
            format!("span{{field={escaped}}}"),
            format!("message {escaped} display={escaped} debug="),
            format!("error={escaped} error.sources=[{escaped}]"),
            format!("error=outer error.sources=[{escaped}]"),
            format!(": {escaped}\n"),
        ] {
            assert!(out.contains(&carrier), "{carrier:?} not in {out:?}");
        }
    }

    /// Clean text formats byte for byte as the default formatter writes it, so
    /// `doctor` parses the breadcrumbs it always parsed.
    #[test]
    fn clean_fields_format_as_the_default_does() {
        use crate::test_capture::capture_with;
        let caused = Caused("outer".to_owned(), std::io::Error::other("inner"));
        let emit = || {
            let span = tracing::info_span!("span", id = 7, name = %"a \"quoted\" \\ name");
            let _in = span.enter();
            tracing::warn!(
                display = %"\"quotes\", \\ and ünïcode 日本",
                debug = ?"x\"y",
                bare = "plain",
                n = -3,
                ok = true,
                ratio = 1.5,
                "message {} ünïcode",
                42
            );
            tracing::warn!(
                error = &caused as &(dyn std::error::Error + 'static),
                "error"
            );
            tracing::warn!(message = "a message `str`");
            pixtuoid_core::source::drift::unknown_event("codex", "MysteryHook");
        };
        for ansi in [false, true] {
            assert_eq!(
                capture_with(fmt_layer().with_ansi(ansi).without_time(), emit),
                capture_with(
                    tracing_subscriber::fmt::layer()
                        .with_ansi(ansi)
                        .without_time(),
                    emit
                ),
                "ansi={ansi}"
            );
        }
    }

    /// A sink whose reader stopped: it takes one line, says so, and never
    /// returns.
    struct Stalled(std::sync::mpsc::Sender<()>);

    impl Write for Stalled {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.send(());
            loop {
                std::thread::park();
            }
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Stdout swapped for a pipe that is full and that nobody reads, until
    /// this drops: stdout comes back, then the reader goes, so a write still
    /// waiting fails and lets go of std's stdout lock.
    #[cfg(unix)]
    struct StalledStdout {
        saved: std::os::fd::OwnedFd,
        reader: Option<std::io::PipeReader>,
    }

    #[cfg(unix)]
    impl StalledStdout {
        fn install() -> Self {
            use std::os::fd::{AsRawFd as _, FromRawFd as _};
            let (reader, writer) = pixtuoid_core::harness::host::full_pipe().expect("a full pipe");
            // SAFETY: dup and dup2 of fds this process holds open.
            unsafe {
                let saved = std::os::fd::OwnedFd::from_raw_fd(libc::dup(libc::STDOUT_FILENO));
                libc::dup2(writer.as_raw_fd(), libc::STDOUT_FILENO);
                Self {
                    saved,
                    reader: Some(reader),
                }
            }
        }
    }

    #[cfg(unix)]
    impl Drop for StalledStdout {
        fn drop(&mut self) {
            use std::os::fd::AsRawFd as _;
            // SAFETY: dup2 of the stdout this process saved.
            unsafe {
                libc::dup2(self.saved.as_raw_fd(), libc::STDOUT_FILENO);
            }
            drop(self.reader.take());
        }
    }

    /// Past a stalled sink's first line, a logger fills the queue and goes on:
    /// it never waits on the sink, and each line past the queue is lost, by
    /// design. A quit with the queue full still ends, though the guard's own
    /// drop then writes to a stdout stalled as well.
    #[test]
    fn a_stalled_sink_parks_only_its_worker_and_drops_past_its_queue() {
        use tracing_appender::non_blocking::DEFAULT_BUFFERED_LINES_LIMIT;
        use tracing_subscriber::layer::SubscriberExt;
        const OVER: usize = 3;
        // Far past the flood's own time on a loaded machine, and the guard's
        // own bound; a logger or a quit that waits on a stalled pipe never ends.
        const BOUND: std::time::Duration = std::time::Duration::from_secs(60);
        let (took, taken) = std::sync::mpsc::channel();
        let (sink, flush) = queued(Stalled(took));
        let dropped = sink.error_counter();
        let subscriber = tracing_subscriber::registry().with(fmt_layer().with_writer(sink));
        let (done, logged) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            tracing::subscriber::with_default(subscriber, || {
                tracing::warn!("the line the sink takes");
                taken.recv().expect("the worker hands the sink its line");
                for _ in 0..DEFAULT_BUFFERED_LINES_LIMIT + OVER {
                    tracing::warn!("queued, or dropped once the queue is full");
                }
            });
            let _ = done.send(());
        });
        logged
            .recv_timeout(BOUND)
            .expect("a logger waited on a stalled sink");
        assert_eq!(dropped.dropped_lines(), OVER);

        #[cfg(unix)]
        let stalled = StalledStdout::install();
        let (ended, quit) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(flush);
            let _ = ended.send(());
        });
        let ended = quit.recv_timeout(BOUND);
        #[cfg(unix)]
        drop(stalled);
        ended.expect("a quit waited on the full queue's guard");
    }

    #[test]
    fn empty_rust_log_falls_back_to_requested_level() {
        assert_eq!(filter_directives(Some(""), "debug"), "debug");
        assert_eq!(filter_directives(None, "debug"), "debug");
        assert_eq!(filter_directives(Some("trace"), "warn"), "trace");
        assert_eq!(
            filter_directives(Some("info,pixtuoid=debug"), "warn"),
            "info,pixtuoid=debug"
        );
    }
}
