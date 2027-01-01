//! Claude Code's turns, each started by a line of the session file and ended by a
//! hook, which reach the reducer in no order between them. `harness::Drive` has no
//! tailer, so what a replay starts takes the real `Source::run`.

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;

use pixtuoid_core::source::claude_code::SOURCE_NAME;
use pixtuoid_core::source::decoder::decode_hook_payload;
use pixtuoid_core::source::{AgentEvent, Transport};
use pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW;
use pixtuoid_core::{ActivityState, AgentId, Reducer};

use crate::today::spawn_source;
use crate::{Watched, a_replay_closes, append, text};

const SESSION: &str = "0a0a0a0a-0b0b-7c0c-8d0d-0e0e0e0e0e0e";

/// The line that starts turn `id`, which its hooks name `prompt_id`.
fn prompt(id: &str) -> Value {
    json!({"type": "user", "promptId": id, "turnPromptId": id, "cwd": "/repo",
           "timestamp": jiff::Timestamp::now().to_string(),
           "message": {"role": "user", "content": "go"}})
}

/// A line of the model's answer, whose id tells a read of it.
fn reply(id: &str) -> Value {
    json!({"type": "assistant", "cwd": "/repo",
           "timestamp": jiff::Timestamp::now().to_string(),
           "message": {"id": id, "role": "assistant", "content": [{"type": "text", "text": "ok"}]}})
}

/// One session, as pixtuoid hears it: its file through the watcher, its hooks as
/// the listener decodes them.
struct Session {
    root: TempDir,
    fold: Watched,
}

impl Session {
    /// A watch begun on a file that holds `held`, none of it folded yet.
    fn holding(held: &[Value]) -> Self {
        let root = TempDir::new().expect("a root");
        let (tx, rx) = mpsc::channel(64);
        let fold = Watched::new(rx, Reducer::new(), SystemTime::now());
        let session = Self { root, fold };
        std::fs::create_dir(session.root.path().join("proj")).expect("a project dir");
        std::fs::write(session.file(), text(held)).expect("its file");
        spawn_source(SOURCE_NAME, session.root.path().to_path_buf(), tx);
        session
    }

    /// A session heard from its start, its file already read.
    async fn heard() -> Self {
        let mut session = Self::holding(&[reply("r0")]);
        session.reads_a_replay().await;
        session.hook("SessionStart", None);
        session
    }

    fn file(&self) -> PathBuf {
        let dir = self.root.path().join("proj");
        dir.join(SESSION).with_extension("jsonl")
    }

    async fn reads_a_replay(&mut self) {
        self.fold.until("a replay", a_replay_closes()).await;
    }

    /// Its CLI appends the line that starts `turn`, and the watcher reads it.
    async fn prompts(&mut self, turn: &str) {
        let answer = format!("r-{turn}");
        append(&self.file(), &text(&[prompt(turn), reply(&answer)]));
        self.reads_reply(&answer).await;
    }

    /// A hook blocks the end of `turn`, which the line sending Claude back says.
    async fn is_sent_on(&mut self, turn: &str) {
        let line = json!({"type": "user", "promptId": turn, "cwd": "/repo",
                          "timestamp": jiff::Timestamp::now().to_string(),
                          "hookFeedback": {"event": "Stop", "text_at": 0},
                          "message": {"role": "user", "content": "Stop hook feedback:"}});
        let answer = format!("r-{turn}-on");
        append(&self.file(), &text(&[line, reply(&answer)]));
        self.reads_reply(&answer).await;
    }

    async fn reads_reply(&mut self, id: &str) {
        let is_it =
            |e: &AgentEvent| matches!(e, AgentEvent::Reply { reply_id, .. } if reply_id == id);
        self.fold.until(id, is_it).await;
    }

    fn hook(&mut self, event: &str, turn: Option<&str>) {
        self.fires(event, turn, json!({"tool_name": "Bash"}));
    }

    fn notifies(&mut self, kind: &str, turn: Option<&str>) {
        self.fires("Notification", turn, json!({"notification_type": kind}));
    }

    fn fires(&mut self, event: &str, turn: Option<&str>, mut payload: Value) {
        payload["hook_event_name"] = json!(event);
        payload["session_id"] = json!(SESSION);
        payload["cwd"] = json!("/repo");
        payload["_pixtuoid_source"] = json!(SOURCE_NAME);
        if let Some(turn) = turn {
            payload["prompt_id"] = json!(turn);
        }
        let Watched {
            reducer, scene, at, ..
        } = &mut self.fold;
        for event in decode_hook_payload(payload).expect("decodes") {
            reducer.apply(scene, event, *at, Transport::Hook);
        }
    }

    /// Its last life walks out, and its slot goes.
    fn leaves(&mut self) {
        self.hook("SessionEnd", None);
        self.fold.at += EXIT_GRACE_WINDOW + Duration::from_millis(1);
        self.fold.reducer.tick(&mut self.fold.scene, self.fold.at);
        assert!(self.fold.scene.agents.is_empty(), "it left");
    }

    fn state(&self) -> &ActivityState {
        let agent = AgentId::from_parts(SOURCE_NAME, SESSION);
        &self.fold.scene.agents[&agent].state
    }

    #[track_caller]
    fn works(&self, when: &str) {
        assert_eq!(
            *self.state(),
            ActivityState::Running { item: None },
            "{when}"
        );
    }

    #[track_caller]
    fn asks(&self, when: &str) {
        let state = self.state();
        let asks = matches!(state, ActivityState::RequiresAction { .. });
        assert!(asks, "{when}: {state:?}");
    }

    #[track_caller]
    fn rests(&self, when: &str) {
        assert_eq!(*self.state(), ActivityState::Idle, "{when}");
    }
}

#[tokio::test]
async fn a_turns_end_heard_before_its_start_is_read_leaves_the_agent_at_rest() {
    let mut session = Session::heard().await;
    session.prompts("p1").await;
    session.works("a turn read before its end");
    session.hook("Stop", Some("p1"));
    session.rests("its end");

    for (end, turn) in [("Stop", "p2"), ("StopFailure", "p3"), ("Interrupt", "p4")] {
        session.hook(end, Some(turn));
        session.prompts(turn).await;
        session.rests(end);
    }
}

/// What brings a file's top back: a rewrite, and a resume's read of its past.
#[tokio::test]
async fn a_file_read_again_from_its_top_starts_no_turn_that_ended() {
    let mut session = Session::holding(&[prompt("p0"), reply("r0")]);
    session.reads_a_replay().await;
    session.hook("SessionStart", None);
    for turn in ["p1", "p2"] {
        session.prompts(turn).await;
        session.works(turn);
        session.hook("Stop", Some(turn));
    }
    // Each shorter than the one before, which is what tells a rewrite.
    let past = [prompt("p0"), prompt("p1"), prompt("p2"), reply("r")];
    std::fs::write(session.file(), text(&past)).expect("rewritten");
    session.reads_a_replay().await;
    session.rests("a rewrite");

    session.leaves();
    session.hook("SessionStart", None);
    std::fs::write(session.file(), text(&past[1..])).expect("rewritten");
    session.reads_a_replay().await;
    session.rests("a resume");
}

#[tokio::test]
async fn a_prompt_answered_before_the_watch_began_starts_no_turn() {
    let held = [prompt("p1"), reply("r1"), prompt("p2"), reply("r2")];
    let mut session = Session::holding(&held);
    session.hook("Stop", Some("p2"));
    session.reads_a_replay().await;
    session.rests("the first sight");
    session.prompts("p3").await;
    session.works("its next prompt");
}

/// Claude Code writes a queued prompt's line once the turn before it stopped, so
/// that line and that turn's `Stop` race.
#[tokio::test]
async fn a_prompt_queued_in_a_turn_keeps_the_agent_at_work_until_its_own_end() {
    let mut session = Session::heard().await;
    for (first, queued, end_first) in [("p1", "p2", true), ("p3", "p4", false)] {
        session.prompts(first).await;
        session.works(first);
        if end_first {
            session.hook("Stop", Some(first));
            session.prompts(queued).await;
        } else {
            session.prompts(queued).await;
            session.works("the queued prompt's line");
            session.hook("Stop", Some(first));
        }
        session.works(queued);
        session.hook("Stop", Some(queued));
        session.rests("the last end");
    }
}

/// Another hook that blocks a `Stop` keeps the agent at work in the same turn.
#[tokio::test]
async fn a_turn_whose_stop_a_hook_blocks_runs_on_to_its_last_end() {
    let mut session = Session::heard().await;
    for (turn, stop_first) in [("p1", true), ("p2", false)] {
        session.prompts(turn).await;
        if stop_first {
            session.hook("Stop", Some(turn));
            session.rests("its stop, still to be blocked");
            session.is_sent_on(turn).await;
        } else {
            session.is_sent_on(turn).await;
            session.hook("Stop", Some(turn));
        }
        session.works("its stop, blocked");
        session.hook("Stop", Some(turn));
        session.rests("its last end");
    }
    session.prompts("p3").await;
    session.hook("Stop", Some("p3"));
    session.hook("Stop", Some("p3"));
    session.is_sent_on("p3").await;
    session.rests("its first stop's block, read past its last stop");
}

/// A session that writes no file says nowhere that a hook sent it on.
#[tokio::test]
async fn a_wait_raised_past_a_blocked_stop_ends_with_its_turns_next_end() {
    let mut session = Session::heard().await;
    session.hook("Stop", Some("p1"));
    session.hook("PermissionRequest", Some("p1"));
    session.asks("a request past the end");
    session.hook("Interrupt", Some("p1"));
    session.rests("the end of the turn it was raised in");
}

/// Claude Code asks at rest too, as when a usage limit it stopped at has passed
/// (<https://code.claude.com/docs/en/hooks#notification>), and no hook tells of
/// the answer.
#[tokio::test]
async fn a_wait_raised_between_turns_ends_as_the_next_one_starts() {
    for its_end_was_heard in [true, false] {
        let mut session = Session::heard().await;
        if its_end_was_heard {
            session.hook("StopFailure", Some("p1"));
        }
        session.notifies("quota_auto_resume_stale", Some("p1"));
        session.asks("at rest");
        session.prompts("p2").await;
        session.works("its next turn");
    }
}

#[tokio::test]
async fn a_wait_raised_ahead_of_its_prompts_line_stands_until_its_turn_ends() {
    let mut session = Session::heard().await;
    session.notifies("elicitation_dialog", Some("p1"));
    session.prompts("p1").await;
    session.asks("its own turn's start answers nothing");
    session.hook("Interrupt", Some("p1"));
    session.rests("its end");
}

/// A session begun before its hooks were installed sends no end.
#[tokio::test]
async fn a_session_no_hook_was_heard_from_shows_no_turn() {
    let mut session = Session::holding(&[reply("r0")]);
    session.reads_a_replay().await;
    session.prompts("p1").await;
    session.rests("unheard");
    session.hook("Stop", Some("p1"));
    session.prompts("p2").await;
    session.works("heard");
}
