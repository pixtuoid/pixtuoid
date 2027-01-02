//! Claude Code's registry through a run, which alone ends a turn no hook ends
//! (`source/cc_probe.rs`) and whose keys no page documents: the recorder logs each change
//! of what pixtuoid reads in it, and the verdict holds them to the run's turns. The
//! live pixtuoid polls too seldom for a run to show it.

use super::verify::Label;
use super::{Scenario, Shape};
#[cfg(feature = "native")]
pub use sampler::log_rests;

/// The file of a run's log, a line for each change.
pub const REST_LOG: &str = "rest.log";
const RESTS: &str = "idle";
const WORKS: &str = "at work";

#[cfg(feature = "native")]
mod sampler {
    use std::io::Write;
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use super::{RESTS, WORKS};
    use crate::source::claude_code::live_cc_session_ids;

    /// Well under a scripted turn.
    pub(super) const SAMPLE: Duration = Duration::from_millis(20);

    /// Logs to `log` what the one session in `sessions` does, until `done`.
    ///
    /// # Errors
    ///
    /// If `log` cannot be written.
    pub fn log_rests(
        sessions: &Path,
        done: &AtomicBool,
        log: &mut impl Write,
    ) -> std::io::Result<()> {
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
}

/// Holds a terminal run's `log` to the lines `scenario` enters: the session works
/// once for each at most, a command's included, and rests past the last.
pub(super) fn judge(log: &str, scenario: &Scenario, findings: &mut Vec<(Label, String)>) {
    let refused = scenario.shape == Shape::RefusedPrompt;
    let entered = 1 + usize::from(refused) + usize::from(scenario.turn.second.is_some());
    let read: Vec<&str> = log.lines().collect();
    // A session has no status yet as it boots, which is no work of a line's.
    let worked = (read.windows(2)).filter(|w| *w == [RESTS, WORKS]).count();
    // One too short for a sample is no finding, but for the refused line's.
    let held = if refused {
        worked == entered
    } else {
        worked <= entered
    };
    if !held || read.last() != Some(&RESTS) {
        findings.push((
            Label::Fail,
            format!("over {entered} line(s) entered, Claude Code's registry read {read:?}"),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::super::profile;
    use super::*;

    #[test]
    fn a_registry_that_rests_in_a_turn_or_never_after_one_fails() {
        let finds = |log: &str, scenario| {
            let claude_code = profile("claude-code").expect("profiled");
            let scenario = claude_code.scenario(scenario).expect("listed");
            let mut findings = Vec::new();
            judge(log, scenario, &mut findings);
            findings.len()
        };
        let one = "at work\nidle\nat work\nidle\n";
        let two = "idle\nat work\nidle\nat work\nidle\n";
        assert_eq!(finds(one, "long-think"), 0);
        assert_eq!(finds(two, "refused-prompt"), 0);
        assert_eq!(finds(two, "move"), 0, "a command after the turn");
        assert_eq!(finds(two, "long-think"), 1, "idle in the turn");
        assert_eq!(finds(one, "refused-prompt"), 1, "at work past the refusal");
        for lost in ["", "at work\n"] {
            assert_eq!(finds(lost, "long-think"), 1, "{lost:?}");
        }
    }

    #[cfg(all(unix, feature = "native"))]
    #[test]
    fn each_change_of_the_registry_is_logged_once() {
        use super::sampler::SAMPLE;
        use std::sync::atomic::{AtomicBool, Ordering};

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
