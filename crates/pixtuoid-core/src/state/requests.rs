//! The agents' open user-action requests (a slot's `RequiresAction`), a record
//! for each raise but a repeat that names nothing, with the two rules every event
//! meets them through: which of the call ledger's pending calls a raise holds on
//! (its tool's, or the sole one by deduction) where it has no id to wait under,
//! and `answered_by`, which event answers it.

use std::collections::HashMap;
use std::sync::Arc;

use crate::AgentId;
use crate::source::{Resolution, Transport};
use crate::state::TurnKey;
use crate::state::calls::{CallLedger, PendingCall};
use crate::state::turns::{CallTurns, Closing};

/// An event as a request's resolution reads it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Seen<'a> {
    /// A call started, on this transport.
    Start(Transport),
    /// A call or a question ended: the id it names, or `None` where its wire
    /// names none (`source/reasonix.rs`'s).
    End(Option<&'a str>),
    TurnEnd(Closing<'a>),
    /// A Task's end that drained it.
    Drained(&'a str),
    /// An answer that ends no item.
    Resolved(&'a Resolution),
    /// An unnamed child's event, dropped while its parent's Tasks are in
    /// flight: the child resumed.
    ChildResumed(&'a CallLedger),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Raise<'a> {
    /// The id it waits under: its call's, or its own. Where the wire gives none,
    /// the call its [`Asker`](crate::source::Asker) finds.
    pub(crate) id: Option<&'a str>,
    /// The tool the wire names.
    pub(crate) tool_name: Option<&'a str>,
    /// Its own turn and the one that runs it, where
    /// [`TurnLedger::place`](super::turns::TurnLedger::place) puts it.
    pub(crate) turns: Option<&'a CallTurns>,
    pub(crate) from: Transport,
    /// The call that dispatched the one it names, or that the question it names
    /// is about, when the wire names it.
    pub(crate) parent: Option<&'a str>,
    /// The CLI's own reviewer may decide it.
    pub(crate) reviewer_may_decide: bool,
    /// It is an elicitation whose wire gives it no id.
    pub(crate) elicitation: bool,
    /// The [`UserActionRequest`](crate::AgentEvent::UserActionRequest)'s.
    pub(crate) reason: Option<&'a str>,
}

/// What a raise holds on, its members, by the strongest key it has.
#[derive(Debug, Clone, PartialEq)]
enum Binding {
    /// The id it waits under.
    Id {
        id: Arc<str>,
        /// The call that dispatched it, or that it asks about, whose end ends it
        /// too: omp closes an interrupted eval's nested requests with the eval's
        /// tool result alone (`session/tool-approval-records.ts:30-36` at v19.1.0),
        /// and opencode an interrupted question with nothing of its own
        /// (<https://github.com/anomalyco/opencode/blob/v2.6.6/packages/core/src/permission.ts#L369-L377>).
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
    /// The sole pending call, if there is one, by deduction.
    Deduced {
        call: Option<Arc<str>>,
        raised_on: Transport,
    },
}

/// A raise no event answered yet.
#[derive(Debug, Clone, PartialEq)]
struct ActionRequest {
    binding: Binding,
    turns: Option<CallTurns>,
    reviewer_may_decide: bool,
    elicitation: bool,
    reason: Option<Arc<str>>,
}

impl ActionRequest {
    fn members(&self) -> &[Arc<str>] {
        match &self.binding {
            Binding::Id { id, .. } => std::slice::from_ref(id),
            Binding::Tool { calls, .. } => calls,
            Binding::Deduced { call, .. } => call.as_slice(),
        }
    }

    fn has_id(&self) -> bool {
        matches!(self.binding, Binding::Id { .. })
    }

    /// Takes the pending call `p` in where the tool it names binds it.
    fn join(&mut self, p: &PendingCall<'_>) {
        if let Binding::Tool { name, calls } = &mut self.binding
            && p.tool_name == Some(name.as_ref())
            && p.is_own(self.turns.as_ref().map(|t| &t.own))
        {
            calls.push(Arc::clone(p.call));
        }
    }

    /// Lets go of `call`, which ended: whether that ends the request. The last
    /// member's end means the prompt was answered, which a parallel call's does
    /// not.
    fn release(&mut self, call: &str) -> bool {
        match &mut self.binding {
            Binding::Id { id, parent } => **id == *call || parent.as_deref() == Some(call),
            Binding::Tool { calls, .. } => {
                let held = calls.len();
                calls.retain(|c| **c != *call);
                calls.len() < held && calls.is_empty()
            }
            Binding::Deduced { call: held, .. } => held.take_if(|c| **c == *call).is_some(),
        }
    }

    /// Whether `seen` answers it, one of `id`'s. It lets go of a call that
    /// ended either way.
    fn answered_by(&mut self, id: &AgentId, seen: Seen<'_>) -> bool {
        let is_own = |k: &TurnKey| self.turns.as_ref().is_some_and(|t| t.own == *k);
        match seen {
            // Where it holds on no call and none can join, a start on the
            // transport that raised it, its call's first there or one naming no
            // call, is the agent working again. Any other takes none: a member's
            // own start answers nothing, and an approval resumes by its own fact.
            // The other transport's copy of a queued call can land while the
            // human still decides (#951).
            Seen::Start(on) => {
                matches!(self.binding, Binding::Deduced { call: None, raised_on } if raised_on == on)
            }
            Seen::End(Some(c)) => self.release(c),
            // A subagent's return takes its Task off the request that holds it,
            // and answers that request only where it waits under an id (#152).
            Seen::Drained(task) => {
                let ends = self.release(task);
                ends && self.has_id()
            }
            // Reasonix: its prompt and its tool's end both name no call.
            Seen::End(None) => !self.has_id(),
            Seen::TurnEnd(closing) => closing.closes(self.turns.as_ref()),
            Seen::Resolved(Resolution::Approved(c)) => {
                matches!(&self.binding, Binding::Id { id, .. } if **id == **c)
            }
            Seen::Resolved(Resolution::Turn(k)) => is_own(k),
            Seen::Resolved(Resolution::Reviewer(k)) => self.reviewer_may_decide && is_own(k),
            Seen::Resolved(Resolution::Answered) => !self.elicitation,
            // The reducer turns it into its dispatch's `Approved`.
            Seen::Resolved(Resolution::SubagentStarted) => false,
            Seen::Resolved(Resolution::Elicitation) => self.elicitation,
            // The child resumed, unless it holds on the parent's own call.
            Seen::ChildResumed(calls) => {
                (self.members().iter()).all(|c| calls.is_task_in_flight(id, c))
            }
        }
    }
}

/// Every agent's open requests, oldest first. An agent waits while it has any,
/// and its slot's `RequiresAction` gives the newest one's reason.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct ActionRequests {
    open: HashMap<AgentId, Vec<ActionRequest>>,
}

impl ActionRequests {
    /// Whether `id` waits.
    pub(crate) fn contains(&self, id: &AgentId) -> bool {
        self.open.contains_key(id)
    }

    /// What the newest of `id`'s requests asks.
    pub(crate) fn reason(&self, id: &AgentId) -> Option<Arc<str>> {
        self.open.get(id)?.last()?.reason.clone()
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
        let reason = raise.reason.map(Arc::from);
        let binding = match (raise.id, raise.tool_name) {
            (Some(wait), _) => Binding::Id {
                id: Arc::from(wait),
                parent: raise.parent.map(Arc::from),
            },
            (None, Some(name)) => Binding::Tool {
                name: Arc::from(name),
                calls: Vec::new(),
            },
            (None, None) => {
                // Claude Code's `Notification` repeats the prompt its
                // `PermissionRequest` raised, and alone has its text
                // (`claude_code/fixtures/permission-hermetic`). Kept, it would
                // wait past that prompt's answer, for the agent's next start.
                if !raise.elicitation
                    && let Some(prompt) = open.iter_mut().rfind(|req| !req.elicitation)
                {
                    prompt.reason = reason;
                    return;
                }
                // Deduced, so it draws only from the calls seen on its transport:
                // the other's copy of a queued call can land while the human still
                // decides (#951).
                let own = raise.turns.map(|t| &t.own);
                let mut seen_here = calls.pending_in(&id, own).filter(|p| p.seen_on(raise.from));
                let first = seen_here.next();
                let sole = first.filter(|_| seen_here.next().is_none());
                Binding::Deduced {
                    call: sole.map(|p| Arc::clone(p.call)),
                    raised_on: raise.from,
                }
            }
        };
        let mut req = ActionRequest {
            binding,
            turns: raise.turns.cloned(),
            reviewer_may_decide: raise.reviewer_may_decide,
            elicitation: raise.elicitation,
            reason,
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

    /// Whether `seen` ends `id`'s wait: each request it answers goes, but a
    /// [`Resolution::Elicitation`] takes the oldest alone.
    pub(crate) fn answer(&mut self, id: AgentId, seen: Seen<'_>) -> bool {
        let Some(open) = self.open.get_mut(&id) else {
            return false;
        };
        if matches!(seen, Seen::Resolved(Resolution::Elicitation)) {
            if let Some(oldest) = open.iter_mut().position(|req| req.answered_by(&id, seen)) {
                open.remove(oldest);
            }
        } else {
            open.retain_mut(|req| !req.answered_by(&id, seen));
        }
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
    use crate::state::turns::{Brackets, End, TurnLedger};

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

    /// An agent's calls and its requests.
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
            id: call,
            tool_name,
            turns: None,
            from,
            parent: None,
            reviewer_may_decide: false,
            elicitation: false,
            reason: None,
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
    fn a_raise_naming_nothing_holds_on_the_sole_pending_call_of_its_turn() {
        let mut agent = Agent::default();
        for (call, t) in [("a", "t1"), ("c", "t0")] {
            agent.pre_use_in((call, None, HOOK), Some(&turn(t)));
        }
        let t1 = CallTurns::of(&turn("t1"));
        agent.raise(Raise {
            turns: Some(&t1),
            ..raise(None, None, HOOK)
        });
        assert_eq!(agent.members(), ["a"]);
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
            "a raise with no key holds no other call"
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
        let (keyless, tool) = (raise(None, None, HOOK), raise(None, Some("Bash"), HOOK));
        let named = raise(Some("a"), Some("Bash"), HOOK);
        for (first, second) in [
            (tool, keyless),
            (tool, tool),
            (named, named),
            (tool, named),
            (named, tool),
        ] {
            let calls = vec![("a", Some("Bash"), HOOK), ("b", Some("Read"), HOOK)];
            let mut agent = raised(calls, first);
            agent.raise(second);
            assert!(
                agent.reqs.answer(id(), Seen::End(Some("a"))),
                "{first:?}, then {second:?}"
            );
        }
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

    /// The end of `turn`, on the ledger it reached.
    struct Ended {
        turns: TurnLedger,
        turn: Option<TurnKey>,
        end: End,
    }

    /// `turn` ends once each of `starts` started, in order.
    fn ended(starts: &[&TurnKey], turn: Option<&TurnKey>) -> Ended {
        let mut turns = TurnLedger::default();
        for start in starts {
            turns.start(id(), TurnKey::clone(start));
        }
        let end = turns.end(id(), turn, Brackets::OneStream);
        let turn = turn.cloned();
        Ended { turns, turn, end }
    }

    impl Ended {
        /// `turn`'s end comes next, with no start ahead of it.
        fn then(mut self, turn: &TurnKey) -> Self {
            self.end = self.turns.end(id(), Some(turn), Brackets::OneStream);
            self.turn = Some(turn.clone());
            self
        }

        fn seen(&self) -> Seen<'_> {
            Seen::TurnEnd(self.turns.closing(&id(), self.turn.as_ref(), self.end))
        }
    }

    #[test]
    fn answered_by_holds_each_rule() {
        let none = CallLedger::default();
        let tasks = raised_over_a_task(raise(None, None, HOOK)).calls;
        let (t1, t2) = (turn("t1"), turn("t2"));
        let named = || raised(vec![], raise(Some("x"), None, HOOK));
        let bound = || raised(vec![("x", None, HOOK)], raise(None, None, HOOK));
        let keyless = || raised(vec![], raise(None, None, HOOK));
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
        let own = ended(&[&t1], Some(&t1));
        let other = ended(&[&t2], Some(&t2));
        let next = ended(&[&t1, &t2], Some(&t2));
        let unseen = ended(&[], Some(&t1));
        let next_unseen = ended(&[&t1], Some(&t1)).then(&t2);
        let replayed = ended(&[&t1], Some(&t1)).then(&t1);
        let (first, second) = (TurnKey::Seq(1), TurnKey::Seq(2));
        let late = ended(&[&second], Some(&first));
        let in_first = CallTurns::of(&first);
        let past = CallTurns {
            own: t1.clone(),
            runs: None,
        };
        let unnamed = ended(&[&t1], None);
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
                keyless(),
                Seen::Start(HOOK),
                true,
            ),
            (
                "a keyless request, the other transport's start",
                keyless(),
                Seen::Start(JSONL),
                false,
            ),
            (
                "a request waiting on its tool",
                scoped(),
                Seen::Start(HOOK),
                false,
            ),
            ("a member's end", named(), Seen::End(Some("x")), true),
            ("a non-member's end", named(), Seen::End(Some("y")), false),
            ("a bound member's end", bound(), Seen::End(Some("x")), true),
            (
                "another call's end, before its tool's own call is known",
                raised(vec![], raise(None, Some("Bash"), HOOK)),
                Seen::End(Some("y")),
                false,
            ),
            (
                "the end of one of its tool's two calls",
                raised(
                    vec![("x", Some("Bash"), HOOK), ("y", Some("Bash"), HOOK)],
                    raise(None, Some("Bash"), HOOK),
                ),
                Seen::End(Some("x")),
                false,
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
                Seen::End(Some("p")),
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
                "an answer naming nothing, a call named",
                named(),
                Seen::Resolved(&Resolution::Answered),
                true,
            ),
            (
                "an answer naming nothing, nothing named",
                keyless(),
                Seen::Resolved(&Resolution::Answered),
                true,
            ),
            (
                "an id-less end, nothing named",
                bound(),
                Seen::End(None),
                true,
            ),
            (
                "an id-less end, a call named",
                named(),
                Seen::End(None),
                false,
            ),
            ("its turn's end", scoped(), own.seen(), true),
            ("another turn's end", scoped(), other.seen(), false),
            (
                "the end of the turn running once its turn is over",
                scoped(),
                next.seen(),
                true,
            ),
            (
                "a turnless request, the end of a turn that started",
                bound(),
                own.seen(),
                false,
            ),
            (
                "a turnless request, the end of a turn whose start went unseen",
                bound(),
                unseen.seen(),
                true,
            ),
            (
                "its turn's end, read past a later turn's start",
                raised(
                    vec![],
                    Raise {
                        turns: Some(&in_first),
                        ..raise(Some("x"), None, HOOK)
                    },
                ),
                late.seen(),
                true,
            ),
            (
                "a turnless request, the replay of a turn's end",
                bound(),
                replayed.seen(),
                false,
            ),
            (
                "a request past its turn, the end of a turn whose start went unseen",
                raised(
                    vec![],
                    Raise {
                        turns: Some(&past),
                        ..raise(Some("x"), None, HOOK)
                    },
                ),
                next_unseen.seen(),
                true,
            ),
            ("an end naming no turn", named(), unnamed.seen(), true),
            (
                "a named request, the end of a Task it does not name",
                named(),
                Seen::Drained("y"),
                false,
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
                "a child under a keyless prompt",
                keyless(),
                Seen::ChildResumed(&none),
                true,
            ),
        ] {
            assert_eq!(agent.resolves(seen), want, "{what}");
        }
        assert!(
            !ActionRequests::default().answer(id(), unnamed.seen()),
            "no request, nothing to answer"
        );
    }

    #[test]
    fn a_raise_for_another_turn_replaces_the_standing_ones() {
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
            "the same turn's raise stands beside it"
        );
        agent.raise(scoped("xm", &in_m));
        assert_eq!(agent.members(), ["xm"]);
        assert!(!agent.resolves(ended(&[&n], Some(&n)).seen()));
        assert!(agent.resolves(ended(&[&m], Some(&m)).seen()));
    }

    #[test]
    fn only_the_last_requests_answer_ends_the_wait() {
        let mut agent = raised(vec![], raise(Some("x"), None, HOOK));
        agent.raise(raise(Some("y"), None, HOOK));
        let reqs = &mut agent.reqs;
        let x = Resolution::Approved("x".into());
        assert!(!reqs.answer(id(), Seen::Resolved(&x)), "y still waits");
        assert_eq!(agent.members(), ["y"], "x's approval retired it");
        let reqs = &mut agent.reqs;
        assert!(!reqs.answer(id(), Seen::End(Some("z"))));
        assert!(reqs.answer(id(), Seen::End(Some("y"))), "a denial");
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
        assert!(!agent.reqs.answer(id(), Seen::End(Some("p"))), "x waits");
        assert_eq!(agent.members(), ["x"], "p's end retired n");
        let mut agent = raised(vec![], nested);
        assert!(agent.reqs.answer(id(), Seen::End(Some("p"))));
        assert!(!agent.reqs.contains(&id()));
    }

    #[test]
    fn a_drained_member_bound_by_deduction_answers_nothing() {
        let mut agent = raised_over_a_task(raise(None, None, HOOK));
        assert_eq!(agent.members(), ["task"], "premise: bound by deduction");
        assert!(!agent.reqs.answer(id(), Seen::Drained("task")));
        assert!(agent.reqs.contains(&id()), "#152: the request is kept");
    }

    #[test]
    fn a_start_answers_a_deduced_wait_whose_task_drained() {
        let mut agent = raised_over_a_task(raise(None, None, HOOK));
        agent.reqs.answer(id(), Seen::Drained("task"));
        assert!(agent.reqs.start(id(), HOOK));
    }

    #[test]
    fn a_resumed_child_closes_its_parents_request_only_while_it_waits() {
        let mut agent = raised_over_a_task(raise(None, None, HOOK));
        let resumed = Seen::ChildResumed(&agent.calls);
        assert!(agent.reqs.answer(id(), resumed));
        assert!(!agent.reqs.contains(&id()));
        assert!(!agent.reqs.answer(id(), resumed));
    }
}
