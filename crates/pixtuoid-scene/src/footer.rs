//! Backend-agnostic status-footer model.
//!
//! The SINGLE source of truth for the office's bottom status line. `scene` has no
//! terminal/window deps (invariant #1), so the model carries a backend-agnostic
//! [`FooterTone`] and [`FooterTone::rgb`] is the ONE tone→theme-role map both
//! painters share — each only converts the resolved `Rgb` to its own surface color
//! type, so the hues can't drift across surfaces.
//!
//! [`build_footer`] owns the WHOLE tier/priority policy in one place, and is PURE:
//! every scene read happens in [`FooterInputs::new`] and [`FooterContext::new`].

use std::collections::HashMap;

use crate::sprite::Rgb;
use pixtuoid_core::ToolDetail;
use pixtuoid_core::state::{ActivityState, DaemonState, MAX_FLOORS, ToolKind, ToolUse};
use pixtuoid_core::{AgentSlot, SceneState};

use crate::display::Icon;
use crate::display::text::{cells, clusters, fitting};
use crate::neon_sign::gateway_label;
use crate::tally::StateCounts;
use crate::theme::Theme;

/// What `agent` is doing, `None` once it is on its way out: its slot keeps the
/// last state, which no surface may show as what it does.
pub fn activity(agent: &AgentSlot) -> Option<&ActivityState> {
    agent.exiting_at.is_none().then_some(&agent.state)
}

/// The four agent activity buckets as a shared vocabulary — each carries
/// redundant glyph/letter/word channels so hue is never the sole carrier
/// (survives colour removal, colour-blindness, a tofu'd glyph).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RungKind {
    Running,
    RequiresAction,
    Idle,
    Exiting,
}

impl RungKind {
    /// Canonical render order (the footer's left-to-right rung order).
    pub const ALL: [RungKind; 4] = [
        RungKind::Running,
        RungKind::RequiresAction,
        RungKind::Idle,
        RungKind::Exiting,
    ];

    /// The bucket `agent` is in: an exiting one is exiting whatever it last did.
    pub(crate) fn of(agent: &AgentSlot) -> Self {
        activity(agent).into()
    }

    /// A distinct geometric glyph per state — all East-Asian *ambiguous* width
    /// (1 cell in a non-CJK terminal).
    pub fn glyph(self) -> &'static str {
        match self {
            RungKind::Running => Icon::Running,
            RungKind::RequiresAction => Icon::RequiresAction,
            RungKind::Idle => Icon::Idle,
            RungKind::Exiting => Icon::Exiting,
        }
        .terminal()
    }

    /// A distinct single letter — the primary colour-blind channel at the
    /// footer's narrow tier where the full word doesn't fit.
    pub fn letter(self) -> char {
        match self {
            RungKind::Running => 'R',
            RungKind::RequiresAction => 'A',
            RungKind::Idle => 'I',
            RungKind::Exiting => 'x',
        }
    }

    /// The full capitalized state word — the tooltip dossier's state line reads
    /// `{glyph} {word}`.
    pub fn word(self) -> &'static str {
        match self {
            RungKind::Running => "Running",
            RungKind::RequiresAction => "Requires action",
            RungKind::Idle => "Idle",
            RungKind::Exiting => "Exiting",
        }
    }

    /// The count for this state, so a consumer can just iterate [`RungKind::ALL`].
    pub fn count(self, counts: StateCounts) -> usize {
        match self {
            RungKind::Running => counts.running,
            RungKind::RequiresAction => counts.requires_action,
            RungKind::Idle => counts.idle,
            RungKind::Exiting => counts.exiting,
        }
    }
}

impl From<Option<&ActivityState>> for RungKind {
    /// The bucket of an agent whose [`activity`] this is.
    fn from(activity: Option<&ActivityState>) -> Self {
        match activity {
            Some(ActivityState::Running { .. }) => Self::Running,
            Some(ActivityState::RequiresAction { .. }) => Self::RequiresAction,
            Some(ActivityState::Idle) => Self::Idle,
            None => Self::Exiting,
        }
    }
}

/// A footer segment's tone — backend-agnostic; each painter maps it to its own
/// color via [`FooterTone::rgb`]. Deliberately NOT
/// [`BoardTone`](crate::neon_sign::BoardTone), whose doc says why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FooterTone {
    /// Labels, separators, counts, padding, the `♩`/floor/keys suffix — muted.
    Neutral,
    /// An activity-state rung — hue by the shared [`RungKind`] vocabulary.
    Rung(RungKind),
    /// A tool tally segment — hue from the TYPED [`ToolKind`], the same
    /// monitor-glow colour the sprite shows, NEVER a re-parse of the name.
    Tool(ToolKind),
    /// The gateway `⬢gw` chip — hue by daemon liveness.
    Gateway(DaemonState),
    /// The painter's pre-merged warning — uses the `label_warn` alarm hue.
    Warning,
}

impl FooterTone {
    /// This tone's theme color role — the SINGLE authority: an agent's state
    /// wears it in the footers and on its badge, card and list row alike.
    pub fn rgb(self, theme: &Theme) -> Rgb {
        match self {
            FooterTone::Neutral => theme.ui.label_idle,
            FooterTone::Rung(RungKind::Running) => theme.ui.label_running,
            FooterTone::Rung(RungKind::RequiresAction) => theme.ui.label_requires_action,
            FooterTone::Rung(RungKind::Idle) => theme.ui.label_idle,
            FooterTone::Rung(RungKind::Exiting) => theme.ui.label_exiting,
            FooterTone::Tool(kind) => theme.tool_glow.for_kind(kind),
            FooterTone::Gateway(DaemonState::Idle) => theme.ui.label_idle,
            FooterTone::Gateway(DaemonState::Running) => theme.ui.label_running,
            FooterTone::Gateway(DaemonState::Degraded | DaemonState::Down) => theme.ui.label_warn,
            FooterTone::Warning => theme.ui.label_warn,
        }
    }
}

/// One tone-tagged text run. The model bakes in the separators, the right-flush
/// padding, and the suffix, so a painter just lays the runs left-to-right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FooterSegment {
    pub text: String,
    pub tone: FooterTone,
}

impl FooterSegment {
    fn new(text: impl Into<String>, tone: FooterTone) -> Self {
        Self {
            text: text.into(),
            tone,
        }
    }
}

/// The whole footer for one frame — a flat, ordered, tone-tagged run list already
/// right-flushed to `budget` columns, so both painters right-flush identically
/// without re-implementing the fit/pad math.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FooterModel {
    pub segments: Vec<FooterSegment>,
}

impl FooterModel {
    /// The concatenated plain text — the oracle snapshot and substring asserts
    /// lock the exact footer wording through.
    pub fn text(&self) -> String {
        self.segments.iter().map(|s| s.text.as_str()).collect()
    }

    /// The footer as one row of screen text, each segment in its tone.
    pub fn line(&self, theme: &Theme) -> crate::display::cells::CellGrid {
        let text = self.text();
        let mut grid = crate::display::cells::CellGrid::new(crate::display::text::cells(&text), 1);
        self.segments.iter().fold(0, |x, seg| {
            grid.put((x, 0), &seg.text, Some(seg.tone.rgb(theme)), false)
        });
        grid
    }
}

const TOOL_TALLY_CAP: usize = 4;

/// One aggregate tool-tally entry: the tool's name, its [`ToolKind`] for the
/// hue, and how many Running slots show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolTally {
    pub tool: String,
    pub kind: ToolKind,
    pub count: usize,
}

/// The aggregate tool tally: the slots the `R` rung counts, grouped by their
/// tool's name, sorted by count desc then name, capped at [`TOOL_TALLY_CAP`].
pub(crate) fn footer_tool_tally(scene: &SceneState) -> Vec<ToolTally> {
    let mut tool_counts: HashMap<String, (ToolKind, usize)> = HashMap::new();
    for slot in scene.agents.values() {
        if let Some(ActivityState::Running {
            item: Some(ToolUse { detail, kind, .. }),
        }) = activity(slot)
            && let Some(tool) = detail.as_ref().map(ToolDetail::tool)
        {
            tool_counts.entry(tool.to_string()).or_insert((*kind, 0)).1 += 1;
        }
    }
    let mut tools: Vec<ToolTally> = tool_counts
        .into_iter()
        .map(|(tool, (kind, count))| ToolTally { tool, kind, count })
        .collect();
    tools.sort_by(|a, b| b.count.cmp(&a.count).then(a.tool.cmp(&b.tool)));
    tools.truncate(TOOL_TALLY_CAP);
    tools
}

/// The per-frame inputs `build_footer` renders: `counts`, `tools` and the
/// `F{floor}/{floors}` come from the drawn floor's projection, everything else
/// from the [`FooterContext`], whose unseated agents at a prompt
/// `build_footer` counts with the drawn floor's.
#[derive(Debug)]
pub struct FooterInputs<'a> {
    counts: StateCounts,
    tools: Vec<ToolTally>,
    place: crate::floor::FloorPlace,
    pub context: FooterContext<'a>,
}

impl<'a> FooterInputs<'a> {
    /// The footer over `drawn`, the floor the painter draws.
    pub fn new(drawn: &crate::floor::FloorScene, context: FooterContext<'a>) -> Self {
        Self {
            counts: crate::tally::scene_stats(drawn.scene()),
            tools: footer_tool_tally(drawn.scene()),
            place: drawn.floor_place(),
            context,
        }
    }
}

/// The keys a footer names, spelled by its painter, each led by a space.
#[derive(Debug, Clone, Copy)]
pub struct KeyHints<'a> {
    /// The stats-tier right tail.
    pub stats: &'a str,
    /// The alert-tier right tail.
    pub alert: &'a str,
    /// After `F{floor}/{floors}`; empty while no key changes the floor.
    pub floors: &'a str,
}

/// Every footer input the drawn floor's scene can't supply; `per_floor` and
/// `gateway` are office-wide.
#[derive(Debug, Clone, Copy)]
pub struct FooterContext<'a> {
    pub per_floor: [StateCounts; MAX_FLOORS],
    /// The agents on no floor; a prompt of theirs joins the floor's alarm.
    pub(crate) unseated: StateCounts,
    pub gateway: Option<DaemonState>,
    /// How many agents the office holds: the `total` of the `n/total` count a
    /// multi-floor footer shows beside its `F{floor}/{floors}`.
    pub(crate) agents: usize,
    /// "You would hear sound right now": audio live AND not effectively muted
    /// (the mute or a pause).
    pub(crate) audio_audible: bool,
    /// Transient readout: `Some(percent)` just after a volume nudge —
    /// renders as `♩ N%`.
    pub(crate) volume_flash: Option<u8>,
    /// The painter's one-line warning, pre-merged by its priority; `None` while
    /// healthy.
    pub(crate) warning: Option<&'a str>,
    pub(crate) keys: KeyHints<'a>,
}

impl<'a> FooterContext<'a> {
    /// The context over `office`, the FULL scene — never a projected floor.
    pub fn new(
        office: &SceneState,
        audio_audible: bool,
        volume_flash: Option<u8>,
        warning: Option<&'a str>,
        keys: KeyHints<'a>,
    ) -> Self {
        Self {
            per_floor: crate::tally::per_floor_counts(office),
            unseated: crate::tally::unseated_counts(office),
            gateway: crate::tally::office_gateway(office),
            agents: office.agents.len(),
            audio_audible,
            volume_flash,
            warning,
            keys,
        }
    }
}

/// [`cells`] of a footer string.
fn cols(s: &str) -> usize {
    usize::from(cells(s))
}

/// [`cols`] of a run of segments.
fn segs_cols(segs: &[FooterSegment]) -> usize {
    segs.iter().map(|s| cols(&s.text)).sum()
}

/// Clip `s` to at most `budget` columns — no ellipsis, which would read as
/// content rather than chrome.
fn clip_cols(s: &str, budget: usize) -> String {
    fitting(clusters(s), budget).collect()
}

/// Assemble the footer for one frame — the deep builder that owns the entire
/// tier/priority policy. `budget` is the caller's column budget. Returns the
/// chosen tier already right-flushed to `budget`, so a painter renders the runs
/// with zero policy.
///
/// Tiers: **warning** (preempts all but a prompt it has no room beside; the
/// `▲N need you` alarm and the `▲F{n}` cue stay PINNED through body truncation)
/// → **full**, with the tools it has room for → **medium** → **minimal** →
/// **fallback** (only the keybind tail). A prompt outranks the key hints: while
/// one is up, every hint but the quit gives way before its count or its cue does.
pub fn build_footer(inputs: &FooterInputs<'_>, budget: u16) -> FooterModel {
    let ctx = &inputs.context;
    let mut counts = inputs.counts;
    counts.requires_action += ctx.unseated.requires_action;
    counts.total += ctx.unseated.requires_action;

    let of_floors = inputs.place.of_floors();
    // The cross-floor `▲F{n}` cue: any OTHER floor holding a requires-action agent.
    let cue = of_floors
        .and_then(|_| {
            (0..MAX_FLOORS)
                .find(|&fl| fl != inputs.place.index() && ctx.per_floor[fl].requires_action > 0)
        })
        .map_or_else(String::new, |fl| {
            format!(" {}F{}", Icon::Alert.terminal(), fl + 1)
        });

    // A warning outranks the stats: it is what the user must act on, a dead
    // source's counts gone stale with it, so it IS the status while it lasts —
    // truncated to fit rather than tiered away.
    if let Some(warn) = ctx.warning {
        let w = budget as usize;
        // Clipped, never dropped: a row with no quit hint is a user stuck in the
        // alternate screen.
        let quit = clip_cols(ctx.keys.alert, w);
        let avail = w.saturating_sub(cols(&quit));
        let here = match counts.requires_action {
            0 => String::new(),
            n => format!(" {}{n} need you", Icon::Alert.terminal()),
        };
        let alarm = if here.is_empty() && cue.is_empty() {
            String::new()
        } else {
            format!(" ·{here}{cue}")
        };
        let prefix = " \u{26a0} ";
        let suffix = " ";
        let chrome = cols(prefix) + cols(suffix) + cols(&alarm);
        let body_budget = avail.saturating_sub(chrome);
        // With no room for any of it beside a prompt, the tiers below keep the
        // prompt, which clipping would cut.
        if body_budget >= 1 || alarm.is_empty() {
            let full = format!("{prefix}{warn}{alarm}{suffix}");
            let text = if cols(&full) <= avail {
                full
            } else if body_budget >= 1 {
                let mut body = clip_cols(warn, body_budget - 1);
                body.push('\u{2026}');
                format!("{prefix}{body}{alarm}{suffix}")
            } else if avail == 0 {
                String::new()
            } else {
                format!("{}\u{2026}", clip_cols(&full, avail - 1))
            };
            let pad = w.saturating_sub(cols(&text) + cols(&quit));
            let mut out = Vec::new();
            if !text.is_empty() {
                out.push(FooterSegment::new(text, FooterTone::Warning));
            }
            if pad > 0 {
                out.push(FooterSegment::new(" ".repeat(pad), FooterTone::Neutral));
            }
            out.push(FooterSegment::new(quit, FooterTone::Neutral));
            return FooterModel { segments: out };
        }
    }

    let count_str = match of_floors {
        Some(_) => format!("{}/{}", counts.total, ctx.agents),
        None => format!("{}", counts.total),
    };

    let floor_suffix = match of_floors {
        Some((floor, floors)) => format!(" F{floor}/{floors}{cue}{}", ctx.keys.floors),
        None => String::new(),
    };
    let audio_glyph = match (ctx.audio_audible, ctx.volume_flash) {
        (true, Some(pct)) => format!(" \u{2669} {pct}%"),
        (true, None) => " \u{2669}".to_string(),
        (false, _) => String::new(),
    };
    let tails = [
        format!("{audio_glyph}{floor_suffix}{}", ctx.keys.stats),
        format!("{cue}{}", ctx.keys.alert),
        ctx.keys.alert.to_string(),
    ];

    // The board owns the friendly "— office empty —"; here it's a bare count.
    if counts.total == 0 {
        let count = vec![FooterSegment::new(
            format!(" {count_str} "),
            FooterTone::Neutral,
        )];
        return fit_tiers([count], None, &tails, budget);
    }

    let seg_full = {
        let mut segs = vec![FooterSegment::new(
            format!(" {count_str}"),
            FooterTone::Neutral,
        )];
        for kind in RungKind::ALL {
            let c = kind.count(counts);
            if c == 0 {
                continue;
            }
            segs.push(FooterSegment::new(" · ".to_string(), FooterTone::Neutral));
            segs.push(FooterSegment::new(
                format!("{}{} {}", kind.glyph(), c, kind.letter()),
                FooterTone::Rung(kind),
            ));
        }
        let mut tail = Vec::new();
        if let Some(g) = ctx.gateway {
            tail.push(FooterSegment::new(" · ".to_string(), FooterTone::Neutral));
            tail.push(FooterSegment::new(
                format!("{}gw {}", Icon::Gateway.terminal(), gateway_label(g)),
                FooterTone::Gateway(g),
            ));
        }
        tail.push(FooterSegment::new(" ".to_string(), FooterTone::Neutral));
        // A tool no room is left for gives way alone: an MCP tool's name can
        // be wider than all the rest.
        let mut room = usize::from(budget)
            .saturating_sub(segs_cols(&segs) + segs_cols(&tail) + cols(&tails[0]));
        let mut lead = " · ";
        for t in &inputs.tools {
            let tally = format!("{}\u{d7}{}", t.tool, t.count);
            if let Some(left) = room.checked_sub(cols(lead) + cols(&tally)) {
                room = left;
                segs.push(FooterSegment::new(lead.to_string(), FooterTone::Neutral));
                segs.push(FooterSegment::new(tally, FooterTone::Tool(t.kind)));
                lead = " ";
            }
        }
        segs.extend(tail);
        segs
    };

    // Medium: the exiting rung, the tools and the chip all drop out for width.
    let seg_medium = {
        let mut rungs: Vec<FooterSegment> = Vec::new();
        for kind in [RungKind::Running, RungKind::RequiresAction, RungKind::Idle] {
            let c = kind.count(counts);
            if c == 0 {
                continue;
            }
            if !rungs.is_empty() {
                rungs.push(FooterSegment::new(" ".to_string(), FooterTone::Neutral));
            }
            rungs.push(FooterSegment::new(
                format!("{}{}{}", kind.glyph(), c, kind.letter()),
                FooterTone::Rung(kind),
            ));
        }
        let mut segs = vec![FooterSegment::new(
            format!(" {count_str} \u{b7} "),
            FooterTone::Neutral,
        )];
        segs.extend(rungs);
        segs.push(FooterSegment::new(" ".to_string(), FooterTone::Neutral));
        segs
    };

    // Minimal: the requires-action alarm LEADS (the last stat to survive), then count.
    let seg_min = if counts.requires_action > 0 {
        vec![
            FooterSegment::new(
                format!(" {}{}", Icon::Alert.terminal(), counts.requires_action),
                FooterTone::Rung(RungKind::RequiresAction),
            ),
            FooterSegment::new(format!(" \u{b7} {count_str} "), FooterTone::Neutral),
        ]
    } else {
        vec![FooterSegment::new(
            format!(" {count_str} "),
            FooterTone::Neutral,
        )]
    };

    let alarm = (counts.requires_action > 0).then(|| seg_min.clone());
    fit_tiers([seg_full, seg_medium, seg_min], alarm, &tails, budget)
}

/// Right-flush the first that fits `budget`: the widest tier beside the first
/// of `tails`, the `alarm` beside the second, a tail alone. The last tail is
/// the quit hint, clipped where even it doesn't fit; the others give way whole
/// rather than clipped mid-token, which would lose the quit hint with them.
fn fit_tiers(
    tiers: impl IntoIterator<Item = Vec<FooterSegment>>,
    alarm: Option<Vec<FooterSegment>>,
    tails: &[String; 3],
    budget: u16,
) -> FooterModel {
    let [full, short, quit] = tails;
    let fitting = (tiers.into_iter().map(|tier| (tier, full)))
        .chain(alarm.map(|alarm| (alarm, short)))
        .chain(tails.iter().map(|tail| (Vec::new(), tail)))
        .find(|(tier, tail)| segs_cols(tier) + cols(tail) <= budget as usize);
    match fitting {
        Some((tier, tail)) => finish_tier(tier, tail, budget),
        None => finish_tier(Vec::new(), &clip_cols(quit, budget as usize), budget),
    }
}

/// Right-flush a chosen tier: pad the gap so the keybind suffix sits at the exact
/// `budget` edge.
fn finish_tier(mut tier: Vec<FooterSegment>, tail: &str, budget: u16) -> FooterModel {
    let pad = (budget as usize).saturating_sub(segs_cols(&tier) + cols(tail));
    if pad > 0 {
        tier.push(FooterSegment::new(" ".repeat(pad), FooterTone::Neutral));
    }
    tier.push(FooterSegment::new(tail.to_string(), FooterTone::Neutral));
    FooterModel { segments: tier }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pixtuoid_core::state::FloorDesk;
    use pixtuoid_core::{AgentId, AgentSlot};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::SystemTime;

    const KEYS: KeyHints<'static> = KeyHints {
        stats: " [?]help [p]ause [t]heme [q]uit ",
        alert: " [q]uit ",
        floors: " [\u{2191}\u{2193}]",
    };

    fn running_slot(id: &str, detail: &str, kind: ToolKind) -> AgentSlot {
        AgentSlot {
            agent_id: AgentId::from_transcript_path(id),
            source: Arc::from("cc"),
            session_id: Arc::from("s"),
            cwd: Arc::from(PathBuf::from("/p").as_path()),
            label: "l".into(),
            state: ActivityState::Running {
                item: Some(ToolUse {
                    tool_use_id: Some(Arc::from("t")),
                    detail: Some(detail.into()),
                    kind,
                }),
            },
            state_started_at: SystemTime::UNIX_EPOCH,
            created_at: SystemTime::UNIX_EPOCH,
            arrived_at: Some(SystemTime::UNIX_EPOCH),
            last_event_at: SystemTime::UNIX_EPOCH,
            exiting_at: None,
            desk: Some(FloorDesk::new(0, 0)),
            tool_call_count: 0,
            running_ms: 0,
            unknown_cwd: false,
            parent_id: None,
            pid: None,
            model: None,
            effort: None,
            ultracode: false,
            tokens_used: 0,
            last_usage: None,
        }
    }

    fn requires_action_slot(id: &str) -> AgentSlot {
        let mut s = running_slot(id, "x", ToolKind::Other);
        s.state = ActivityState::RequiresAction {
            reason: Some(Arc::from("permission")),
        };
        s
    }

    fn inputs<'a>(
        scene: &SceneState,
        tools: &[ToolTally],
        audio_audible: bool,
        volume_flash: Option<u8>,
        warning: Option<&'a str>,
    ) -> FooterInputs<'a> {
        FooterInputs {
            counts: crate::tally::scene_stats(scene),
            tools: tools.to_vec(),
            place: crate::floor::FloorPlace::at(0, 1),
            context: FooterContext {
                per_floor: crate::tally::per_floor_counts(scene),
                unseated: crate::tally::unseated_counts(scene),
                gateway: None,
                agents: scene.agents.len(),
                audio_audible,
                volume_flash,
                warning,
                keys: KEYS,
            },
        }
    }

    #[test]
    fn a_tool_is_tallied_by_its_whole_name() {
        let mut scene = SceneState::uniform(16);
        let slot = running_slot("/p/run.jsonl", "run_command: ls", ToolKind::Bash);
        scene.agents.insert(slot.agent_id, slot);
        let tools = footer_tool_tally(&scene);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].tool, "run_command");
    }

    #[test]
    fn a_tool_s_name_too_long_for_the_row_gives_way_alone() {
        let mut scene = SceneState::uniform(16);
        for (id, tool) in [
            ("/p/mcp.jsonl", "mcp__github__create_pull_request"),
            ("/p/run.jsonl", "run_command"),
        ] {
            let slot = running_slot(id, tool, ToolKind::Other);
            scene.agents.insert(slot.agent_id, slot);
        }
        let mut inputs = inputs(&scene, &footer_tool_tally(&scene), false, None, None);
        inputs.context.gateway = Some(DaemonState::Idle);
        let line = build_footer(&inputs, 80).text();
        assert!(!line.contains("mcp__"), "{line}");
        assert!(line.contains("run_command\u{d7}1"), "{line}");
        assert!(line.contains("gw "), "{line}");
    }

    /// The tally lists the tools of the agents the `R` rung counts, so a tool
    /// leaves with its agent.
    #[test]
    fn the_tool_tally_leaves_out_an_agent_walking_out() {
        let mut scene = SceneState::uniform(16);
        let mut slot = running_slot("/p/out.jsonl", "Bash ls", ToolKind::Bash);
        slot.exiting_at = Some(SystemTime::UNIX_EPOCH);
        scene.agents.insert(slot.agent_id, slot);
        assert!(footer_tool_tally(&scene).is_empty());
    }

    #[test]
    fn audio_suffix_tracks_audibility_and_the_volume_flash() {
        let scene = SceneState::uniform(16);
        let go =
            |audible, flash| build_footer(&inputs(&scene, &[], audible, flash, None), 200).text();
        assert!(!go(false, None).contains('\u{2669}'), "muted shows no note");
        let line = go(true, None);
        assert!(line.contains('\u{2669}'), "audible shows ♩: {line}");
        assert!(!line.contains('%'), "no percent outside the flash: {line}");
        assert!(
            go(true, Some(65)).contains("\u{2669} 65%"),
            "the flash appends the percent"
        );
        assert!(
            !go(false, Some(65)).contains('\u{2669}'),
            "muted never shows ♩"
        );
    }

    #[test]
    fn full_tier_fills_the_width_in_columns_with_multibyte_glyphs() {
        let mut scene = SceneState::uniform(16);
        let slot = running_slot("/p/mb.jsonl", "Bash: ls", ToolKind::Bash);
        scene.agents.insert(slot.agent_id, slot);
        let tools = footer_tool_tally(&scene);
        let width: u16 = 200;
        let model = build_footer(&inputs(&scene, &tools, false, None, None), width);
        let cols_sum: usize = model.segments.iter().map(|s| cols(&s.text)).sum();
        assert_eq!(cols_sum, width as usize, "fills full width: {model:?}");
        assert!(
            model.segments.iter().any(|s| s.text.contains('\u{00d7}')),
            "full tier with the tool breakdown: {model:?}"
        );
    }

    #[test]
    fn warning_tier_pins_the_requires_action_alarm_through_the_narrowest_width() {
        let mut scene = SceneState::uniform(16);
        let slot = requires_action_slot("/p/wait.jsonl");
        scene.agents.insert(slot.agent_id, slot);
        let warn = "transport pixtuoid-hook died: connection refused after 3 retries";
        let line = build_footer(&inputs(&scene, &[], false, None, Some(warn)), 40).text();
        assert!(
            line.contains("\u{25b2}1 need you"),
            "the ▲N alarm survives body truncation: {line}"
        );
        assert!(
            line.contains('\u{2026}'),
            "the warning body IS truncated at this width (proving the alarm was pinned): {line}"
        );
    }

    #[test]
    fn empty_office_is_a_bare_count() {
        let scene = SceneState::uniform(16);
        let line = build_footer(&inputs(&scene, &[], false, None, None), 200).text();
        assert!(line.contains(" 0 "), "bare zero count: {line}");
        assert!(
            !line.contains('\u{25cf}'),
            "no rungs in an empty office: {line}"
        );
    }

    #[test]
    fn every_footer_path_is_exactly_budget_wide() {
        let mut office = SceneState::uniform(16);
        let slot = requires_action_slot("/p/wait.jsonl");
        office.agents.insert(slot.agent_id, slot);
        let tools = footer_tool_tally(&office);
        let empty = SceneState::uniform(16);
        let mut wide = SceneState::uniform(16);
        let slot = running_slot("/p/run.jsonl", "\u{691c}\u{7d22}", ToolKind::Other);
        wide.agents.insert(slot.agent_id, slot);
        let wide_tools = footer_tool_tally(&wide);
        for w in 0..=64u16 {
            for (label, model) in [
                (
                    "stats",
                    build_footer(&inputs(&office, &tools, false, None, None), w),
                ),
                (
                    "empty",
                    build_footer(&inputs(&empty, &[], false, None, None), w),
                ),
                (
                    "wide tool",
                    build_footer(&inputs(&wide, &wide_tools, false, None, None), w),
                ),
                (
                    "wide warning",
                    build_footer(
                        &inputs(&office, &[], false, None, Some("\u{691c}\u{7d22} died")),
                        w,
                    ),
                ),
                (
                    "warning",
                    build_footer(
                        &inputs(&office, &[], false, None, Some("transport died")),
                        w,
                    ),
                ),
            ] {
                let got = unicode_width::UnicodeWidthStr::width(model.text().as_str());
                assert_eq!(
                    got,
                    w as usize,
                    "{label} tier at budget {w}: {:?}",
                    model.text()
                );
            }
        }
    }

    #[test]
    fn the_keys_only_rung_degrades_by_tail_not_by_clipping() {
        let mut scene = SceneState::uniform(16);
        let slot = running_slot("/p/a.jsonl", "Edit: x", ToolKind::Edit);
        scene.agents.insert(slot.agent_id, slot);
        // Wide enough for the full hint tail, one column too narrow for the
        // minimal stats tier — so the fallback rung is what renders.
        let wide = build_footer(&inputs(&scene, &[], false, None, None), 34).text();
        assert_eq!(cols(&wide), 34, "right-flushed: {wide:?}");
        assert!(
            wide.ends_with(KEYS.stats),
            "keeps the full hint tail: {wide:?}"
        );
        // Below the hint tail's own width the ALERT tail takes over, whole.
        let narrow = build_footer(&inputs(&scene, &[], false, None, None), 20).text();
        assert_eq!(cols(&narrow), 20, "right-flushed: {narrow:?}");
        assert!(
            narrow.ends_with(KEYS.alert),
            "quit survives whole: {narrow:?}"
        );
        assert!(
            !narrow.contains("[t]"),
            "no dangling half-token: {narrow:?}"
        );
    }

    /// A prompt outranks the key hints and a warning: a row too narrow for both
    /// gives up hints, and a warning takes the counts' place, but the alarm and
    /// the cue to another floor's prompt stay.
    #[test]
    fn neither_a_narrow_row_nor_a_warning_hides_a_prompt() {
        let ask = requires_action_slot;
        let run = |path: &str| running_slot(path, "Bash", ToolKind::Bash);
        for (slots, warning, (alarm, cue)) in [
            (vec![ask("/0")], None, (true, false)),
            (vec![ask("/0"), ask("/1")], None, (true, true)),
            (vec![ask("/0"), ask("/1")], Some("dead"), (true, true)),
            (vec![run("/0"), ask("/1")], None, (false, true)),
            (vec![run("/0"), ask("/1")], Some("dead"), (false, true)),
        ] {
            let mut office = SceneState::uniform(16);
            for (floor, slot) in slots.into_iter().enumerate() {
                let desk = Some(FloorDesk::new(floor, 0));
                (office.agents).insert(slot.agent_id, AgentSlot { desk, ..slot });
            }
            let drawn = crate::floor::project_floor_scene(&office, 0);
            // From the smallest floating window's row, on a 1x screen.
            for w in (26..=64).chain([200]) {
                let ctx = FooterContext::new(&office, false, None, warning, KEYS);
                let line = build_footer(&FooterInputs::new(&drawn, ctx), w);
                let text = line.text();
                let alarmed = text.contains("\u{25b2}1 need you")
                    || (line.segments.iter())
                        .any(|s| s.tone == FooterTone::Rung(RungKind::RequiresAction));
                assert_eq!(
                    (
                        alarmed,
                        text.contains("\u{25b2}F2"),
                        text.contains(KEYS.alert.trim())
                    ),
                    (alarm, cue, true),
                    "{w} cells: {text}"
                );
            }
        }
    }

    /// An unseated agent is on no floor, so no floor's count carries its prompt:
    /// the footer raises it anyway, in the alarm and in the requires-action rung.
    #[test]
    fn an_unseated_agents_prompt_raises_the_alarm() {
        let at_desk = running_slot("/p/at-desk.jsonl", "Bash", ToolKind::Other);
        let mut unseated = requires_action_slot("/p/unseated.jsonl");
        unseated.desk = None;
        let mut office = SceneState::uniform(16);
        for slot in [at_desk, unseated] {
            office.agents.insert(slot.agent_id, slot);
        }
        let floor_scene = crate::floor::project_floor_scene(&office, 0);
        let line = |warning| {
            let ctx = FooterContext::new(&office, false, None, warning, KEYS);
            build_footer(&FooterInputs::new(&floor_scene, ctx), 200).text()
        };
        let warned = line(Some("a source died"));
        assert!(warned.contains("\u{25b2}1 need you"), "{warned}");
        let full = line(None);
        assert!(full.contains("\u{25d0}1 A"), "{full}");
    }

    /// A floor that draws no one, as a size too small to seat anyone leaves it,
    /// still raises an unseated agent's prompt rather than a bare count.
    #[test]
    fn an_empty_floor_raises_an_unseated_agents_prompt() {
        let mut unseated = requires_action_slot("/p/unseated.jsonl");
        unseated.desk = None;
        let mut office = SceneState::uniform(16);
        office.agents.insert(unseated.agent_id, unseated);
        let floor_scene = crate::floor::project_floor_scene(&office, 0);
        let line = |warning| {
            let ctx = FooterContext::new(&office, false, None, warning, KEYS);
            build_footer(&FooterInputs::new(&floor_scene, ctx), 200).text()
        };
        let warned = line(Some("a source died"));
        assert!(warned.contains("\u{25b2}1 need you"), "{warned}");
        let full = line(None);
        assert!(full.contains("\u{25d0}1 A"), "{full}");
    }

    #[test]
    fn context_derives_the_office_wide_halves_from_the_full_scene() {
        use pixtuoid_core::state::{DaemonInstanceId, DaemonLiveness, DaemonPresence};
        let mut scene = SceneState::uniform(16);
        let mut upstairs = requires_action_slot("/p/up.jsonl");
        upstairs.desk = Some(pixtuoid_core::state::FloorDesk::new(1, 0));
        scene.agents.insert(upstairs.agent_id, upstairs);
        scene.insert_daemon(
            pixtuoid_core::source::openclaw::SOURCE_NAME,
            DaemonInstanceId::new("18789").expect("non-empty"),
            DaemonPresence {
                liveness: DaemonLiveness::Down,
                active_sessions: 0,
                last_seen: SystemTime::UNIX_EPOCH,
                entered_at: SystemTime::UNIX_EPOCH,
                in_flight_turns: Default::default(),
                current_pid: None,
            },
        );
        let ctx = FooterContext::new(&scene, false, None, None, KEYS);
        assert_eq!(
            ctx.per_floor[1].requires_action, 1,
            "the upstairs agent counts"
        );
        assert_eq!(ctx.gateway, Some(DaemonState::Down));
    }
}
