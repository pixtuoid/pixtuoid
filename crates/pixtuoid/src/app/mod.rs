//! The program behind `main`: parse the command line, set up the terminal,
//! logging and crash hook, and dispatch the subcommand. The binary is only
//! `main.rs`'s call into [`run`] and its error report
//! (<https://doc.rust-lang.org/1.100.0/book/ch12-03-improving-error-handling-and-modularity.html#separation-of-concerns-for-binary-projects>).

mod crash;
pub(crate) mod logging;
mod sources_cli;

use std::io::Write;

use crate::cli::{Cli, Cmd, JsonArgs, SourceArgs, SourceIdArgs, SourcesAction};
use crate::{config, doctor, floating, install, runtime, sources};
use anyhow::Result;
use clap::Parser;

/// Run the command line's subcommand.
///
/// # Errors
///
/// The subcommand's failure, which `main` reports through
/// [`crate::report_fatal`].
pub fn run() -> Result<()> {
    // Asking is what turns a classic console's color codes on
    // (https://github.com/crossterm-rs/crossterm/blob/0.29/src/ansi_support.rs#L33-L46),
    // stderr's log lines included.
    #[cfg(windows)]
    let _ = crossterm::ansi_support::supports_ansi();
    crash::install_crash_hook();
    let (log_level, cmd) = Cli::parse().cmd_or_default();

    // Only the terminal `run` TUI needs the terminal's color: `floating` paints
    // real RGB through its GPU surface, and every other command is plain text.
    let is_run_tui = matches!(
        &cmd,
        Cmd::Run {
            headless: false,
            ..
        }
    );

    // The office has no legible monochrome fallback, so refuse the canvas with an
    // explanation rather than render block-soup. Runs before the truecolor
    // probe, so a dumb terminal never gets DECRQSS.
    if is_run_tui {
        use crate::term::ColorPreflight;
        match crate::term::ColorEnv::read().preflight {
            ColorPreflight::Proceed => {}
            ColorPreflight::RefuseNoColor => anyhow::bail!(
                "$NO_COLOR is set, so color output is disabled — the pixel-art office \
                 is 24-bit color with no legible monochrome mode and would render as \
                 unreadable blocks. Unset NO_COLOR to run it, or use `pixtuoid run \
                 --headless` for a text summary."
            ),
            ColorPreflight::RefuseDumbTerm => anyhow::bail!(
                "$TERM=dumb — this terminal can't render the pixel-art office (no cursor \
                 addressing or color). Use a graphical terminal (Windows Terminal, \
                 iTerm2, Ghostty, Alacritty, kitty, WezTerm), or `pixtuoid run \
                 --headless` for a text summary."
            ),
        }
        // The office would be drawn into the file or pipe, over a blank terminal.
        if !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
            anyhow::bail!(
                "stdout is not a terminal, so there is nowhere to draw the office. Run \
                 pixtuoid in a terminal (over ssh, `ssh -t`), or use `pixtuoid run \
                 --headless` for a text summary."
            );
        }
    }

    // Rather than guess truecolor from a $TERM allowlist, ASK the terminal
    // (DECRQSS) when $COLORTERM hasn't declared it, and only WARN — never gate on
    // Unix (Windows hard-gates VT separately in `tui::mod`).
    // `NO_WARN_ENV` is the escape hatch for a terminal we can't
    // auto-detect. The query runs only inside `warn_zone`, so a healthy truecolor
    // session pays nothing.
    if crate::term::warn_zone(
        is_run_tui,
        std::io::IsTerminal::is_terminal(&std::io::stderr()),
        pixtuoid_core::platform::text_env("COLORTERM").as_deref(),
        pixtuoid_core::platform::text_env(crate::term::NO_WARN_ENV).as_deref(),
    ) && crate::term::query_truecolor().warrants_warning()
    {
        let _ = writeln!(
            std::io::stderr(),
            "⚠ pixtuoid: your terminal didn't confirm truecolor support — the \
             pixel-art office renders in 24-bit color and may look wrong. Use a \
             truecolor terminal (Windows Terminal, iTerm2, Ghostty, Alacritty, kitty, \
             WezTerm), run `pixtuoid doctor` to check, or set {}=1 to silence.",
            crate::term::NO_WARN_ENV
        );
    }
    let file_log = is_run_tui || matches!(&cmd, Cmd::Floating { .. });
    let (drift, log_flush) = logging::init(file_log, log_level);
    let ran = dispatch(cmd, drift);
    // The log file's copy of `main`'s stderr report, which no one reads once a
    // detached `floating`'s launcher lets go; a stderr log would show it twice.
    if file_log && let Err(e) = &ran {
        tracing::error!(error = ?e, "pixtuoid exited with an error");
    }
    // A quit by key, or an error, can leave a panel job running on its own
    // thread, whose CLI nothing holds to its limit once this process is gone.
    crate::install::io::kill_running();
    // A killed CLI's change still restores what it wrote, and queued saves are written.
    crate::within(
        "off-loop-threads-end",
        crate::EXIT_WAIT,
        crate::panels::join_off_loop_threads,
    );
    // Before the re-raise, which ends the process with the queue unwritten.
    drop(log_flush);
    // After every Drop the run held: the unwind is done, so the signal can now
    // end the process the way it would have.
    if let Some(signal) = ran? {
        signal.reraise();
    }
    Ok(())
}

/// Run `cmd`: apart from [`run`] so every failure in it, a `?` included,
/// reaches [`run`]'s log. The quit signal that ended a `run` (the TUI or
/// headless), `floating` or `serve` command is [`run`]'s to re-raise.
fn dispatch(cmd: Cmd, drift: doctor::DriftSeen) -> Result<Option<runtime::QuitSignal>> {
    let quit = match cmd {
        Cmd::Run {
            source,
            max_desks: cli_max_desks,
            headless,
            look,
            paint,
        } => {
            let rc = build_run_config(paint, source, cli_max_desks, headless, look, drift)?;
            runtime::run(rc)?
        }
        Cmd::Floating {
            source,
            paint,
            notify_ready,
        } => {
            // No desk cap: floating seeds its capacity from the window.
            let rc = build_run_config(
                paint,
                source,
                None,
                false,
                crate::cli::LookArgs::default(),
                drift,
            )?;
            floating::run(rc, notify_ready)?
        }
        #[cfg(feature = "serve")]
        Cmd::Serve { source, port } => {
            // Headless's boot: no painter.
            let rc = build_run_config(
                crate::cli::PaintArgs::default(),
                source,
                None,
                true,
                crate::cli::LookArgs::default(),
                drift,
            )?;
            Some(crate::serve::run(rc, port)?)
        }
        #[cfg(feature = "serve")]
        Cmd::Pair {
            host,
            port,
            list,
            forget,
            reset,
        } => {
            use crate::serve::Pairing;
            // Clap's `instead` group lets one at most through.
            crate::serve::pair(match (list, forget, reset) {
                (true, _, _) => Pairing::List,
                (_, Some(id), _) => Pairing::Forget(id),
                (_, _, true) => Pairing::Reset,
                _ => Pairing::Link { host, port },
            })?;
            None
        }
        // homebrew-core contract: it exits 0 whatever it reports, and the
        // formula's `test do` reads its output only on that exit.
        Cmd::Doctor { look, protocol } => {
            let report = doctor::run(
                &crate::run_log::LogLocation::from_env(),
                crate::graphics::LookChoice::new(look, protocol),
            )?;
            write!(crate::cli_stdout(), "{report}")?;
            None
        }
        Cmd::Sources {
            action: None,
            output: JsonArgs { json },
        } => {
            sources_cli::run_sources_list(json)?;
            None
        }
        Cmd::Sources {
            action:
                Some(SourcesAction::Set {
                    sources: SourceIdArgs { ids },
                }),
            output: JsonArgs { json },
        } => {
            sources_cli::run_sources_set(&ids, json)?;
            None
        }
        Cmd::Connect {
            sources: SourceIdArgs { ids },
            output: JsonArgs { json },
        } => {
            sources_cli::run_change(&ids, json, sources::connect)?;
            None
        }
        Cmd::Disconnect {
            sources: SourceIdArgs { ids },
            output: JsonArgs { json },
        } => {
            sources_cli::run_change(&ids, json, sources::disconnect)?;
            None
        }
        Cmd::Setup { yes } => {
            sources_cli::run_setup(yes)?;
            None
        }
        // Packaging interfaces: stdout carries ONLY the generated artifact (the
        // tracing subscriber writes to stderr) so the homebrew
        // `generate_completions_from_executable` / `man` capture stays clean.
        Cmd::Completions { shell } => {
            use clap::CommandFactory;
            // Into a buffer first: clap_complete panics on a failed write.
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut Cli::command(), "pixtuoid", &mut script);
            crate::cli_stdout().write_all(&script)?;
            None
        }
        Cmd::Man => {
            crate::cli::render_man(&mut crate::cli_stdout())?;
            None
        }
    };
    Ok(quit)
}

/// Resolve the shared [`runtime::RunConfig`] — the common prelude for `run`
/// (TUI), `floating` (window) and `serve`.
fn build_run_config(
    cli_paint: crate::cli::PaintArgs,
    source: SourceArgs,
    cli_max_desks: Option<usize>,
    headless: bool,
    cli_look: crate::cli::LookArgs,
    drift: crate::doctor::DriftSeen,
) -> Result<runtime::RunConfig> {
    let SourceArgs { socket } = source;
    let cfg_path = config::config_path();
    let mut cfg_warnings = Vec::new();
    let (cfg, load_degraded) = config::load_with_status(&cfg_path, &mut cfg_warnings);
    let settings = config::resolve(
        &cfg,
        cli_paint.theme.as_deref(),
        cli_max_desks,
        cli_look.look,
        &mut cfg_warnings,
    )?;
    let connected = sources::connected(&cfg);
    let first_run = sources::is_first_run(&connected, load_degraded);
    converge_and_report(
        &cfg_warnings,
        &connected,
        headless,
        sources::converge_owned,
        |t| {
            let diag = doctor::diagnose(t.core_source, "", None);
            broken_install_warning(t.core_source, &diag, (t.presence_probe)())
        },
        &mut std::io::stderr(),
    );
    Ok(runtime::RunConfig {
        socket,
        desk_cap: settings.desk_cap,
        headless,
        config_path: cfg_path,
        theme: settings.theme,
        pets: settings.pets,
        connected,
        log: crate::run_log::LogLocation::from_env(),
        drift,
        first_run,
        audio: settings.audio,
        look: crate::graphics::LookChoice::new(settings.look, cli_look.protocol),
        motion: settings.motion,
        floating: settings.floating,
    })
}

/// Bring the connected sources' plugin files up to this build, and tell an
/// interactive user on `out`, before any alternate screen or window, what they
/// would otherwise have to look for: each of `cfg_warnings`, each CLI with a newer
/// plugin to load ([`sources::converge_owned`]), and each connected source whose
/// install is `broken`, which renders zero sprites with no other hint.
/// A headless run converges too, and prints none.
fn converge_and_report(
    cfg_warnings: &[String],
    connected: &std::collections::HashSet<String>,
    headless: bool,
    converge: impl FnOnce(&std::collections::HashSet<String>) -> Vec<&'static install::target::Target>,
    broken: impl Fn(&install::target::Target) -> Option<String>,
    out: &mut impl Write,
) {
    if headless {
        // Its stderr is the log, which has the warnings and the refreshes.
        converge(connected);
        return;
    }
    for w in cfg_warnings {
        let _ = writeln!(out, "⚠ pixtuoid: {w}");
    }
    for t in converge(connected) {
        let notice = sources::refreshed_notice(t, &crate::panels::reconnect_pointer());
        let _ = writeln!(out, "{notice}");
    }
    for &t in install::TARGETS {
        if connected.contains(t.core_source)
            && let Some(line) = broken(t)
        {
            let _ = writeln!(out, "{line}");
        }
    }
}

/// [`converge_and_report`]'s line for connected `source`, whose CLI `present`
/// says this machine has, when its install is broken.
fn broken_install_warning(
    source: &str,
    diag: &doctor::SourceDiagnostics,
    present: bool,
) -> Option<String> {
    let health = sources::row_health(diag)?;
    let sources::Health::Broken { summary, .. } = &health else {
        return None;
    };
    let line = format!("⚠ pixtuoid: {source} {summary}");
    Some(match health.remedy(sources::conn_state(!present, true)) {
        Some(sources::Remedy::Reconnect) => {
            format!("{line} — {}", crate::panels::reconnect_pointer())
        }
        _ => line,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_install_warning_names_the_source_and_its_summary() {
        let broken = doctor::SourceDiagnostics {
            install: Some(install::verify::SchemaVerifyResult {
                issues: vec!["shim binary missing: /x".into()],
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            broken_install_warning("hermes", &broken, true).as_deref(),
            Some(
                "⚠ pixtuoid: hermes install broken: shim binary missing: /x — reconnect in the Sources panel (press s)"
            )
        );
        assert_eq!(
            broken_install_warning("hermes", &broken, false).as_deref(),
            Some("⚠ pixtuoid: hermes install broken: shim binary missing: /x"),
            "a CLI this machine lacks takes no reconnect"
        );
        assert_eq!(
            broken_install_warning("hermes", &doctor::SourceDiagnostics::default(), true),
            None
        );
    }

    #[test]
    fn both_boot_modes_converge_and_only_an_interactive_one_prints() {
        let opencode = &install::target::OPENCODE;
        for headless in [true, false] {
            let mut converged = false;
            let mut out = Vec::new();
            converge_and_report(
                &["unknown theme".into()],
                &std::collections::HashSet::from([opencode.core_source.to_owned()]),
                headless,
                |_| {
                    converged = true;
                    vec![opencode]
                },
                |t| Some(format!("{} is broken", t.core_source)),
                &mut out,
            );
            assert!(converged, "headless: {headless}");
            let refreshed =
                sources::refreshed_notice(opencode, &crate::panels::reconnect_pointer());
            let told = format!("⚠ pixtuoid: unknown theme\n{refreshed}\nopencode is broken\n");
            assert_eq!(
                String::from_utf8(out).expect("UTF-8"),
                if headless { "" } else { &told },
                "headless: {headless}"
            );
        }
    }
}
