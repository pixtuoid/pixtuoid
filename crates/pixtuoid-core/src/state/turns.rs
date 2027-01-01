//! The agents' turns: the one turn each has open, the turns its slot has closed,
//! those its CLI's own reviewer decides and the turn its hooks last named, and
//! the rules a [`AgentEvent::TurnStart`], [`AgentEvent::TurnEnd`] or
//! [`AgentEvent::TurnNamed`] follows. A thread runs one turn at a time, so a
//! start of another turn proves the open one ended, and so does another turn's
//! end where one ordered stream carries both brackets ([`Brackets::OneStream`]).
//!
//! [`AgentEvent::TurnStart`]: crate::AgentEvent::TurnStart
//! [`AgentEvent::TurnEnd`]: crate::AgentEvent::TurnEnd
//! [`AgentEvent::TurnNamed`]: crate::AgentEvent::TurnNamed

use std::collections::{HashMap, HashSet};

use crate::AgentId;
use crate::source::registry::Brackets;
use crate::state::TurnKey;

/// What a [`TurnLedger::start`] did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Start {
    /// The turn is open; `superseded` is the one it implicitly ended.
    Opened { superseded: Option<TurnKey> },
    /// The turn already closed: a replay.
    Stale,
}

/// An agent's turns, each by how far its ends outnumber the times a hook sent the
/// agent on past one ([`AgentEvent::TurnSentOn`]): it is over where they do. A
/// count, since the two come on two transports, in no order.
///
/// [`AgentEvent::TurnSentOn`]: crate::AgentEvent::TurnSentOn
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Ends(HashMap<TurnKey, i32>);

impl Ends {
    fn over(&self, key: &TurnKey) -> bool {
        self.0.get(key).is_some_and(|ends| *ends > 0)
    }

    fn count(&mut self, key: TurnKey, by: i32) {
        *self.0.entry(key).or_default() += by;
    }

    /// `key` is over, whatever its own ends say.
    fn close(&mut self, key: TurnKey) {
        let ends = self.0.entry(key).or_default();
        *ends = (*ends).max(1);
    }
}

/// What a turn's end did, which [`TurnLedger::end`] returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum End {
    /// The agent's work ends, and the turn it had open is over, whichever
    /// turn the end names.
    Applied,
    /// The agent's work ends, and the turn's start went unseen (a late attach)
    /// while no turn of its slot was open, so it was the current turn and what no
    /// turn scoped was its.
    StartUnseen,
    /// The turn is over, a replay or an older turn's end, or another turn is
    /// open on [`Brackets::Split`]: it ends only what runs in the turn it names.
    Stale,
    /// A hook sent the agent on past it, which was heard first: it ends nothing.
    Overruled,
}

/// What a turn's end closes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Closing<'a> {
    /// The turn the end names.
    turn: Option<&'a TurnKey>,
    /// The agent's turns, where it ends the one running.
    ends: Option<&'a Ends>,
    /// It also closes what no turn scoped: it names none, or its start went
    /// unseen.
    turnless: bool,
}

impl Closing<'_> {
    /// Whether it closes what belongs to `turns`, or, for `None`, what no turn
    /// scoped.
    pub(crate) fn closes(&self, turns: Option<&CallTurns>) -> bool {
        let over = |t| self.ends.is_some_and(|ends| ends.over(t));
        match turns {
            None => self.turnless,
            Some(CallTurns { runs: Some(t), .. }) => Some(t) == self.turn || over(t),
            Some(CallTurns { own, runs: None }) => Some(own) == self.turn || over(own),
        }
    }
}

/// The turns a call or a request belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallTurns {
    /// The one its wire names, else the open one: a request binds the calls of
    /// the same one.
    pub(crate) own: TurnKey,
    /// The one seen to run it, whose end ends it. `None` once its own turn is
    /// over with no sign of the next, and whichever ends next ends it: codex
    /// starts one on another agent's message, which fires no prompt hook
    /// (`codex-rs/core/src/tasks/mod.rs:489-496`,
    /// `codex-rs/core/src/hook_runtime.rs:824-826` at rust-v0.180.0).
    pub(crate) runs: Option<TurnKey>,
}

impl CallTurns {
    /// Of what belongs to `turn` and runs in it.
    pub(crate) fn of(turn: &TurnKey) -> Self {
        Self {
            own: turn.clone(),
            runs: Some(turn.clone()),
        }
    }
}

/// Every agent's turns.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct TurnLedger {
    open: HashMap<AgentId, TurnKey>,
    ends: HashMap<AgentId, Ends>,
    /// The newest position each agent's ordered stream has named, start or
    /// end: what is older belongs to a turn already over.
    newest: HashMap<AgentId, TurnKey>,
    /// The turn each agent's hooks last named ([`AgentEvent::TurnNamed`]),
    /// which may run ahead of its transcript's brackets.
    ///
    /// [`AgentEvent::TurnNamed`]: crate::AgentEvent::TurnNamed
    named: HashMap<AgentId, TurnKey>,
    /// The turns whose approvals each agent's CLI decides itself
    /// ([`Resolution::Reviewer`]): several, since a codex cell can ask under
    /// the turn that started it after that turn is over
    /// (`codex-rs/core/src/tools/code_mode/delegate.rs:47-51` at rust-v0.180.0).
    ///
    /// [`Resolution::Reviewer`]: crate::source::Resolution::Reviewer
    reviewed: HashMap<AgentId, HashSet<TurnKey>>,
}

impl TurnLedger {
    /// How many entries it keeps.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        let Self {
            open,
            ends,
            newest,
            named,
            reviewed,
        } = self;
        let ends = ends.values().map(|ends| ends.0.len()).sum::<usize>();
        let reviewed = reviewed.values().map(HashSet::len).sum::<usize>();
        open.len() + ends + newest.len() + named.len() + reviewed
    }

    /// Whether a start of `id`'s turn `key` opens it, not [`Start::Stale`].
    pub(crate) fn opens(&self, id: AgentId, key: &TurnKey) -> bool {
        !self.is_closed(id, key) && !self.is_older_than_newest(id, key)
    }

    /// `id`'s turn `key` started.
    pub(crate) fn start(&mut self, id: AgentId, key: TurnKey) -> Start {
        // An in-order stream never goes back to an older position.
        if !self.opens(id, &key) {
            self.close(id, key);
            return Start::Stale;
        }
        self.note_newest(id, &key);
        let superseded = self
            .open
            .insert(id, key.clone())
            .filter(|prev| *prev != key);
        if let Some(prev) = &superseded {
            self.close(id, prev.clone());
        }
        Start::Opened { superseded }
    }

    /// A hook sent `id` on past an end of its turn `key`, heard or still to come.
    pub(crate) fn send_on(&mut self, id: AgentId, key: TurnKey) -> Start {
        self.ends.entry(id).or_default().count(key.clone(), -1);
        self.start(id, key)
    }

    /// `id`'s turn `key` ended, its brackets arriving as `brackets`; `None` is
    /// an end naming no turn, which ends whatever is open.
    pub(crate) fn end(&mut self, id: AgentId, key: Option<&TurnKey>, brackets: Brackets) -> End {
        let Some(key) = key else {
            if let Some(open) = self.open.remove(&id) {
                self.close(id, open);
            }
            return End::Applied;
        };
        let was_over = self.is_closed(id, key);
        self.ends.entry(id).or_default().count(key.clone(), 1);
        if was_over {
            return End::Stale;
        }
        if !self.is_closed(id, key) {
            return End::Overruled;
        }
        let older = self.is_older_than_newest(id, key);
        self.note_newest(id, key);
        match self.open.remove(&id) {
            Some(open) if open == *key => End::Applied,
            // A position before the open turn's is a turn already over.
            Some(open) if key.newer_than(&open) == Some(false) => {
                self.open.insert(id, open);
                End::Stale
            }
            // The stream is in order, so another turn's end proves the open
            // one ended.
            Some(open) if brackets == Brackets::OneStream => {
                self.close(id, open);
                End::Applied
            }
            // This end may lag the open turn's start, which rode the other
            // transport.
            Some(open) => {
                self.open.insert(id, open);
                End::Stale
            }
            None if older => End::Stale,
            None => End::StartUnseen,
        }
    }

    /// What the end of `id`'s `turn` closes: `end` is what [`Self::end`] did, or
    /// [`End::Applied`] for a turn another's start superseded.
    pub(crate) fn closing<'a>(
        &'a self,
        id: &AgentId,
        turn: Option<&'a TurnKey>,
        end: End,
    ) -> Closing<'a> {
        let (turn, ends, turnless) = match end {
            End::Applied => (turn, self.ends.get(id), turn.is_none()),
            End::StartUnseen => (turn, self.ends.get(id), true),
            End::Stale => (turn, None, false),
            End::Overruled => (None, None, false),
        };
        Closing {
            turn,
            ends,
            turnless,
        }
    }

    /// `id`'s open turn.
    pub(crate) fn open(&self, id: &AgentId) -> Option<&TurnKey> {
        self.open.get(id)
    }

    /// `id`'s hooks named its turn `key`, kept only if a start of it
    /// [`opens`](Self::opens) it: a hook delivered past its turn's end names
    /// nothing.
    pub(crate) fn name(&mut self, id: AgentId, key: TurnKey) {
        if self.opens(id, &key) {
            self.named.insert(id, key);
        }
    }

    /// The turn `id`'s hooks last named, while a start of it still
    /// [`opens`](Self::opens) it.
    pub(crate) fn named(&self, id: &AgentId) -> Option<&TurnKey> {
        self.named.get(id).filter(|key| self.opens(*id, key))
    }

    /// The turns of what `id`'s wire puts in its turn `wire`, or in none.
    pub(crate) fn place(&self, id: &AgentId, wire: Option<&TurnKey>) -> Option<CallTurns> {
        let open = self.open(id);
        let Some(wire) = wire else {
            return open.map(CallTurns::of);
        };
        // A codex cell's call names the turn that started the cell
        // (`codex-rs/core/src/tools/code_mode/delegate.rs:47-51`), but is
        // dispatched only while a turn samples
        // (`codex-rs/core/src/session/turn.rs:2112-2116`), which holds its
        // approval (`codex-rs/core/src/session/mod.rs:3861-3888`) and drops it
        // at its end (`codex-rs/core/src/session/input_queue.rs:486-492`), all
        // at rust-v0.180.0. So one that began runs in the turn the hooks named
        // or the transcript opened since.
        let began = open == Some(wire) || self.is_closed(*id, wire);
        let runs = if began {
            self.named(id).or(open)
        } else {
            Some(wire)
        };
        Some(CallTurns {
            own: wire.clone(),
            runs: runs.cloned(),
        })
    }

    /// `id`'s CLI decides the approvals of its turn `key` itself.
    pub(crate) fn review(&mut self, id: AgentId, key: TurnKey) {
        self.reviewed.entry(id).or_default().insert(key);
    }

    /// Whether `id`'s CLI decides the approvals of its turn `key` itself.
    pub(crate) fn is_reviewed(&self, id: &AgentId, key: &TurnKey) -> bool {
        self.reviewed.get(id).is_some_and(|keys| keys.contains(key))
    }

    /// The slot went, or revived: the life's turns are over, so its open turn
    /// closes. Closed turns, reviewed ones, the newest position and a named turn
    /// still to open stay until [`Self::retain`] drops the slot, so a revived
    /// slot refuses the dead life's late brackets and keeps what its hooks or
    /// its transcript said of a turn first.
    pub(crate) fn end_life(&mut self, id: AgentId) {
        if let Some(open) = self.open.remove(&id) {
            self.close(id, open);
        }
    }

    /// Keep the turns of the agents `keep` names.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&AgentId) -> bool) {
        self.open.retain(|id, _| keep(id));
        self.ends.retain(|id, _| keep(id));
        self.newest.retain(|id, _| keep(id));
        self.named.retain(|id, _| keep(id));
        self.reviewed.retain(|id, _| keep(id));
    }

    fn close(&mut self, id: AgentId, key: TurnKey) {
        self.ends.entry(id).or_default().close(key);
    }

    fn is_closed(&self, id: AgentId, key: &TurnKey) -> bool {
        self.ends.get(&id).is_some_and(|ends| ends.over(key))
    }

    fn is_older_than_newest(&self, id: AgentId, key: &TurnKey) -> bool {
        self.newest
            .get(&id)
            .is_some_and(|newest| newest.newer_than(key) == Some(true))
    }

    /// Only an ordered position is kept: an opaque id names no newest.
    fn note_newest(&mut self, id: AgentId, key: &TurnKey) {
        let newer = self
            .newest
            .get(&id)
            .is_none_or(|newest| key.newer_than(newest) == Some(true));
        if matches!(key, TurnKey::Seq(_)) && newer {
            self.newest.insert(id, key.clone());
        }
    }
}

/// The turn-axis oracle over one `Seq` stream: its open turn is its newest
/// start, unless that or a newer turn has ended.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct SeqOracle {
    newest_start: Option<u64>,
    newest_end: Option<u64>,
    newest_ended: bool,
}

#[cfg(test)]
impl SeqOracle {
    pub(crate) fn start(&mut self, k: u64) {
        if self.newest_start.is_none_or(|m| k > m) {
            self.newest_start = Some(k);
            self.newest_ended = self.newest_end.is_some_and(|e| e >= k);
        }
    }

    /// `None` is an end naming no turn.
    pub(crate) fn end(&mut self, k: Option<u64>) {
        match k {
            Some(k) => {
                self.newest_end = self.newest_end.max(Some(k));
                self.newest_ended |= self.newest_start.is_some_and(|m| k >= m);
            }
            None => self.newest_ended = true,
        }
    }

    pub(crate) fn open(&self) -> Option<TurnKey> {
        self.newest_start
            .filter(|_| !self.newest_ended)
            .map(TurnKey::Seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn id() -> AgentId {
        AgentId::from_parts("codex", "s")
    }

    fn key(k: &str) -> TurnKey {
        TurnKey::Id(k.into())
    }

    #[test]
    fn a_turn_opens_and_its_own_end_applies() {
        let mut turns = TurnLedger::default();
        assert_eq!(
            turns.start(id(), key("a")),
            Start::Opened { superseded: None }
        );
        assert_eq!(turns.open(&id()), Some(&key("a")));
        assert_eq!(
            turns.end(id(), Some(&key("a")), Brackets::OneStream),
            End::Applied
        );
        assert_eq!(turns.open(&id()), None);
    }

    #[test]
    fn a_start_of_another_turn_supersedes_the_open_one() {
        let mut turns = TurnLedger::default();
        turns.start(id(), key("a"));
        assert_eq!(
            turns.start(id(), key("b")),
            Start::Opened {
                superseded: Some(key("a"))
            }
        );
        assert_eq!(
            turns.start(id(), key("a")),
            Start::Stale,
            "the superseded turn closed"
        );
        assert_eq!(
            turns.start(id(), key("b")),
            Start::Opened { superseded: None },
            "a repeated start of the open turn changes nothing"
        );
    }

    #[test]
    fn an_end_of_another_turn_on_one_stream_implies_the_open_one_ended() {
        let mut turns = TurnLedger::default();
        turns.start(id(), key("a"));
        assert_eq!(
            turns.end(id(), Some(&key("b")), Brackets::OneStream),
            End::Applied
        );
        assert_eq!(turns.open(&id()), None);
        assert_eq!(turns.start(id(), key("a")), Start::Stale);
    }

    #[test]
    fn an_end_of_an_unseen_turn_on_split_brackets_leaves_the_open_turn_open() {
        let mut turns = TurnLedger::default();
        turns.start(id(), key("b"));
        assert_eq!(
            turns.end(id(), Some(&key("a")), Brackets::Split),
            End::Stale
        );
        assert_eq!(turns.open(&id()), Some(&key("b")));
        assert_eq!(
            turns.start(id(), key("a")),
            Start::Stale,
            "its own turn closed"
        );
    }

    #[test]
    fn an_end_with_no_turn_open_applies_once() {
        let mut turns = TurnLedger::default();
        assert_eq!(
            turns.end(id(), Some(&key("a")), Brackets::OneStream),
            End::StartUnseen,
            "the stream's current turn"
        );
        assert_eq!(
            turns.end(id(), Some(&key("a")), Brackets::OneStream),
            End::Stale
        );
        assert_eq!(turns.start(id(), key("a")), Start::Stale);
    }

    #[test]
    fn a_replayed_end_of_a_closed_turn_leaves_the_open_one() {
        let mut turns = TurnLedger::default();
        turns.start(id(), key("a"));
        turns.end(id(), Some(&key("a")), Brackets::OneStream);
        turns.start(id(), key("b"));
        assert_eq!(
            turns.end(id(), Some(&key("a")), Brackets::OneStream),
            End::Stale
        );
        assert_eq!(turns.open(&id()), Some(&key("b")));
    }

    #[test]
    fn an_end_naming_no_turn_ends_the_open_one() {
        let mut turns = TurnLedger::default();
        assert_eq!(turns.end(id(), None, Brackets::OneStream), End::Applied);
        turns.start(id(), key("a"));
        assert_eq!(turns.end(id(), None, Brackets::OneStream), End::Applied);
        assert_eq!(turns.start(id(), key("a")), Start::Stale);
    }

    /// An end and the word that a hook sent the agent on past it come on two
    /// transports, in no order.
    #[test]
    fn a_turn_sent_on_is_over_once_its_ends_outnumber_the_times_it_was() {
        let (ends, sent_on) = ('e', 's');
        for (heard, over) in [
            ("es", false),
            ("se", false),
            ("ese", true),
            ("see", true),
            ("ees", true),
            ("eses", false),
            ("sees", false),
            ("esese", true),
        ] {
            let mut turns = TurnLedger::default();
            turns.start(id(), key("a"));
            for word in heard.chars() {
                if word == ends {
                    turns.end(id(), Some(&key("a")), Brackets::Split);
                } else {
                    assert_eq!(word, sent_on);
                    turns.send_on(id(), key("a"));
                }
            }
            let open = (!over).then(|| key("a"));
            assert_eq!(turns.open(&id()), open.as_ref(), "{heard}");
            let next = turns.start(id(), key("b"));
            assert_eq!(next, Start::Opened { superseded: open }, "{heard}");
            assert_eq!(turns.start(id(), key("a")), Start::Stale, "{heard}");
        }
    }

    #[test]
    fn a_closed_turn_refuses_its_replay_until_its_slot_goes() {
        let mut turns = TurnLedger::default();
        turns.start(id(), key("a"));
        turns.end(id(), Some(&key("a")), Brackets::OneStream);
        turns.start(id(), key("b"));
        assert_eq!(turns.start(id(), key("a")), Start::Stale);
        turns.end_life(id());
        assert_eq!(turns.open(&id()), None);
        assert_eq!(
            turns.start(id(), key("a")),
            Start::Stale,
            "a revive keeps it"
        );
        assert_eq!(
            turns.end(id(), Some(&key("b")), Brackets::Split),
            End::Stale,
            "and closes the turn the old life left open"
        );
        turns.retain(|_| false);
        assert_eq!(
            turns.start(id(), key("a")),
            Start::Opened { superseded: None },
            "it goes with its slot"
        );
    }

    #[test]
    fn a_seq_start_older_than_the_newest_is_stale_and_closes() {
        let mut turns = TurnLedger::default();
        turns.start(id(), TurnKey::Seq(5));
        assert_eq!(turns.start(id(), TurnKey::Seq(3)), Start::Stale);
        assert_eq!(turns.open(&id()), Some(&TurnKey::Seq(5)));
        assert!(turns.is_closed(id(), &TurnKey::Seq(3)));
    }

    #[test]
    fn a_seq_turn_open_at_a_revive_never_restarts() {
        let mut turns = TurnLedger::default();
        turns.start(id(), TurnKey::Seq(5));
        assert_eq!(
            turns.start(id(), TurnKey::Seq(5)),
            Start::Opened { superseded: None },
            "a repeated start of the open turn changes nothing"
        );
        turns.end_life(id());
        assert_eq!(turns.start(id(), TurnKey::Seq(5)), Start::Stale);
        assert_eq!(turns.open(&id()), None);
    }

    #[test]
    fn a_seq_end_older_than_the_open_turn_is_closed_only() {
        let mut turns = TurnLedger::default();
        turns.start(id(), TurnKey::Seq(5));
        assert_eq!(
            turns.end(id(), Some(&TurnKey::Seq(3)), Brackets::OneStream),
            End::Stale
        );
        assert_eq!(turns.open(&id()), Some(&TurnKey::Seq(5)));
        assert_eq!(turns.start(id(), TurnKey::Seq(3)), Start::Stale);
    }

    #[test]
    fn a_seq_end_newer_than_the_open_turn_ends_it_and_every_older_start() {
        let mut turns = TurnLedger::default();
        turns.start(id(), TurnKey::Seq(5));
        assert_eq!(
            turns.end(id(), Some(&TurnKey::Seq(7)), Brackets::OneStream),
            End::Applied
        );
        assert_eq!(turns.start(id(), TurnKey::Seq(6)), Start::Stale);
        assert_eq!(turns.open(&id()), None);
    }

    #[test]
    fn a_seq_end_older_than_the_newest_with_no_turn_open_is_closed_only() {
        let mut turns = TurnLedger::default();
        turns.start(id(), TurnKey::Seq(5));
        turns.end(id(), Some(&TurnKey::Seq(5)), Brackets::OneStream);
        assert_eq!(
            turns.end(id(), Some(&TurnKey::Seq(3)), Brackets::OneStream),
            End::Stale
        );
        assert_eq!(
            turns.end(id(), Some(&TurnKey::Seq(9)), Brackets::OneStream),
            End::StartUnseen,
            "a newer turn"
        );
    }

    #[test]
    fn the_newest_position_outlives_a_revive_and_goes_with_the_slot() {
        let mut turns = TurnLedger::default();
        turns.start(id(), TurnKey::Seq(5));
        turns.end_life(id());
        assert_eq!(
            turns.start(id(), TurnKey::Seq(3)),
            Start::Stale,
            "a revived session's stream goes on where it was"
        );
        turns.retain(|_| false);
        assert_eq!(
            turns.start(id(), TurnKey::Seq(4)),
            Start::Opened { superseded: None }
        );
    }

    #[test]
    fn a_named_turn_supersedes_nothing() {
        let mut turns = TurnLedger::default();
        turns.start(id(), key("a"));
        turns.name(id(), key("b"));
        assert_eq!(turns.named(&id()), Some(&key("b")));
        assert_eq!(turns.open(&id()), Some(&key("a")), "the open turn closed");
        assert_eq!(
            turns.end(id(), Some(&key("a")), Brackets::OneStream),
            End::Applied,
            "the open turn's own end no longer applies"
        );
        turns.name(id(), key("a"));
        assert_eq!(
            turns.named(&id()),
            Some(&key("b")),
            "a closed turn's late name replaced the named turn"
        );
        assert_eq!(
            turns.start(id(), key("b")),
            Start::Opened { superseded: None },
            "the named turn closed"
        );
        turns.end_life(id());
        assert_eq!(turns.named(&id()), None, "a closed turn stayed named");
        turns.name(id(), key("c"));
        turns.retain(|_| false);
        assert_eq!(turns.named(&id()), None, "the named turn outlived its slot");
    }

    /// The transcript alone opens a turn that fires no prompt hook.
    #[test]
    fn a_cells_call_runs_in_the_turn_the_transcript_opened_since() {
        let mut turns = TurnLedger::default();
        turns.start(id(), key("a"));
        turns.end(id(), Some(&key("a")), Brackets::Split);
        turns.start(id(), key("b"));
        let call = CallTurns {
            own: key("a"),
            runs: Some(key("b")),
        };
        assert_eq!(turns.place(&id(), Some(&key("a"))), Some(call));
    }

    /// A hook can land before its turn's start is read.
    #[test]
    fn a_call_ahead_of_its_turns_start_runs_in_that_turn() {
        let mut turns = TurnLedger::default();
        turns.start(id(), key("a"));
        let b = key("b");
        assert_eq!(turns.place(&id(), Some(&b)), Some(CallTurns::of(&b)));
    }

    #[test]
    fn a_reviewed_turn_outlives_a_revive_and_goes_with_the_slot() {
        let mut turns = TurnLedger::default();
        turns.review(id(), key("a"));
        turns.end_life(id());
        assert!(turns.is_reviewed(&id(), &key("a")), "a revive keeps it");
        turns.retain(|_| false);
        assert!(!turns.is_reviewed(&id(), &key("a")), "it outlived its slot");
    }

    #[derive(Clone, Debug)]
    enum Op {
        Start(u8),
        End(Option<u8>),
    }

    fn op() -> impl Strategy<Value = Op> {
        prop_oneof![
            (0u8..4).prop_map(Op::Start),
            proptest::option::of(0u8..4).prop_map(Op::End),
        ]
    }

    proptest! {
        /// Over any bracket sequence of opaque ids: an open turn is never a
        /// closed one, a turn leaves `open` only into `closed`, an end closes
        /// its own turn, and an open turn closes only by its own end, an end
        /// naming no turn, another turn's start, or, on one stream, another
        /// turn's end.
        #[test]
        fn the_ledger_never_reopens_or_loses_a_turn(
            ops in proptest::collection::vec(op(), 0..32),
            one_stream in any::<bool>(),
        ) {
            let brackets = if one_stream { Brackets::OneStream } else { Brackets::Split };
            let mut turns = TurnLedger::default();
            for op in ops {
                let before = turns.open(&id()).cloned();
                match op {
                    Op::Start(k) => {
                        let outcome = turns.start(id(), key(&k.to_string()));
                        if outcome == Start::Stale {
                            prop_assert_eq!(turns.open(&id()).cloned(), before.clone());
                        }
                    }
                    Op::End(None) => {
                        turns.end(id(), None, brackets);
                        prop_assert_eq!(turns.open(&id()), None);
                    }
                    Op::End(Some(k)) => {
                        let k = key(&k.to_string());
                        let replay = turns.is_closed(id(), &k);
                        turns.end(id(), Some(&k), brackets);
                        prop_assert!(turns.is_closed(id(), &k));
                        let open = turns.open(&id()).cloned();
                        let another = before.as_ref() != Some(&k);
                        if replay || (another && brackets == Brackets::Split) {
                            prop_assert_eq!(open, before.clone());
                        } else {
                            prop_assert_eq!(open, None);
                        }
                    }
                }
                if let Some(open) = turns.open(&id()) {
                    prop_assert!(!turns.is_closed(id(), open));
                }
                if let Some(prev) = before
                    && turns.open(&id()) != Some(&prev)
                {
                    prop_assert!(turns.is_closed(id(), &prev));
                }
            }
        }

        #[test]
        fn a_seq_streams_open_turn_is_its_newest_unended_start(ops in proptest::collection::vec(op(), 0..32)) {
            let mut turns = TurnLedger::default();
            let mut oracle = SeqOracle::default();
            for op in ops {
                match op {
                    Op::Start(k) => {
                        let k = u64::from(k);
                        turns.start(id(), TurnKey::Seq(k));
                        oracle.start(k);
                    }
                    Op::End(k) => {
                        let k = k.map(u64::from);
                        turns.end(id(), k.map(TurnKey::Seq).as_ref(), Brackets::OneStream);
                        oracle.end(k);
                    }
                }
                prop_assert_eq!(turns.open(&id()).cloned(), oracle.open());
            }
        }
    }
}
