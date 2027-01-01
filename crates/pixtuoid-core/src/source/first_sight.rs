//! A transcript's first sight: the [`Registration`] the JSONL watcher sends,
//! what of its read still follows ([`past_registration`]), and the lifecycle
//! verdict on when it registers again. The harness runs the same code, and a
//! wasm-clean build has neither caller.

#[cfg(feature = "native")]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::AgentId;
use crate::source::AgentEvent;
use crate::source::decoder::detect_parent_id;
use crate::source::registry::{cwd_extractor_for, parent_extractor_for};

/// What a path's first sight still holds. Absent = never registered (new, gated
/// at EOF, or head still undecided), or fully retired by an exit un-claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Sight {
    /// Registered as its reads last resolved it: a read [`Sight::registers`]
    /// admits, sidecar lines alone aside, re-registers it, so a slot the reducer
    /// forgot comes back.
    Claimed(Registration),
    /// Its session ended: the last lifecycle evidence of a read is its end. The
    /// path stays KNOWN, so the watcher's re-vouch won't replay it however live
    /// the probe says the (still-open) transcript is. It keeps the claim a resume
    /// starts from, `None` while no read has started at the file's top.
    Ended(Option<Registration>),
    /// Its opening bytes hold no session to show (`decoder::HeadVerdict::Refuses`), so
    /// no read of it registers, however much is appended. Only the watcher keeps
    /// a refusal: the offline walk never lists the file.
    #[cfg(feature = "native")]
    Refused,
}

impl Sight {
    /// Whether a read after `prev` registers its session: a first sight does, a
    /// seen one only when the read `lives`, so a trailer flushed after its end line
    /// registers nothing. A read whose `verdict` is
    /// its end registers only live and holding life, walking in and out as a short
    /// hook session does, so its work counts toward Today; a replay of it never.
    pub(crate) fn registers(
        prev: Option<&Self>,
        lives: bool,
        verdict: Option<Life>,
        replays: bool,
    ) -> bool {
        (lives || prev.is_none()) && (verdict != Some(Life::Ended) || (lives && !replays))
    }

    /// What its reads resolved of its session, while it is at work or over.
    pub(crate) fn claim(self) -> Option<Registration> {
        match self {
            Self::Claimed(claim) => Some(claim),
            Self::Ended(claim) => claim,
            #[cfg(feature = "native")]
            Self::Refused => None,
        }
    }

    /// Fold `life`, one life of `read`, and the read's `folder_fields` into
    /// `sight`, and return what to send ahead of it: the registration when it
    /// [registers](SessionRead::registers), else the folder they are the first to
    /// name of a claimed session. `first` is asked for the claim when no read has
    /// made one.
    pub(crate) fn take_in(
        sight: &mut Option<Self>,
        read: SessionRead,
        life: &[AgentEvent],
        folder_fields: Option<FolderFields>,
        first: impl FnOnce() -> Option<Registration>,
    ) -> (Option<Registration>, Option<AgentEvent>) {
        let claimed = matches!(sight, Some(Self::Claimed(_)));
        let registers = read.registers(sight.as_ref(), life);
        let over = last_life(life, read.own) == Some(Life::Ended)
            || (matches!(sight, Some(Self::Ended(_))) && !registers);
        let mut claim = sight.take().and_then(Self::claim).or_else(first);
        let folder = claim.as_mut().and_then(|claim| {
            let folder = folder_fields.and_then(|fields| claim.place(fields));
            claim.take_in(life);
            folder
        });
        let registration = claim.clone().filter(|_| registers);
        *sight = match claim {
            claim if over => Some(Self::Ended(claim.map(Registration::over))),
            Some(claim) if registers || claimed => Some(Self::Claimed(claim)),
            _ => None,
        };
        (registration, folder.filter(|_| claimed && !registers))
    }
}

/// A read of a session's transcript, as [`Sight`] judges the events it holds.
#[derive(Clone, Copy)]
pub(crate) struct SessionRead {
    pub(crate) own: AgentId,
    /// Whether a line of it shows the session at work: a sidecar line alone does
    /// not.
    pub(crate) shows_activity: bool,
    /// Whether it replays what the transcript already held, rather than what it
    /// gained since the last read ([`AgentEvent::Backlog`]'s `replaying`).
    pub(crate) replays: bool,
}

impl SessionRead {
    /// [`Sight::registers`] for `events` of this read after `prev`, and never where
    /// the read shows no activity.
    pub(crate) fn registers(self, prev: Option<&Sight>, events: &[AgentEvent]) -> bool {
        let verdict = last_life(events, self.own);
        self.shows_activity && Sight::registers(prev, holds_life(events), verdict, self.replays)
    }
}

/// What a path's reads resolved of its session, kept so a re-registration
/// reads nothing again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Registration {
    /// The [`first_sight_start`] its first sight built, in the folder its path
    /// names, else the first a line named, or the last `Cwd` decoded since.
    pub(crate) start: SessionStart,
    /// Whether `start`'s folder is not known to hold the session: it is empty or
    /// the harness's stand-in, or the session has ended since its transcript named
    /// it, and no line has named one since. It still names a desk with no folder,
    /// and moves no other.
    pub(crate) folder_unconfirmed: bool,
    /// The session's own name: the last `Rename` a read decoded for it. `None`
    /// while its path or its folder names it.
    pub(crate) label: Option<String>,
    /// Whether its source's [`MetaFile`](crate::source::decoder::MetaFile) was
    /// read for it, which happens once a claim: a re-registration resends no word of
    /// a life it may have outlived.
    pub(crate) meta_read: bool,
}

/// The fields of the [`AgentEvent::SessionStart`] a registration sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionStart {
    pub(crate) agent_id: AgentId,
    pub(crate) source: String,
    pub(crate) session_id: String,
    pub(crate) cwd: PathBuf,
    pub(crate) parent_id: Option<AgentId>,
}

impl From<SessionStart> for AgentEvent {
    fn from(start: SessionStart) -> Self {
        let SessionStart {
            agent_id,
            source,
            session_id,
            cwd,
            parent_id,
        } = start;
        AgentEvent::SessionStart {
            agent_id,
            source,
            session_id,
            cwd,
            parent_id,
        }
    }
}

impl Registration {
    /// The claim a path makes before any read of it: no name of its own yet, and
    /// its meta file unread.
    pub(crate) fn unread(start: SessionStart, folder_known: bool) -> Self {
        Self {
            start,
            folder_unconfirmed: !folder_known,
            label: None,
            meta_read: false,
        }
    }

    /// This claim once its session has ended: a resume can be in another folder
    /// that no line names. omp resumes a session whose folder is gone in the one
    /// it is launched from
    /// (<https://github.com/can1357/oh-my-pi/blob/v19.9.1/packages/coding-agent/src/main.ts#L957>).
    fn over(self) -> Self {
        Self {
            folder_unconfirmed: true,
            ..self
        }
    }

    /// Take the folder a read's `fields` name, and the parent beside it, when none
    /// is known, and return the folder's event: a Claude Code transcript's first
    /// line names none (`claude_code/fixtures/tool-run-hermetic`), and a read can
    /// end before the one that does.
    fn place(&mut self, fields: FolderFields) -> Option<AgentEvent> {
        if !self.folder_unconfirmed {
            return None;
        }
        let start = &mut self.start;
        start.cwd = fields.cwd;
        start.parent_id =
            (start.parent_id).or_else(|| Some(AgentId::from_parts(&start.source, &fields.parent?)));
        self.folder_unconfirmed = false;
        Some(AgentEvent::Cwd {
            agent_id: start.agent_id,
            cwd: start.cwd.clone(),
        })
    }

    /// Take in what a read `said` of its session since: a rename or a folder.
    pub(crate) fn take_in(&mut self, said: &[AgentEvent]) {
        let own = self.start.agent_id;
        for ev in said.iter().filter(|ev| ev.agent_id() == own) {
            match ev {
                AgentEvent::Rename { label, .. } => self.label = Some(label.clone()),
                AgentEvent::Cwd { cwd, .. } => {
                    self.start.cwd.clone_from(cwd);
                    self.folder_unconfirmed = false;
                }
                _ => {}
            }
        }
    }

    /// Its start, then that start's folder again, when the session is known to
    /// be there still: a hook can have made the slot first, in the folder a `cd`
    /// took Claude Code to
    /// (<https://code.claude.com/docs/en/hooks#reference-scripts-by-path>), which
    /// a start never replaces.
    pub(crate) fn into_events(self) -> impl Iterator<Item = AgentEvent> {
        let SessionStart { agent_id, cwd, .. } = &self.start;
        let folder = (!self.folder_unconfirmed).then(|| AgentEvent::Cwd {
            agent_id: *agent_id,
            cwd: cwd.clone(),
        });
        std::iter::once(self.start.into()).chain(folder)
    }
}

/// The events of `life`, one life of a read, still to send after the read's
/// registration, if it `sends` one.
pub(crate) fn past_registration(
    mut life: Vec<AgentEvent>,
    own: AgentId,
    sends: bool,
) -> Vec<AgentEvent> {
    life.retain(|event| match event {
        _ if event.agent_id() != own => true,
        // A read that sends no registration sends no start of its own, one a
        // decoder bears (`copilot/fixtures/resume-hermetic`) held back as the
        // watcher's is. Where it sends one, the decoder's start alone names
        // an omp child's parent.
        AgentEvent::SessionStart { .. } => sends,
        // The registration said the last folder, and the ones before it
        // would take the desk back through them.
        AgentEvent::Cwd { .. } => !sends,
        _ => true,
    });
    life
}

/// What a decoded event says of its transcript's session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Life {
    /// A start, or a turn's traffic ([`AgentEvent::is_turn_traffic`]), whoever
    /// it names.
    Lives,
    /// An end of the path's own agent: a child's end in its parent's
    /// transcript ends only the child.
    Ended,
}

fn evidence(ev: &AgentEvent, own: AgentId) -> Option<Life> {
    match ev {
        AgentEvent::SessionEnd { .. } if ev.agent_id() == own => Some(Life::Ended),
        _ => lives(ev).then_some(Life::Lives),
    }
}

/// Whether `ev` is [`Life::Lives`] evidence.
fn lives(ev: &AgentEvent) -> bool {
    matches!(ev, AgentEvent::SessionStart { .. }) || ev.is_turn_traffic()
}

/// The session's verdict over `events`, in order: its last evidence, so a start
/// or a turn's traffic after an end is a resume.
pub(crate) fn last_life<'a>(
    events: impl IntoIterator<Item = &'a AgentEvent>,
    own: AgentId,
) -> Option<Life> {
    events.into_iter().filter_map(|ev| evidence(ev, own)).last()
}

/// Every agent `events` name, each with the last [`Life`] evidence of its own
/// events alone: unlike [`last_life`], no other agent's start or turn traffic is
/// life for it. One pass, as a long session can name hundreds of children.
#[cfg(feature = "native")]
pub(crate) fn last_lives(events: &[AgentEvent]) -> BTreeMap<AgentId, Option<Life>> {
    let mut lives = BTreeMap::new();
    for ev in events {
        let own = ev.agent_id();
        let last = lives.entry(own).or_default();
        *last = evidence(ev, own).or(*last);
    }
    lives
}

/// Whether `events` hold any [`Life::Lives`] evidence.
pub(crate) fn holds_life<'a>(events: impl IntoIterator<Item = &'a AgentEvent>) -> bool {
    events.into_iter().any(lives)
}

/// `events` cut into lives, a new one starting at the first [`Life::Lives`]
/// evidence after the session's own end: a read judges each as a read of its
/// own, because the reducer revives an exiting slot only on a start, and a
/// resume (omp's) may write none.
pub(crate) fn each_life(events: Vec<AgentEvent>, own: AgentId) -> Vec<Vec<AgentEvent>> {
    let (mut lives, mut life, mut ended) = (Vec::new(), Vec::new(), false);
    for ev in events {
        match evidence(&ev, own) {
            Some(Life::Ended) => ended = true,
            Some(Life::Lives) if ended => {
                lives.push(std::mem::take(&mut life));
                ended = false;
            }
            _ => {}
        }
        life.push(ev);
    }
    lives.push(life);
    lives
}

/// What the first line of a read to name a folder says of its session.
#[derive(Debug)]
pub(crate) struct FolderFields {
    cwd: PathBuf,
    parent: Option<String>,
}

impl FolderFields {
    /// Keep in `kept` what `line` says, unless a line of the read before it named
    /// a folder, as `source`'s own extractors read it (invariant #3): an if-chain
    /// trying every source's shape against every transcript lets a foreign-shaped
    /// line label a session with a foreign, identity-bearing cwd.
    pub(crate) fn keep_first(kept: &mut Option<Self>, line: &Value, source: &str) {
        if kept.is_none() {
            *kept = cwd_extractor_for(source)(line).map(|cwd| Self {
                cwd,
                parent: parent_extractor_for(source).and_then(|named| named(line)),
            });
        }
    }
}

/// A transcript's session id, as `id_for` keys `path`, and the agent it names:
/// the one derivation its registration and each read's own-agent judgement
/// share, or one session splits into two slots.
pub(crate) fn transcript_session(
    source: &str,
    path: &Path,
    id_for: impl FnOnce(&Path) -> String,
) -> (String, AgentId) {
    let session_id = id_for(path);
    let agent_id = AgentId::from_parts(source, &session_id);
    (session_id, agent_id)
}

/// The [`SessionStart`] a transcript's first sight registers for its
/// [`transcript_session`]; its `subagents/` nesting names the parent before a
/// line does.
pub(crate) fn first_sight_start(
    path: &Path,
    source: &str,
    id_for: impl FnOnce(&Path) -> String,
    cwd: PathBuf,
) -> SessionStart {
    let (session_id, agent_id) = transcript_session(source, path, id_for);
    SessionStart {
        agent_id,
        source: source.to_string(),
        session_id,
        cwd,
        parent_id: detect_parent_id(path, source),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The registration gate: a read that holds no life registers only as a
    /// first sight that does not end; a live read that holds life registers even
    /// when it ends; a replay that ends registers nothing.
    #[test]
    fn a_read_registers_on_life_and_a_replay_never_on_its_end() {
        let ended = Some(Sight::Ended(None));
        let rows = [
            (None, false, None, false, true),
            (None, false, Some(Life::Ended), false, false),
            (None, false, Some(Life::Ended), true, false),
            (ended.clone(), false, None, false, false),
            (ended.clone(), true, Some(Life::Lives), true, true),
            (ended.clone(), true, Some(Life::Ended), false, true),
            (ended, true, Some(Life::Ended), true, false),
            (None, true, Some(Life::Ended), true, false),
        ];
        for (prev, lives, verdict, replays, registers) in rows {
            assert_eq!(
                Sight::registers(prev.as_ref(), lives, verdict, replays),
                registers,
                "{prev:?} {lives} {verdict:?} {replays}"
            );
        }
    }

    /// The lifecycle fold: the last evidence is the verdict, a start or a turn's
    /// traffic is life whoever it names, and only the path's own end is an end.
    #[test]
    fn the_last_lifecycle_evidence_is_the_verdict() {
        let own = AgentId::from_parts("test", "own");
        let child = AgentId::from_parts("test", "child");
        let start = AgentEvent::SessionStart {
            agent_id: own,
            source: "test".into(),
            session_id: "own".into(),
            cwd: PathBuf::from("/repo"),
            parent_id: None,
        };
        let end = |agent_id| AgentEvent::SessionEnd {
            agent_id,
            as_child: false,
        };
        let call = AgentEvent::tool_use_start(own, None, None);
        let usage = AgentEvent::usage(own, 1, None);
        let rows: [(&[AgentEvent], Option<Life>); 8] = [
            (&[], None),
            (std::slice::from_ref(&start), Some(Life::Lives)),
            (&[start.clone(), end(own)], Some(Life::Ended)),
            (&[end(own), start.clone()], Some(Life::Lives)),
            (&[end(own), call], Some(Life::Lives)),
            (&[end(own), usage], Some(Life::Ended)),
            (&[end(child)], None),
            (&[end(own), end(child)], Some(Life::Ended)),
        ];
        for (events, verdict) in rows {
            assert_eq!(last_life(events, own), verdict, "{events:?}");
        }
    }
}
