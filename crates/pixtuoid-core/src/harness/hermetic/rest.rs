//! Claude Code's registry through a run, which alone ends a turn no hook ends
//! (`source/cc_probe.rs`) and which no page documents: the recorder logs each change
//! of what pixtuoid reads in it, and the verdict holds them to the run's turns. The
//! live pixtuoid polls too seldom for a run to show it.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::Shape;
use super::verify::Label;
use crate::source::claude_code::live_cc_session_ids;

/// A run's log, [`RESTS`] or [`WORKS`] a line.
pub const REST_LOG: &str = "rest.log";
const RESTS: &str = "idle";
const WORKS: &str = "at work";

/// Well under a scripted turn.
const SAMPLE: Duration = Duration::from_millis(20);

/// Logs to `log` what the one session in `sessions` does, until `done`.
///
/// # Errors
///
/// If `log` cannot be written.
pub fn log_rests(sessions: &Path, done: &AtomicBool, log: &mut impl Write) -> std::io::Result<()> {
    let mut last = None;
    while !done.load(Ordering::Relaxed) {
        if let Some(live) = live_cc_session_ids(sessions).filter(|live| !live.is_empty()) {
            let now = if live.idle.is_empty() { WORKS } else { RESTS };
            if last.replace(now) != Some(now) {
                writeln!(log, "{now}")?;
            }
        }
        std::thread::sleep(SAMPLE);
    }
    Ok(())
}

/// Holds a terminal run's `log` to its `turns`: the session works once in each at
/// most, a refused prompt's included, and rests past the last.
pub(super) fn judge(log: &str, shape: Shape, turns: usize, findings: &mut Vec<(Label, String)>) {
    let read: Vec<&str> = log.lines().collect();
    let worked = read.iter().filter(|now| **now == WORKS).count();
    let held = match shape {
        Shape::RefusedPrompt => worked == turns,
        // One too short for a sample is no finding.
        _ => worked <= turns,
    };
    if !held || read.last() != Some(&RESTS) {
        findings.push((
            Label::Fail,
            format!("over {turns} turn(s) Claude Code's registry read {read:?}"),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registry_that_rests_in_a_turn_or_never_after_one_fails() {
        let finds = |log: &str, shape, turns| {
            let mut findings = Vec::new();
            judge(log, shape, turns, &mut findings);
            findings.len()
        };
        let (one, two) = (
            "idle\nat work\nidle\n",
            "idle\nat work\nidle\nat work\nidle\n",
        );
        assert_eq!(finds(one, Shape::ToolRun, 1), 0);
        assert_eq!(finds(two, Shape::RefusedPrompt, 2), 0);
        assert_eq!(finds(two, Shape::ToolRun, 1), 1, "idle in the turn");
        assert_eq!(
            finds(one, Shape::RefusedPrompt, 2),
            1,
            "at work past the refusal"
        );
        for lost in ["", "at work\n"] {
            assert_eq!(finds(lost, Shape::ToolRun, 1), 1, "{lost:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn each_change_of_the_registry_is_logged_once() {
        let dir = tempfile::tempdir().expect("a tempdir");
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("past the epoch")
            .as_secs()
            * 1000;
        let done = AtomicBool::new(false);
        let mut log = Vec::new();
        std::thread::scope(|s| {
            s.spawn(|| log_rests(dir.path(), &done, &mut log).expect("logs"));
            for status in ["idle", "busy", "shell", "idle"] {
                let entry = serde_json::json!({"pid": std::process::id(), "sessionId": "s",
                    "startedAt": started, "status": status});
                std::fs::write(dir.path().join("1.json"), entry.to_string()).expect("writes");
                std::thread::sleep(SAMPLE * 10);
            }
            std::fs::remove_file(dir.path().join("1.json")).expect("the session ends");
            std::thread::sleep(SAMPLE * 3);
            done.store(true, Ordering::Relaxed);
        });
        assert_eq!(String::from_utf8_lossy(&log), "idle\nat work\nidle\n");
    }
}
