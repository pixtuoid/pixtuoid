//! Claude Code's turns, each started by a line of the session file and ended by a
//! hook, which reach the reducer in no order between them. `harness::Drive` has no
//! tailer, so what a replay starts takes the real `Source::run`.

use std::path::{Path, PathBuf};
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

const FORK: &str = "1f1f1f1f-0b0b-7c0c-8d0d-0e0e0e0e0e0e";

/// How long after the one before it each thing a session does comes.
const STEP: Duration = Duration::from_secs(1);

fn stamp(at: SystemTime) -> String {
    (jiff::Timestamp::try_from(at).expect("in range")).to_string()
}

/// The line that starts turn `id`, which its hooks name `prompt_id`.
fn prompt(id: &str, at: SystemTime) -> Value {
    json!({"type": "user", "promptId": id, "turnPromptId": id, "cwd": "/repo",
           "timestamp": stamp(at), "message": {"role": "user", "content": "go"}})
}

/// The line past the prompt of turn `id`, at which a hook stopped Claude.
fn halted_at_the_prompt(id: &str, at: SystemTime) -> Value {
    json!({"type": "user", "promptId": id, "promptStopEndsTurn": true, "timestamp": stamp(at),
           "message": {"role": "user", "content": "Operation stopped by hook"}})
}

/// The line past a call at which a hook stopped Claude. It names no turn.
fn halted_at_a_call(_: &str, at: SystemTime) -> Value {
    json!({"type": "attachment", "timestamp": stamp(at),
           "attachment": {"type": "hook_stopped_continuation", "hookEvent": "PostToolUse"}})
}

/// A line of the model's answer, whose id tells a read of it.
fn reply(id: &str, at: SystemTime) -> Value {
    json!({"type": "assistant", "cwd": "/repo", "timestamp": stamp(at),
           "message": {"id": id, "role": "assistant", "content": [{"type": "text", "text": "ok"}]}})
}

/// One session, as pixtuoid hears it: its file through the watcher, its hooks as
/// the listener decodes them, both by the one clock `fold.at`. That starts at the
/// machine's, which a first read holds a file's times against.
struct Session {
    root: TempDir,
    fold: Watched,
    /// Its file's lines but for its replies.
    past: Vec<Value>,
}

impl Session {
    /// A watch begun on a file that holds `turns`, none of it folded yet.
    fn holding(turns: &[&str]) -> Self {
        let root = TempDir::new().expect("a root");
        let (tx, rx) = mpsc::channel(64);
        let fold = Watched::new(rx, Reducer::new(), SystemTime::now());
        let past = Vec::new();
        let mut session = Self { root, fold, past };
        for turn in turns {
            let at = session.later();
            session.past.push(prompt(turn, at));
        }
        let held = [&session.past[..], &[reply("r-held", session.fold.at)]].concat();
        std::fs::create_dir(session.root.path().join("proj")).expect("a project dir");
        std::fs::write(session.file(), text(&held)).expect("its file");
        spawn_source(SOURCE_NAME, session.root.path().to_path_buf(), tx);
        session
    }

    /// A session heard from its start, its file already read.
    async fn heard() -> Self {
        let mut session = Self::holding(&[]);
        session.reads_a_replay().await;
        session.hook("SessionStart", None);
        session
    }

    fn file(&self) -> PathBuf {
        let dir = self.root.path().join("proj");
        dir.join(SESSION).with_extension("jsonl")
    }

    /// [`STEP`] later.
    fn later(&mut self) -> SystemTime {
        self.fold.at += STEP;
        self.fold.at
    }

    async fn reads_a_replay(&mut self) {
        self.fold.until("a replay", a_replay_closes()).await;
    }

    /// Its CLI appends the line that starts `turn`, and the watcher reads it.
    async fn prompts(&mut self, turn: &str) {
        let line = prompt(turn, self.later());
        self.writes(line).await;
    }

    async fn writes(&mut self, line: Value) {
        self.past.push(line.clone());
        self.writes_in(&self.file(), line).await;
    }

    async fn writes_in(&mut self, file: &Path, line: Value) {
        let read = format!("r-{:?}", self.later());
        append(file, &text(&[line, reply(&read, self.fold.at)]));
        self.reads_reply(&read).await;
    }

    async fn reads_reply(&mut self, id: &str) {
        let is_it =
            |e: &AgentEvent| matches!(e, AgentEvent::Reply { reply_id, .. } if reply_id == id);
        self.fold.until(id, is_it).await;
    }

    fn hook(&mut self, event: &str, turn: Option<&str>) {
        self.fires(
            SESSION,
            event,
            turn,
            json!({"tool_name": "Bash", "tool_use_id": "t1"}),
        );
    }

    fn notifies(&mut self, kind: &str, turn: Option<&str>) {
        let payload = json!({"notification_type": kind});
        self.fires(SESSION, "Notification", turn, payload);
    }

    fn fires(&mut self, session: &str, event: &str, turn: Option<&str>, mut payload: Value) {
        self.later();
        payload["hook_event_name"] = json!(event);
        payload["session_id"] = json!(session);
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
        self.state_of(SESSION)
    }

    fn state_of(&self, session: &str) -> &ActivityState {
        let agent = AgentId::from_parts(SOURCE_NAME, session);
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
    let mut session = Session::holding(&["p0"]);
    session.reads_a_replay().await;
    session.hook("SessionStart", None);
    session.prompts("p1").await;
    session.hook("Stop", Some("p1"));
    // Each shorter than the one before, which is what tells a rewrite.
    let past = [&session.past[..], &[reply("r", session.fold.at)]].concat();
    std::fs::write(session.file(), text(&past)).expect("rewritten");
    session.reads_a_replay().await;
    session.rests("a rewrite");

    session.leaves();
    session.hook("SessionStart", None);
    std::fs::write(session.file(), text(&past[1..])).expect("rewritten");
    session.reads_a_replay().await;
    session.rests("a resume");
}

/// Claude Code moves the file of a session that enters or leaves a worktree
/// (<https://code.claude.com/docs/en/worktrees#transcript-location>).
#[tokio::test]
async fn a_file_moved_to_another_folder_starts_no_turn_that_ended() {
    let mut session = Session::holding(&["p0"]);
    session.reads_a_replay().await;
    session.hook("SessionStart", None);
    session.prompts("p1").await;
    session.hook("Stop", Some("p1"));

    let next = session.root.path().join("next");
    std::fs::create_dir(&next).expect("its next dir");
    let moved = next.join(SESSION).with_extension("jsonl");
    std::fs::rename(session.file(), &moved).expect("moved");
    let later = reply("r-later", session.later());
    session.writes_in(&moved, later).await;
    session.rests("a move");
}

/// `/branch` copies the file under a new session id, each line as it was but for
/// that id.
#[tokio::test]
async fn a_fork_starts_no_turn_its_parent_ended() {
    let mut session = Session::heard().await;
    session.prompts("p1").await;
    session.hook("Stop", Some("p1"));
    session.fires(FORK, "SessionStart", None, json!({"source": "fork"}));
    let fork = session.file().with_file_name(FORK).with_extension("jsonl");
    let copied = session.past[0].clone();
    session.writes_in(&fork, copied).await;
    assert_eq!(*session.state_of(FORK), ActivityState::Idle, "its parent's");
    let prompted = prompt("p2", session.later());
    session.writes_in(&fork, prompted).await;
    let works = ActivityState::Running { item: None };
    assert_eq!(*session.state_of(FORK), works, "its own");
}

#[tokio::test]
async fn a_prompt_written_before_the_watch_began_starts_no_turn() {
    for (ahead, when) in [("Stop", "answered"), ("PreToolUse", "still at work on it")] {
        let mut session = Session::holding(&["p1", "p2"]);
        session.hook(ahead, Some("p2"));
        session.reads_a_replay().await;
        session.hook("PostToolUse", Some("p2"));
        session.rests(when);
        session.hook("Stop", Some("p2"));
        session.prompts("p3").await;
        session.works("its next prompt");
    }
}

#[tokio::test]
async fn a_prompt_counts_from_the_instant_its_sessions_first_hook_was_heard() {
    let just_before = Duration::from_millis(1);
    for (written, starts) in [
        (Some(just_before), false),
        (Some(Duration::ZERO), true),
        (None, false),
    ] {
        let mut session = Session::heard().await;
        let heard = session.fold.at;
        let mut line = prompt("p1", heard - written.unwrap_or_default());
        if written.is_none() {
            line.as_object_mut().expect("a line").remove("timestamp");
        }
        session.writes(line).await;
        if starts {
            session.works("written as it was heard");
        } else {
            session.rests(&format!("{written:?} ahead"));
        }
    }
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

/// Another hook can block a `Stop`, which no hook tells of, and the turn's next
/// call does (`claude_code/fixtures/stop-hook-hermetic`).
#[tokio::test]
async fn a_turn_whose_stop_a_hook_blocks_shows_again_from_its_next_call() {
    let mut session = Session::heard().await;
    session.prompts("p1").await;
    for call in ["t1", "t2"] {
        session.hook("Stop", Some("p1"));
        session.rests("its stop");
        let of_a_child = json!({"agent_id": "a1", "tool_name": "Bash", "tool_use_id": "c1"});
        session.fires(SESSION, "PreToolUse", Some("p1"), of_a_child);
        session.rests("its background child's call");
        for event in ["PreToolUse", "PostToolUse"] {
            let of_its_own = json!({"tool_name": "Bash", "tool_use_id": call});
            session.fires(SESSION, event, Some("p1"), of_its_own);
        }
        session.works("past its own call");
    }
    session.hook("Stop", Some("p1"));
    session.rests("its last stop");
    session.prompts("p2").await;
    session.works("its next turn");
}

/// A hook's `continue: false` ends a turn with no hook to tell of it
/// (<https://code.claude.com/docs/en/hooks#json-output>).
#[tokio::test]
async fn a_turn_a_hook_halts_is_over_and_its_line_ends_no_later_one() {
    for halted in [halted_at_the_prompt, halted_at_a_call] {
        let mut session = Session::heard().await;
        session.prompts("p1").await;
        session.works("its turn");
        let line = halted("p1", session.later());
        session.writes(line.clone()).await;
        session.rests(&format!("{line}"));

        session.prompts("p2").await;
        let past = [&session.past[..], &[reply("r", session.fold.at)]].concat();
        std::fs::write(session.file(), text(&past)).expect("rewritten");
        session.reads_a_replay().await;
        session.works("its next turn, its file read again");
    }
}

/// A `Stop` a hook blocks ends no wait raised past it.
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
    let mut session = Session::holding(&[]);
    session.reads_a_replay().await;
    session.prompts("p1").await;
    session.rests("unheard");
    session.hook("Stop", Some("p1"));
    session.prompts("p2").await;
    session.works("heard");
}
