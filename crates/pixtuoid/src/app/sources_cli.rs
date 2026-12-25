//! The scriptable sources-CLI presenters over `crate::sources` (the TUI-free
//! core): `setup` / `sources [set]` / the shared `connect`/`disconnect` runner.
//! A SIBLING of `sources.rs`, kept out of it on purpose so the core stays
//! presenter-free. The `--json` row shape is the typed
//! [`crate::sources::OutcomeRow`] wire contract.

use std::io::Write;
use std::path::Path;

use crate::config;
use crate::sources::{self, ConnState, Made, OutcomeRow, SourceChange};
use anyhow::Result;

/// `pixtuoid setup [--yes]` — the headless onboarding twin. Without `--yes` it is
/// a DRY RUN: writing to another tool's config is opt-in. Exits non-zero if any
/// connect fails, so a `$?`-checking caller gets a real signal.
pub(crate) fn run_setup(yes: bool) -> Result<()> {
    let mut out = crate::cli_stdout();
    let detected = sources::detect();
    if detected.is_empty() {
        writeln!(
            out,
            "No agent CLIs detected on this machine \u{2014} nothing to set up."
        )?;
        return Ok(());
    }
    if !yes {
        writeln!(
            out,
            "Detected agent CLIs (run `pixtuoid setup --yes` to connect):"
        )?;
        for sid in &detected {
            writeln!(out, "  {sid}")?;
        }
        return Ok(());
    }
    let cfg = config::config_path();
    if emit_outcomes(&sources::connect_each(&cfg, &detected), false)? {
        anyhow::bail!("one or more sources failed to connect (see the rows above)");
    }
    Ok(())
}

/// `pixtuoid sources [--json]` — print every source's connection state. Read-only.
pub(crate) fn run_sources_list(json: bool) -> Result<()> {
    let mut out = crate::cli_stdout();
    let cfg = config::config_path();
    // An unreadable log leaves `health` under-reported, so say so instead of
    // returning a silent clean bill — via tracing, never stdout, because `--json`
    // stdout is the frozen Raycast array.
    let (log, log_warning) = crate::run_log::LogLocation::from_env().read();
    if let Some(w) = log_warning {
        tracing::warn!("{w}");
    }
    let rows = sources::status(&cfg, &log);
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&rows)?)?;
    } else {
        for r in &rows {
            let state = sources::conn_state(!r.cli_present, r.connected);
            let mark = match state {
                ConnState::Connected => '\u{25cf}',    // ●
                ConnState::Disconnected => '\u{25cb}', // ○
                ConnState::NoCli { .. } => '\u{00b7}', // ·
            };
            writeln!(out, "{mark} {:<16} {}", r.id, state.word())?;
            if let Some(h) = &r.health {
                writeln!(out, "    {h}")?;
            }
        }
    }
    Ok(())
}

/// `pixtuoid sources set <ids>` — declarative reconcile (connected set = exactly these).
pub(crate) fn run_sources_set(ids: &[String], json: bool) -> Result<()> {
    let cfg = config::config_path();
    // Validate every id up front so a typo can't partially apply.
    let desired: std::collections::HashSet<String> = ids
        .iter()
        .map(|id| sources::registered_id(id).map(String::from))
        .collect::<Result<_>>()?;
    report_batch(&sources::reconcile_to(&cfg, &desired), json)
}

/// Shared `connect`/`disconnect` presenter. An `Err` from `op` becomes a
/// `failed` row AND makes the whole command exit non-zero, after emitting all
/// rows.
pub(crate) fn run_change(
    ids: &[String],
    json: bool,
    op: impl Fn(&Path, &str) -> Result<Made>,
) -> Result<()> {
    let cfg = config::config_path();
    let sids: Vec<&'static str> = ids
        .iter()
        .map(|id| sources::registered_id(id))
        .collect::<Result<_>>()?;
    let rows: Vec<SourceChange> = sids.into_iter().map(|sid| (sid, op(&cfg, sid))).collect();
    report_batch(&rows, json)
}

/// Emit the batch, then fail the command if any row failed. Emits BEFORE bailing:
/// the `--json` rows must reach stdout even on the non-zero exit.
fn report_batch(rows: &[SourceChange], json: bool) -> Result<()> {
    if emit_outcomes(rows, json)? {
        anyhow::bail!("one or more sources failed (see the rows above)");
    }
    Ok(())
}

/// Print a batch as a text table or the `--json` array — the schema-backed
/// envelope the Raycast extension parses back — and say whether a row failed,
/// DERIVED from the rows printed so the two can't disagree.
fn emit_outcomes(rows: &[SourceChange], json: bool) -> Result<bool> {
    let wire: Vec<OutcomeRow> = rows
        .iter()
        .map(|(id, done)| OutcomeRow::new(id, done))
        .collect();
    let mut out = crate::cli_stdout();
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&wire)?)?;
    } else {
        for line in text_lines(&wire) {
            writeln!(out, "{line}")?;
        }
    }
    Ok(wire
        .iter()
        .any(|r| r.outcome == sources::WireOutcome::Failed))
}

/// The ONE human (non-`--json`) form of a batch: each row as `id: token`, with
/// the failure detail appended, and under it what its change still asks of the
/// user or warns of.
fn text_lines(rows: &[OutcomeRow]) -> Vec<String> {
    let mut lines = Vec::new();
    for row in rows {
        lines.push(match &row.message {
            Some(m) => format!("{}: {}: {m}", row.id, row.outcome),
            None => format!("{}: {}", row.id, row.outcome),
        });
        lines.extend(row.notes.iter().map(|note| format!("  \u{21b3} {note}")));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::WireOutcome;

    #[test]
    fn outcome_envelope_is_the_id_outcome_raycast_contract() {
        let connected = Made::new("codewhale", true, WireOutcome::Connected, false, None, None);
        let rows = vec![
            OutcomeRow::new("codewhale", &Ok(connected)),
            OutcomeRow::new("kimi", &Err(anyhow::anyhow!("boom"))),
        ];
        assert_eq!(
            serde_json::to_string(&rows).unwrap(),
            r#"[{"id":"codewhale","outcome":"connected"},{"id":"kimi","outcome":"failed","message":"boom"}]"#
        );
    }

    /// What a change still asks or warns of rides under its row: a connect
    /// isn't always the last step, and a hook off PATH or a plugin left
    /// registered never fires.
    #[test]
    fn a_changes_notes_ride_under_its_row() {
        let step = "restart it";
        let dsh = Made::new("dsh", true, WireOutcome::Connected, true, Some(step), None);
        let codex = Made::new(
            "codex",
            false,
            WireOutcome::Disconnected,
            false,
            None,
            Some("codex"),
        );
        assert_eq!(
            text_lines(&[
                OutcomeRow::new("dsh", &Ok(dsh)),
                OutcomeRow::new("codex", &Ok(codex)),
                OutcomeRow::new("kimi", &Err(anyhow::anyhow!("boom"))),
            ]),
            [
                "dsh: connected",
                "  \u{21b3} \u{26a0} pixtuoid-hook not on PATH",
                "  \u{21b3} restart it",
                "codex: disconnected",
                "  \u{21b3} \u{26a0} plugin left registered (codex not on PATH)",
                "kimi: failed: boom",
            ]
        );
    }

    /// `no_op` especially: a re-run of `sources set` must not nag about
    /// sessions the user already restarted.
    #[test]
    fn a_change_with_nothing_to_say_is_its_row_alone() {
        let row =
            |id, outcome| OutcomeRow::new(id, &Ok(Made::new(id, true, outcome, false, None, None)));
        assert_eq!(
            text_lines(&[
                row("dsh", WireOutcome::NoOp),
                row("claude-code", WireOutcome::Connected),
            ]),
            ["dsh: no_op", "claude-code: connected"]
        );
    }
}
