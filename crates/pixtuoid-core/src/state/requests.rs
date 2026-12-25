//! The agents' open user-action requests (a slot's `RequiresAction`), a record
//! for each raise, with the two rules every event meets them through: which of
//! the call ledger's pending calls a raise holds on (the call it names, its
//! tool's, or the sole one by deduction), and `answered_by`, which event answers
//! it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::AgentId;
use crate::source::{Resolution, Transport};
use crate::state::TurnKey;
use crate::state::calls::{CallLedger, PendingCall};
use crate::state::turns::CallTurns;

/// What an end names.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Ended<'a> {
    /// A named end: a call's id, or a form's (opencode).
    Call(&'a str),
    /// A tool end naming no call: its wire carries none (Reasonix's
    /// PostToolUse).
    Unnamed,
    /// A turn's end: the turn it names, if any, the agent's closed turns where
    /// it ends the one running, and whether it also ends what no turn scoped:
    /// it names none, or its start went unseen.
    Turn {
        turn: Option<&'a TurnKey>,
        closed: Option<&'a HashSet<TurnKey>>,
        turnless: bool,
    },
}

impl Ended<'_> {
    /// Whether it ends what belongs to `turns`, or, for `None`, what no turn
    /// scoped.
    pub(crate) fn closes(&self, turns: Option<&CallTurns>) -> bool {
        let Ended::Turn {
            turn,
            closed,
            turnless,
        } = self
        else {
            return false;
        };
        let over = |t| closed.is_some_and(|closed| closed.contains(t));
        match turns {
            None => *turnless,
            Some(CallTurns { runs: Some(t), .. }) => Some(t) == *turn || over(t),
            Some(CallTurns { own, runs: None }) => over(own),
        }
    }
}

/// An event as a request's resolution reads it.
#[derive(Clone, Copy, Debug)]
enum Seen<'a> {
    /// A call started, on this transport.
    Start(Transport),
    /// An end, and the transport it arrived on.
    End(Ended<'a>, Transport),
    /// A Task's end that drained it.
    Drained(&'a str),
    Resolved(&'a Resolution),
    /// An unnamed child's event, dropped while its parent's Tasks are in
    /// flight: the child resumed.
    ChildResumed(&'a CallLedger),
}

/// A raise as the wire gives it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Raise<'a> {
    /// The call the wire names.
    pub(crate) call: Option<&'a str>,
    /// The tool the wire names.
    pub(crate) tool_name: Option<&'a str>,
    pub(crate) turns: Option<&'a CallTurns>,
    pub(crate) from: Transport,
    /// The call that dispatched the one it names, when the wire names it.
    pub(crate) parent: Option<&'a str>,
    /// The CLI's own reviewer may decide it.
    pub(crate) reviewer_may_decide: bool,
}

/// The calls a raise holds on, its members, by the strongest key its wire gives.
#[derive(Debug, Clone)]
enum Key {
    /// The call it names.
    Call {
        call: Arc<str>,
        /// The call that dispatched it, whose end ends it too: omp closes an
        /// interrupted eval's nested requests with the eval's tool result alone
        /// (`session/tool-approval-records.ts:30-36` at v19.1.0).
        parent: Option<Arc<str>>,
    },
    /// The pending calls, in its own turn, of the tool it names: neither Claude
    /// Code's hooks nor codex's rewrite a tool's name. Claude Code's may replace
    /// a call's input alone
    /// (<https://code.claude.com/docs/en/hooks#pretooluse-decision-control>,
    /// <https://code.claude.com/docs/en/hooks#permissionrequest-decision-control>),
    /// and codex's outputs name no tool
    /// (`codex-rs/hooks/schema/generated/pre-tool-use.command.output.schema.json:12-43`,
    /// `permission-request.command.output.schema.json:12-40` at rust-v0.171.0).
    Tool {
        name: Arc<str>,
        calls: Vec<Arc<str>>,
    },
    /// None: the sole pending call, if there is one.
    Bare(Option<Arc<str>>),
}

/// A raise no event answered yet.
#[derive(Debug, Clone)]
struct ActionRequest {
    key: Key,
    turns: Option<CallTurns>,
    raised_on: Transport,
    reviewer_may_decide: bool,
}

impl ActionRequest {
    fn members(&self) -> &[Arc<str>] {
        match &self.key {
            Key::Call { call, .. } => std::slice::from_ref(call),
            Key::Tool { calls, .. } => calls,
            Key::Bare(call) => call.as_slice(),
        }
    }

    fn names_its_call(&self) -> bool {
        matches!(self.key, Key::Call { .. })
    }

    /// Takes the pending call `p` in where the tool it names binds it.
    fn join(&mut self, p: &PendingCall<'_>) {
        if let Key::Tool { name, calls } = &mut self.key
            && p.tool_name == Some(name.as_ref())
            && p.own == self.turns.as_ref().map(|t| &t.own)
            && !calls.contains(p.call)
        {
            calls.push(Arc::clone(p.call));
        }
    }

    /// Lets go of `call`, which ended: whether that ends the request. The last
    /// member's end means the prompt was answered, which a parallel call's does
    /// not.
    fn release(&mut self, call: &str) -> bool {
        match &mut self.key {
            Key::Call {
                call: named,
                parent,
            } => **named == *call || parent.as_deref() == Some(call),
            Key::Tool { calls, .. } => {
                let held = calls.len();
                calls.retain(|c| **c != *call);
                calls.len() < held && calls.is_empty()
            }
            Key::Bare(held) => held.take_if(|c| **c == *call).is_some(),
        }
    }

    /// Whether `seen` answers it, one of `id`'s. It lets go of a call that
    /// ended either way.
    fn answered_by(&mut self, id: &AgentId, seen: Seen<'_>) -> bool {
        let is_own = |k: &TurnKey| self.turns.as_ref().is_some_and(|t| t.own == *k);
        match seen {
            // With no key to bind it by, a start on the transport that raised it,
            // its call's first there or one naming no call, is the agent working
            // again. Any other takes none: a member's own start answers nothing,
            // and an approval resumes by its own fact. The other transport's copy
            // of a queued call can land while the human still decides (#951).
            Seen::Start(on) => matches!(self.key, Key::Bare(None)) && on == self.raised_on,
            Seen::End(Ended::Call(c), _) => self.release(c),
            // A subagent returning leaves its request, but answers no prompt a
            // deduction bound it to (#152).
            Seen::Drained(task) => {
                let ends = self.release(task);
                ends && self.names_its_call()
            }
            // Reasonix: its prompt and its tool's end both name no call.
            Seen::End(Ended::Unnamed, from) => from == Transport::Hook && !self.names_its_call(),
            Seen::End(ended @ Ended::Turn { .. }, _) => ended.closes(self.turns.as_ref()),
            Seen::Resolved(Resolution::Approved(c)) => {
                matches!(&self.key, Key::Call { call, .. } if **call == **c)
            }
            Seen::Resolved(Resolution::Turn(k)) => is_own(k),
            Seen::Resolved(Resolution::Reviewer(k)) => self.reviewer_may_decide && is_own(k),
            // The child resumed, unless it holds on the parent's own call.
            Seen::ChildResumed(calls) => {
                (self.members().iter()).all(|c| calls.is_task_in_flight(id, c))
            }
        }
    }
}

/// Every agent's open requests. An agent waits while it has an entry, which its
/// slot's `RequiresAction` shows: until an event answers the last of them, or
/// the slot goes.
#[derive(Debug, Default, Clone)]
pub(crate) struct ActionRequests {
    open: HashMap<AgentId, Vec<ActionRequest>>,
}

impl ActionRequests {
    /// Whether `id` waits.
    pub(crate) fn contains(&self, id: &AgentId) -> bool {
        self.open.contains_key(id)
    }

    /// `id` raised a request over `calls`.
    pub(crate) fn raise(&mut self, id: AgentId, raise: Raise<'_>, calls: &CallLedger) {
        let open = self.open.entry(id).or_default();
        // A thread runs one turn at a time, so what another turn was seen to
        // run is over.
        if let Some(runs) = raise.turns.and_then(|t| t.runs.as_ref()) {
            open.retain(|req| {
                (req.turns.as_ref().and_then(|t| t.runs.as_ref()))
                    .is_none_or(|standing| standing == runs)
            });
        }
        let key = match (raise.call, raise.tool_name) {
            (Some(call), _) => Key::Call {
                call: Arc::from(call),
                parent: raise.parent.map(Arc::from),
            },
            (None, Some(name)) => Key::Tool {
                name: Arc::from(name),
                calls: Vec::new(),
            },
            // Claude Code's `Notification` repeats the prompt its
            // `PermissionRequest` raised (`claude_code/fixtures/permission-hermetic`).
            // Kept, it would wait past that prompt's answer, for the agent's next
            // start.
            (None, None) if !open.is_empty() => return,
            // A deduction, not a key, so it draws only from the calls seen on
            // its transport: the other's copy of a queued call can land while
            // the human still decides (#951).
            (None, None) => {
                let own = raise.turns.map(|t| &t.own);
                let mut seen_here = calls.pending_in(&id, own).filter(|p| p.seen_on(raise.from));
                let first = seen_here.next();
                let sole = first.filter(|_| seen_here.next().is_none());
                Key::Bare(sole.map(|p| Arc::clone(p.call)))
            }
        };
        let mut req = ActionRequest {
            key,
            turns: raise.turns.cloned(),
            raised_on: raise.from,
            reviewer_may_decide: raise.reviewer_may_decide,
        };
        calls.pending(&id).for_each(|p| req.join(&p));
        open.push(req);
    }

    /// A pre-use or start registered `call` pending: the requests naming its
    /// tool bind it now, so a pre-use delivered after its request still joins
    /// (#242).
    pub(crate) fn join(&mut self, id: AgentId, call: &str, calls: &CallLedger) {
        if let Some(open) = self.open.get_mut(&id)
            && let Some(p) = calls.pending(&id).find(|p| **p.call == *call)
        {
            open.iter_mut().for_each(|req| req.join(&p));
        }
    }

    /// Whether `seen` answers the last of `id`'s requests: each it answers goes.
    fn answer(&mut self, id: AgentId, seen: Seen<'_>) -> bool {
        let Some(open) = self.open.get_mut(&id) else {
            return false;
        };
        open.retain_mut(|req| !req.answered_by(&id, seen));
        let none_left = open.is_empty();
        if none_left {
            self.open.remove(&id);
        }
        none_left
    }

    /// A start on `on` that raised its call's record, its call's first start
    /// there, or one naming no call: whether the slot runs it, else it only
    /// counts.
    pub(crate) fn start(&mut self, id: AgentId, on: Transport) -> bool {
        !self.contains(&id) || self.answer(id, Seen::Start(on))
    }

    /// An end on `from`: whether it answers the last standing request.
    pub(crate) fn end(&mut self, id: AgentId, ended: Ended<'_>, from: Transport) -> bool {
        self.answer(id, Seen::End(ended, from))
    }

    /// A drained Task's end, as [`Self::end`].
    pub(crate) fn drained(&mut self, id: AgentId, task: &str) -> bool {
        self.answer(id, Seen::Drained(task))
    }

    /// An answer that ends no item: whether it answers the last standing
    /// request.
    pub(crate) fn resolved(&mut self, id: AgentId, by: &Resolution) -> bool {
        self.answer(id, Seen::Resolved(by))
    }

    /// An unnamed child's event dropped while `id`'s Tasks in `calls` are in
    /// flight: whether it answers the last standing request.
    pub(crate) fn child_resumed(&mut self, id: AgentId, calls: &CallLedger) -> bool {
        self.answer(id, Seen::ChildResumed(calls))
    }

    pub(crate) fn is_member(&self, id: &AgentId, call: &str) -> bool {
        let open = self.open.get(id).into_iter().flatten();
        open.flat_map(ActionRequest::members).any(|c| **c == *call)
    }

    /// The slot's life ended, by its removal or a resurrect in place: its
    /// requests with it.
    pub(crate) fn end_life(&mut self, id: &AgentId) {
        self.open.remove(id);
    }

    /// How many requests stand.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.open.values().map(Vec::len).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::ToolDetail;
    use crate::state::calls::Fact;

    const HOOK: Transport = Transport::Hook;
    const JSONL: Transport = Transport::Jsonl;

    fn id() -> AgentId {
        AgentId::from_parts("claude-code", "s")
    }

    fn turn(k: &str) -> TurnKey {
        TurnKey::Id(k.into())
    }

    /// A pre-use of a call on a transport, naming its tool where it says one.
    type PreUse = (&'static str, Option<&'static str>, Transport);

    /// An agent's calls and its request.
    #[derive(Default)]
    struct Agent {
        calls: CallLedger,
        reqs: ActionRequests,
    }

    impl Agent {
        /// `call`'s pre-use, in `turn`.
        fn pre_use_in(&mut self, (call, tool_name, on): PreUse, turn: Option<&TurnKey>) {
            let fact = Fact::PreUse { tool_name };
            self.calls
                .observe(id(), call, fact, on, turn.map(CallTurns::of));
            self.reqs.join(id(), call, &self.calls);
        }

        fn pre_use(&mut self, pre_use: PreUse) {
            self.pre_use_in(pre_use, None);
        }

        /// `call`'s start on `on`, showing `detail`.
        fn start(&mut self, call: &str, detail: Option<&ToolDetail>, on: Transport) {
            let fact = Fact::Start { copy: None, detail };
            self.calls.observe(id(), call, fact, on, None);
            self.reqs.join(id(), call, &self.calls);
        }

        fn raise(&mut self, r: Raise<'_>) {
            self.reqs.raise(id(), r, &self.calls);
        }

        fn members(&self) -> Vec<&str> {
            let open = self.reqs.open[&id()].iter();
            open.flat_map(ActionRequest::members)
                .map(|call| &**call)
                .collect()
        }

        fn resolves(&self, seen: Seen<'_>) -> bool {
            self.reqs.clone().answer(id(), seen)
        }
    }

    fn raise(
        call: Option<&'static str>,
        tool_name: Option<&'static str>,
        from: Transport,
    ) -> Raise<'static> {
        Raise {
            call,
            tool_name,
            turns: None,
            from,
            parent: None,
            reviewer_may_decide: false,
        }
    }

    /// A standing request raised over `pre_uses`.
    fn raised(pre_uses: Vec<PreUse>, r: Raise<'_>) -> Agent {
        let mut agent = Agent::default();
        for p in pre_uses {
            agent.pre_use(p);
        }
        agent.raise(r);
        agent
    }

    /// A standing request raised over a dispatched Task.
    fn raised_over_a_task(r: Raise<'_>) -> Agent {
        let mut agent = Agent::default();
        agent.start("task", Some(&ToolDetail::Task), HOOK);
        agent.raise(r);
        agent
    }

    #[test]
    fn bind_takes_the_strongest_key_the_wire_gives() {
        let two = || vec![("a", Some("Bash"), HOOK), ("b", Some("Read"), HOOK)];
        for (what, pre_uses, r, want) in [
            (
                "a named call",
                two(),
                raise(Some("x"), Some("Bash"), HOOK),
                vec!["x"],
            ),
            (
                "the tool name",
                two(),
                raise(None, Some("Bash"), HOOK),
                vec!["a"],
            ),
            (
                "the sole pending call",
                vec![("a", None, HOOK), ("j", None, JSONL)],
                raise(None, None, HOOK),
                vec!["a"],
            ),
            (
                "none: two pending, no key",
                two(),
                raise(None, None, HOOK),
                vec![],
            ),
            (
                "none: a name no pending call has",
                two(),
                raise(None, Some("Edit"), HOOK),
                vec![],
            ),
        ] {
            assert_eq!(raised(pre_uses, r).members(), want, "{what}");
        }
    }

    /// A tool's name binds its pending calls on either transport, as a call's
    /// id binds its call.
    #[test]
    fn a_raise_naming_a_tool_binds_its_calls_whichever_transport_saw_them() {
        let agent = raised(
            vec![("a", Some("Bash"), JSONL)],
            raise(None, Some("Bash"), HOOK),
        );
        assert_eq!(agent.members(), ["a"], "a raise after its call");
        let mut agent = raised(vec![], raise(None, Some("Bash"), HOOK));
        agent.pre_use(("a", Some("Bash"), JSONL));
        assert_eq!(agent.members(), ["a"], "a pre-use after its raise");
    }

    #[test]
    fn a_raise_naming_a_tool_binds_every_pending_call_of_it_in_its_turn() {
        let mut agent = Agent::default();
        for (call, t) in [("a", "t1"), ("b", "t1"), ("c", "t0")] {
            agent.pre_use_in((call, Some("Bash"), HOOK), Some(&turn(t)));
        }
        let t1 = CallTurns::of(&turn("t1"));
        agent.raise(Raise {
            turns: Some(&t1),
            ..raise(None, Some("Bash"), HOOK)
        });
        assert_eq!(agent.members(), ["a", "b"]);
    }

    #[test]
    fn a_pre_use_delivered_after_its_request_joins_it() {
        let mut agent = raised(vec![], raise(None, Some("Bash"), HOOK));
        agent.pre_use(("other", Some("Read"), HOOK));
        agent.pre_use(("a", Some("Bash"), HOOK));
        assert_eq!(agent.members(), ["a"]);
        assert!(
            !agent.reqs.start(id(), HOOK),
            "a request naming its tool takes no start"
        );
    }

    #[test]
    fn a_re_raise_keeps_the_first_raise_and_adds_only_its_own_key() {
        let mut agent = raised(
            vec![("a", None, HOOK), ("j", None, JSONL)],
            raise(None, None, HOOK),
        );
        agent.raise(raise(None, None, JSONL));
        assert_eq!(
            agent.members(),
            ["a"],
            "a raise with no key changes nothing"
        );
        assert_eq!(
            agent.reqs.open[&id()][0].raised_on,
            HOOK,
            "and keeps the transport that raised it"
        );
        agent.raise(raise(Some("y"), None, HOOK));
        assert_eq!(agent.members(), ["a", "y"]);
        agent.pre_use(("e", Some("Edit"), HOOK));
        agent.raise(raise(None, Some("Edit"), HOOK));
        assert_eq!(agent.members(), ["a", "y", "e"]);
        agent.raise(raise(None, Some("Bash"), HOOK));
        agent.pre_use(("f", Some("Edit"), HOOK));
        assert_eq!(
            agent.members(),
            ["a", "y", "e", "f"],
            "each raise's tool stays a key"
        );
    }

    /// Claude Code's `Notification` repeats the prompt its `PermissionRequest`
    /// raised (`claude_code/fixtures/permission-hermetic`), and codex can ask
    /// twice for one call, the second time to run it outside the sandbox
    /// (<https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/core/src/tools/orchestrator.rs#L445-L503>).
    #[test]
    fn a_second_signal_for_a_waiting_call_adds_no_wait() {
        let (bare, tool) = (raise(None, None, HOOK), raise(None, Some("Bash"), HOOK));
        let named = raise(Some("a"), Some("Bash"), HOOK);
        for (first, second) in [
            (tool, bare),
            (tool, tool),
            (named, named),
            (tool, named),
            (named, tool),
        ] {
            let calls = vec![("a", Some("Bash"), HOOK), ("b", Some("Read"), HOOK)];
            let mut agent = raised(calls, first);
            agent.raise(second);
            assert!(
                agent.reqs.end(id(), Ended::Call("a"), HOOK),
                "{first:?}, then {second:?}"
            );
        }
    }

    /// Claude Code's form names no call (`elicitation_dialog`), and with two
    /// pending none is deduced.
    #[test]
    fn a_wait_naming_nothing_outlasts_another_calls_prompt() {
        let calls = vec![("a", Some("Bash"), HOOK), ("b", Some("mcp__x"), HOOK)];
        let mut agent = raised(calls, raise(None, None, HOOK));
        agent.raise(raise(None, Some("Bash"), HOOK));
        assert!(!agent.reqs.end(id(), Ended::Call("a"), HOOK));
        assert!(agent.reqs.start(id(), HOOK));
    }

    /// A raise naming its call binds that call alone, whichever side of it
    /// another call of its tool lands.
    #[test]
    fn a_raise_naming_its_call_binds_no_other_call_of_its_tool() {
        let mut agent = raised(
            vec![("y", Some("Bash"), HOOK)],
            raise(Some("x"), Some("Bash"), HOOK),
        );
        agent.pre_use(("z", Some("Bash"), HOOK));
        assert_eq!(agent.members(), ["x"]);
    }

    /// A re-raise's tool binds its calls whichever side of the re-raise their
    /// pre-use lands (#242), after a first raise for another tool or for none.
    #[test]
    fn a_re_raises_tool_binds_its_calls_whichever_side_of_it_their_pre_use_lands() {
        let edit = ("e", Some("Edit"), HOOK);
        for first in [raise(None, None, HOOK), raise(None, Some("Bash"), HOOK)] {
            let mut early = raised(vec![edit, ("j", None, HOOK)], first);
            early.raise(raise(None, Some("Edit"), HOOK));
            let mut late = raised(vec![], first);
            late.raise(raise(None, Some("Edit"), HOOK));
            late.pre_use(edit);
            for (side, agent) in [("before", early), ("after", late)] {
                assert_eq!(agent.members(), ["e"], "{first:?}, a pre-use {side} it");
            }
        }
    }

    fn turn_end(k: Option<&TurnKey>) -> Ended<'_> {
        Ended::Turn {
            turn: k,
            closed: None,
            turnless: k.is_none(),
        }
    }

    #[test]
    fn resolves_holds_each_rule() {
        let none = CallLedger::default();
        let tasks = raised_over_a_task(raise(None, None, HOOK)).calls;
        let (t1, t2) = (turn("t1"), turn("t2"));
        let named = || raised(vec![], raise(Some("x"), None, HOOK));
        let bound = || raised(vec![("x", None, HOOK)], raise(None, None, HOOK));
        let keyless = |from| raised(vec![], raise(None, None, from));
        let turns = CallTurns::of(&t1);
        let scoped = || {
            let mut agent = Agent::default();
            agent.raise(Raise {
                turns: Some(&turns),
                ..raise(None, Some("Bash"), HOOK)
            });
            agent
        };
        let approved = Resolution::Approved("x".into());
        let stopped = Resolution::Turn(t1.clone());
        let closed = HashSet::from([t1.clone(), t2.clone()]);
        for (what, agent, seen, want) in [
            (
                "a named member's approval",
                named(),
                Seen::Resolved(&approved),
                true,
            ),
            (
                "a bound member's approval",
                bound(),
                Seen::Resolved(&approved),
                false,
            ),
            (
                "a named request, a start",
                named(),
                Seen::Start(HOOK),
                false,
            ),
            (
                "a bound request, a start",
                bound(),
                Seen::Start(HOOK),
                false,
            ),
            (
                "a keyless request, its transport's start",
                keyless(HOOK),
                Seen::Start(HOOK),
                true,
            ),
            (
                "a keyless request, the other transport's start",
                keyless(HOOK),
                Seen::Start(JSONL),
                false,
            ),
            (
                "a request waiting on its tool",
                scoped(),
                Seen::Start(HOOK),
                false,
            ),
            (
                "a member's end, either channel",
                named(),
                Seen::End(Ended::Call("x"), JSONL),
                true,
            ),
            (
                "a non-member's end",
                named(),
                Seen::End(Ended::Call("y"), HOOK),
                false,
            ),
            (
                "a bound member's end",
                bound(),
                Seen::End(Ended::Call("x"), HOOK),
                true,
            ),
            (
                "the end of the call that dispatched a member",
                raised(
                    vec![],
                    Raise {
                        parent: Some("p"),
                        ..raise(Some("n"), None, HOOK)
                    },
                ),
                Seen::End(Ended::Call("p"), JSONL),
                true,
            ),
            ("its turn's stop", scoped(), Seen::Resolved(&stopped), true),
            (
                "a turnless request's stop",
                bound(),
                Seen::Resolved(&stopped),
                false,
            ),
            (
                "an id-less hook end, nothing named",
                bound(),
                Seen::End(Ended::Unnamed, HOOK),
                true,
            ),
            (
                "an id-less hook end, a call named",
                named(),
                Seen::End(Ended::Unnamed, HOOK),
                false,
            ),
            (
                "an id-less transcript end",
                keyless(JSONL),
                Seen::End(Ended::Unnamed, JSONL),
                false,
            ),
            (
                "its turn's end",
                scoped(),
                Seen::End(turn_end(Some(&t1)), JSONL),
                true,
            ),
            (
                "another turn's end",
                scoped(),
                Seen::End(turn_end(Some(&t2)), HOOK),
                false,
            ),
            (
                "the end of the turn running once its turn is over",
                scoped(),
                Seen::End(
                    Ended::Turn {
                        turn: Some(&t2),
                        closed: Some(&closed),
                        turnless: false,
                    },
                    JSONL,
                ),
                true,
            ),
            (
                "a turnless request, a keyed end",
                bound(),
                Seen::End(turn_end(Some(&t1)), HOOK),
                false,
            ),
            (
                "a turnless request, the end of a turn whose start went unseen",
                bound(),
                Seen::End(
                    Ended::Turn {
                        turn: Some(&t1),
                        closed: None,
                        turnless: true,
                    },
                    HOOK,
                ),
                true,
            ),
            (
                "a hook turn end",
                named(),
                Seen::End(turn_end(None), HOOK),
                true,
            ),
            (
                "a transcript turn end, hook-raised",
                keyless(HOOK),
                Seen::End(turn_end(None), JSONL),
                true,
            ),
            (
                "a child under its Task's prompt",
                raised_over_a_task(raise(None, None, HOOK)),
                Seen::ChildResumed(&tasks),
                true,
            ),
            (
                "a child past its parent's own call",
                bound(),
                Seen::ChildResumed(&tasks),
                false,
            ),
            (
                "a child under a bare prompt",
                keyless(HOOK),
                Seen::ChildResumed(&none),
                true,
            ),
        ] {
            assert_eq!(agent.resolves(seen), want, "{what}");
        }
        assert!(
            !ActionRequests::default().answer(id(), Seen::End(turn_end(None), HOOK)),
            "no request, nothing to answer"
        );
    }

    #[test]
    fn a_raise_for_another_turn_replaces_the_standing_request() {
        let (n, m) = (turn("n"), turn("m"));
        let (in_n, in_m) = (CallTurns::of(&n), CallTurns::of(&m));
        let scoped = |call, turns| Raise {
            turns: Some(turns),
            ..raise(Some(call), None, HOOK)
        };
        let mut agent = Agent::default();
        agent.raise(scoped("xn", &in_n));
        agent.raise(scoped("xn2", &in_n));
        assert_eq!(
            agent.members(),
            ["xn", "xn2"],
            "the same turn's raise joins"
        );
        agent.raise(scoped("xm", &in_m));
        assert_eq!(agent.members(), ["xm"]);
        assert!(!agent.resolves(Seen::End(turn_end(Some(&n)), JSONL)));
        assert!(agent.resolves(Seen::End(turn_end(Some(&m)), JSONL)));
    }

    #[test]
    fn only_the_last_member_answers() {
        let mut agent = raised(vec![], raise(Some("x"), None, HOOK));
        agent.raise(raise(Some("y"), None, HOOK));
        let reqs = &mut agent.reqs;
        let x = Resolution::Approved("x".into());
        assert!(!reqs.resolved(id(), &x), "y still waits");
        assert_eq!(agent.members(), ["y"], "x's approval retired it");
        let reqs = &mut agent.reqs;
        assert!(!reqs.end(id(), Ended::Call("z"), HOOK));
        assert!(reqs.end(id(), Ended::Call("y"), JSONL), "a denial");
        assert!(!reqs.contains(&id()));
    }

    #[test]
    fn a_calls_end_answers_for_the_calls_it_dispatched() {
        let nested = Raise {
            parent: Some("p"),
            ..raise(Some("n"), None, JSONL)
        };
        let mut agent = raised(vec![], nested);
        agent.raise(raise(Some("x"), None, JSONL));
        assert!(!agent.reqs.end(id(), Ended::Call("p"), JSONL), "x waits");
        assert_eq!(agent.members(), ["x"], "p's end retired n");
        let mut agent = raised(vec![], nested);
        assert!(agent.reqs.end(id(), Ended::Call("p"), JSONL));
        assert!(!agent.reqs.contains(&id()));
    }

    #[test]
    fn a_drained_member_bound_by_deduction_answers_nothing() {
        let mut agent = raised_over_a_task(raise(None, None, HOOK));
        assert_eq!(agent.members(), ["task"], "premise: bound by deduction");
        assert!(!agent.reqs.drained(id(), "task"));
        assert!(agent.reqs.contains(&id()), "#152: the request is kept");
    }

    #[test]
    fn a_start_answers_a_deduced_wait_whose_task_drained() {
        let mut agent = raised_over_a_task(raise(None, None, HOOK));
        agent.reqs.drained(id(), "task");
        assert!(agent.reqs.start(id(), HOOK));
    }

    #[test]
    fn a_resumed_child_closes_its_parents_request_only_while_it_waits() {
        let mut agent = raised_over_a_task(raise(None, None, HOOK));
        assert!(agent.reqs.child_resumed(id(), &agent.calls));
        assert!(!agent.reqs.contains(&id()));
        assert!(!agent.reqs.child_resumed(id(), &agent.calls));
    }
}
