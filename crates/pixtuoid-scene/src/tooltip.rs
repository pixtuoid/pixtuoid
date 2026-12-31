//! What a hovered thing's tooltip says, for every painter: tone-tagged rows
//! that [`Tooltip::card`] lays out and colours into one cell grid. A painter
//! owns only placing and drawing it.

use std::time::SystemTime;

use crate::sprite::Rgb;
use pixtuoid_core::source::registry::descriptor_for;
use pixtuoid_core::state::{ActivityState, ToolKind, ToolUse};
use pixtuoid_core::{AgentId, SceneState};

use crate::display::cells::{CellGrid, CellRect};
use crate::display::text::{cells, one_line, truncate, truncate_row, truncate_start};
use crate::display::{BADGE_MARKER, GatewayCard, Icon};
use crate::floor::PetInputs;
use crate::footer::{FooterTone, RungKind, activity};
use crate::hit::SceneHit;
use crate::hit::{HoverTarget, PetHover};
use crate::nameplate::{FloorNamesakes, Suffix};
use crate::pet::PetKind;
use crate::theme::Theme;

/// How a tooltip run draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipTone {
    /// The tooltip's subject, drawn bold.
    Title,
    Text,
    Dim,
    /// The painter's own text colour.
    Plain,
    /// An agent's state word.
    Rung(RungKind),
    /// The tool a running agent runs.
    Tool(ToolKind),
    /// The [`BADGE_MARKER`] before a source's letters, in that source's hue.
    Source(&'static str),
}

impl TipTone {
    /// This tone's theme colour, the one authority [`Tooltip::card`] colours
    /// through; `None` for [`Self::Plain`].
    pub fn rgb(self, theme: &Theme) -> Option<Rgb> {
        Some(match self {
            Self::Title => theme.ui.tooltip_title,
            Self::Text => theme.ui.tooltip_text,
            Self::Dim => theme.ui.tooltip_dim,
            Self::Plain => return None,
            Self::Rung(kind) => FooterTone::Rung(kind).rgb(theme),
            Self::Tool(kind) => theme.tool_glow.for_kind(kind),
            Self::Source(prefix) => theme.source_hue(prefix),
        })
    }
}

/// One tone-tagged text run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TipSpan {
    pub(crate) text: String,
    pub(crate) tone: TipTone,
    /// The end it is cut from to keep the rest of its row whole; `None` for a
    /// run cut only where its row is.
    gives: Option<End>,
}

/// An end of a [`TipSpan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    First,
    Last,
}

impl TipSpan {
    fn new(text: impl Into<String>, tone: TipTone) -> Self {
        Self {
            text: text.into(),
            tone,
            gives: None,
        }
    }

    fn giving(self, end: End) -> Self {
        Self {
            gives: Some(end),
            ..self
        }
    }
}

/// The cells `spans` take side by side.
fn width(spans: &[TipSpan]) -> u16 {
    (spans.iter()).fold(0, |w, s| w.saturating_add(cells(&s.text)))
}

/// Cut `spans` to `room` cells: first the run that gives way, then the row's end.
fn fit(spans: &mut [TipSpan], room: u16) {
    let over = width(spans).saturating_sub(room);
    let gives = (spans.iter_mut()).find_map(|s| s.gives.map(|end| (&mut s.text, end)));
    if let Some((text, end)) = gives.filter(|_| over > 0) {
        // Its mark is kept with no room left, and the row's end pays the cell.
        let left = usize::from(cells(text).saturating_sub(over).max(1));
        *text = match end {
            End::First => truncate_start(text, left),
            End::Last => truncate(text, left),
        };
    }
    truncate_row(spans.iter_mut().map(|s| &mut s.text), room.into());
}

/// One row of a tooltip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TipRow {
    /// Runs laid left to right.
    Spans(Vec<TipSpan>),
    /// `left`, then `right` flush to the box's right edge.
    Heading { left: Vec<TipSpan>, right: TipSpan },
    /// A rule across the box.
    Rule,
}

/// Which side of the pointer a tooltip opens on first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipAnchor {
    /// Below, flipping above when there is no room: an agent's card.
    Below,
    /// Above, flipping below when there is no room: a one-line label.
    Above,
}

/// A tooltip: its rows, top to bottom, and where it opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tooltip {
    pub(crate) rows: Vec<TipRow>,
    pub anchor: TipAnchor,
}

impl Tooltip {
    /// A one-line label; `text` carries its own padding.
    pub fn label(text: &str) -> Self {
        Self {
            rows: vec![TipRow::Spans(vec![TipSpan::new(text, TipTone::Title)])],
            anchor: TipAnchor::Above,
        }
    }

    /// The card every painter draws in an area `area_w` cells wide: the rows
    /// on the tooltip's fill inside a cell of padding, each cut to the room, a
    /// heading's right run flush to the widest body row, a rule across, the
    /// title bold. An agent's card is [`MIN_CARD_W`] to [`MAX_CARD_W`] wide.
    pub fn card(&self, theme: &Theme, area_w: u16) -> CellGrid {
        let (min_w, max_w) = match self.anchor {
            TipAnchor::Below => (MIN_CARD_W, MAX_CARD_W),
            TipAnchor::Above => (0, u16::MAX),
        };
        let room = area_w.clamp(min_w, max_w).saturating_sub(2 * CARD_PAD);
        let mut rows = self.rows.clone();
        for row in &mut rows {
            match row {
                TipRow::Spans(spans) => fit(spans, room),
                TipRow::Heading { left, right } => {
                    fit(left, room.saturating_sub(HEADING_GAP + cells(&right.text)));
                }
                TipRow::Rule => {}
            }
        }
        let body_w = rows
            .iter()
            .filter_map(|row| match row {
                TipRow::Spans(spans) => Some(width(spans)),
                TipRow::Heading { .. } | TipRow::Rule => None,
            })
            .max()
            .unwrap_or(0);
        let content_w = rows.iter().fold(body_w, |w, row| match row {
            TipRow::Heading { left, right } => {
                w.max(width(left) + HEADING_GAP + cells(&right.text))
            }
            TipRow::Spans(_) | TipRow::Rule => w,
        });
        let mut grid = CellGrid::new(
            (content_w + 2 * CARD_PAD).max(min_w),
            u16::try_from(rows.len())
                .unwrap_or(u16::MAX)
                .saturating_add(2 * CARD_PAD),
        );
        grid.fill(theme.ui.tooltip_bg);
        let put = |grid: &mut CellGrid, at: (u16, u16), s: &TipSpan| {
            grid.put(at, &s.text, s.tone.rgb(theme), s.tone == TipTone::Title)
        };
        for (y, row) in (CARD_PAD..).zip(&rows) {
            match row {
                TipRow::Spans(spans) => {
                    spans
                        .iter()
                        .fold(CARD_PAD, |x, s| put(&mut grid, (x, y), s));
                }
                TipRow::Heading { left, right } => {
                    left.iter().fold(CARD_PAD, |x, s| put(&mut grid, (x, y), s));
                    put(
                        &mut grid,
                        (CARD_PAD + content_w - cells(&right.text), y),
                        right,
                    );
                }
                TipRow::Rule => {
                    let rule = RULE.repeat(usize::from(content_w));
                    grid.put((CARD_PAD, y), &rule, Some(theme.ui.tooltip_dim), false);
                }
            }
        }
        grid
    }
}

/// Cells of padding around a card's rows.
const CARD_PAD: u16 = 1;
/// The fewest cells between a heading's two runs.
const HEADING_GAP: u16 = 2;
/// The narrowest an agent's card is, in cells.
pub(crate) const MIN_CARD_W: u16 = 20;
/// The widest an agent's card is, in cells: what the stats row of a week's
/// session needs (`a_card_holds_its_own_rows_whole`), so a long name makes no
/// card wider.
const MAX_CARD_W: u16 = 50;
/// The line a [`TipRow::Rule`] draws, a cell at a time.
const RULE: &str = "\u{2500}";

/// Where a card of `card` cells, [laid out](Tooltip::card) for `area`'s width,
/// opens by the pointer at `pointer` inside `area`: an agent's card below the
/// pointer, flipping above when it would cross the bottom; a label above,
/// flipping below when it would cross the top; either just right of the
/// pointer, flipping left when it would cross the right edge. The card is at
/// most `area` tall; a painter clips what still overflows.
pub fn place(card: CellRect, pointer: (u16, u16), area: CellRect, anchor: TipAnchor) -> CellRect {
    let (mx, my) = pointer;
    let (w, h) = (card.w, card.h.min(area.h));
    let y = match anchor {
        TipAnchor::Below => {
            let below = my.saturating_add(1);
            if below.saturating_add(h) > area.y + area.h {
                my.saturating_sub(h).max(area.y)
            } else {
                below
            }
        }
        TipAnchor::Above => {
            if my < area.y + h {
                my.saturating_add(1)
            } else {
                my.saturating_sub(h)
            }
        }
    };
    let right = mx.saturating_add(POINTER_GAP);
    let x = if right.saturating_add(w) > area.x + area.w {
        mx.saturating_sub(w + 1)
    } else {
        right
    };
    CellRect { x, y, w, h }
}

/// Cells from the pointer to a card opening right of it.
const POINTER_GAP: u16 = 2;

/// The tooltip for what `hit` names at `now`; `None` for the star, whose click
/// is its whole story, and for an agent or gateway gone from `office`, the whole
/// office. `pets` is the shown floor's at `now`
/// ([`crate::floor::OfficeSession::showing_pets`]).
pub fn for_hit(
    hit: SceneHit<'_>,
    office: &SceneState,
    now: SystemTime,
    pets: PetInputs<'_>,
) -> Option<Tooltip> {
    match hit {
        SceneHit::Figure(HoverTarget::Agent(id)) => agent(office, *id, now),
        SceneHit::Figure(&HoverTarget::Pet(PetHover { kind, anim, .. })) => {
            let on_cooldown = pets.petting.is_some();
            // The hover was drawn from `pets.pet`, so the kinds agree and the
            // `default_name` arm is not a live path.
            let name = pets
                .pet
                .map_or_else(|| kind.default_name(), |p| p.name.as_str());
            Some(pet(kind, anim, on_cooldown, name))
        }
        SceneHit::Figure(HoverTarget::Mascot(key)) => {
            GatewayCard::of(office, key).map(|card| Tooltip::label(&mascot_text(&card)))
        }
        SceneHit::Coffee => Some(coffee()),
        SceneHit::Furniture(label) => Some(Tooltip::label(&format!(" {label} "))),
        SceneHit::Star => None,
    }
}

/// An agent's card: its source's tag, label and suffix, then its state and
/// tool, what it works on, under whom, where, on which model, and its
/// session's stats. `office` is the whole office, not a floor's projection: a
/// lead may work on another floor, and is named as that floor's badges name it,
/// its namesakes counted on its own floor ([`FloorNamesakes`]).
pub fn agent(office: &SceneState, id: AgentId, now: SystemTime) -> Option<Tooltip> {
    let agent = office.agents.get(&id)?;
    let kind = RungKind::of(agent);
    let mut state = vec![TipSpan::new(
        format!("{} {}", kind.glyph(), kind.word()),
        TipTone::Rung(kind),
    )];
    let mut detail: Option<String> = None;
    match activity(agent) {
        Some(ActivityState::Running {
            item:
                Some(ToolUse {
                    detail: Some(d),
                    kind: tool_kind,
                    ..
                }),
        }) => {
            state.push(TipSpan::new(" \u{b7} ", TipTone::Plain));
            state.push(TipSpan::new(one_line(d.tool()), TipTone::Tool(*tool_kind)));
            detail = d.target().map(one_line);
        }
        Some(ActivityState::RequiresAction {
            reason: Some(reason),
        }) => detail = Some(format!("?{}", one_line(reason))),
        _ => {}
    }
    let dim = |text: String| TipSpan::new(text, TipTone::Dim);
    let prefix = descriptor_for(agent.source.as_ref()).map_or("??", |d| d.label_prefix);
    let mut rows = vec![
        TipRow::Heading {
            left: vec![
                TipSpan::new(BADGE_MARKER, TipTone::Source(prefix)),
                TipSpan::new(format!("{prefix:<2} {}", agent.label), TipTone::Title),
            ],
            right: TipSpan::new(Suffix::of(agent.agent_id).tail(), TipTone::Dim),
        },
        TipRow::Rule,
        TipRow::Spans(state),
    ];
    if let Some(d) = detail {
        rows.push(TipRow::Spans(vec![TipSpan::new(
            format!("  {d}"),
            TipTone::Text,
        )]));
    }
    if let Some(parent) = agent.parent_id.and_then(|p| office.agents.get(&p)) {
        let suffix = FloorNamesakes::of(office).nameplate(parent).suffix();
        rows.push(TipRow::Spans(vec![
            dim(format!("{} under ", Icon::Child.terminal())),
            dim(parent.label.to_string()).giving(End::Last),
            dim(suffix.map(Suffix::tail).unwrap_or_default()),
        ]));
    }
    // Not `unknown_cwd`, which is false for a subagent whose start names no
    // folder.
    if !agent.cwd.as_os_str().is_empty() {
        rows.push(TipRow::Spans(vec![
            dim(format!("{} ", Icon::Folder.terminal())),
            dim(agent.cwd.to_string_lossy().into_owned()).giving(End::First),
        ]));
    }
    let model = agent.model.as_deref().unwrap_or_default();
    let effort = shown_effort(agent, now).unwrap_or_default();
    if !(model.is_empty() && effort.is_empty()) {
        let sep = if model.is_empty() || effort.is_empty() {
            ""
        } else {
            " \u{b7} "
        };
        rows.push(TipRow::Spans(vec![
            dim(format!("{} ", Icon::Star.terminal())),
            dim(model.to_owned()).giving(End::Last),
            dim(format!("{sep}{effort}")),
        ]));
    }
    let session_secs = now
        .duration_since(agent.created_at)
        .unwrap_or_default()
        .as_secs();
    let mut stats = format!(
        "{} {} \u{b7} {} call{}",
        Icon::Clock.terminal(),
        crate::neon_sign::compact_hms(session_secs),
        agent.tool_call_count,
        if agent.tool_call_count == 1 { "" } else { "s" }
    );
    // Skipped at zero so sources with no usage wire keep their card unchanged.
    if agent.tokens_used > 0 {
        stats.push_str(&format!(
            " \u{b7} \u{3a3} {} tok",
            crate::token_meter::compact_tokens(agent.tokens_used)
        ));
    }
    // Fresh agents show no running-% meter — the % is noise before ~5s of accounting.
    if kind == RungKind::Running && session_secs >= 5 {
        // `running_ms` takes in a span only when it ends.
        let running_ms = agent.running_ms + crate::anim::elapsed_ms(now, agent.state_started_at);
        let pct = ((running_ms / 1000) * 100 / session_secs).min(100);
        let filled = (pct as usize * 5).div_ceil(100).min(5);
        let meter =
            Icon::MeterOn.terminal().repeat(filled) + &Icon::MeterOff.terminal().repeat(5 - filled);
        stats.push_str(&format!(" \u{b7} {meter} {pct}%"));
    }
    rows.push(TipRow::Spans(vec![dim(stats)]));
    Some(Tooltip {
        rows,
        anchor: TipAnchor::Below,
    })
}

/// How long an effort observation stays fresh. A carrier that re-stamps per turn
/// or per call keeps it fresh only while those observations keep coming: a gap
/// longer than this (a long tool run or turn, an idle session) drops the level off
/// the ★ row, as does a carrier that fires only on a change (omp's) — cosmetic,
/// accepted.
const EFFORT_TTL_SECS: u64 = 600;

/// What the ★ row's effort shows while ultracode is on.
const ULTRACODE_LABEL: &str = "ultra";

/// The agent's effort: ultracode's label while it is on, else its level IF
/// still fresh. The ONE rule the ★ row's effort reads, so the tooltip never
/// shows an effort gone stale.
fn shown_effort(slot: &pixtuoid_core::AgentSlot, now: SystemTime) -> Option<&str> {
    if slot.ultracode {
        return Some(ULTRACODE_LABEL);
    }
    slot.effort.as_ref().and_then(|obs| {
        let fresh = now
            .duration_since(obs.seen_at)
            .map(|d| d.as_secs() <= EFFORT_TTL_SECS)
            // A future-stamped observation (clock skew) counts as fresh.
            .unwrap_or(true);
        fresh.then_some(&*obs.value)
    })
}

/// The coffee machine's label.
pub fn coffee() -> Tooltip {
    Tooltip::label(&format!(" {} Buy Ivan a coffee ", Icon::Coffee.terminal()))
}

/// A pet's label: its reaction while a petting plays, else what it is doing,
/// else its name.
pub fn pet(kind: PetKind, anim: crate::pack::Piece, on_cooldown: bool, name: &str) -> Tooltip {
    let idle = format!(" {name} ");
    let text: &str = if on_cooldown {
        match kind {
            PetKind::Cat => " purr... ",
            PetKind::Dog => " woof! ",
        }
    } else if anim == kind.sleep_anim() {
        " Shhh... sleeping "
    } else if anim == kind.sit_anim() {
        " Pet me! "
    } else {
        &idle
    };
    Tooltip::label(text)
}

/// The gateway mascot's label. The verb keys on `running` — see
/// [`GatewayCard::running`] for why the turn state, not the session count — and
/// `degraded` outranks running/idle.
pub fn mascot_text(card: &GatewayCard) -> String {
    let &GatewayCard {
        name,
        ref instance,
        running,
        degraded,
        active_sessions,
    } = card;
    // `OpenClaw:19789` — `instance` is set only when there IS a sibling to tell
    // apart, so the single-gateway label stays byte-unchanged.
    let name = match instance {
        Some(i) => format!("{name}:{i}"),
        None => name.to_string(),
    };
    let verb = if degraded {
        "model error"
    } else if running {
        "running"
    } else {
        "idle"
    };
    if active_sessions > 1 {
        format!(" {name} gateway \u{b7} {verb} \u{b7} {active_sessions} sessions ")
    } else {
        format!(" {name} gateway \u{b7} {verb} ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_dossier_shows_ultra_while_ultracode_is_on_else_the_fresh_level() {
        use pixtuoid_core::state::{ActivityState, EffortObservation};
        let t0 = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let id = AgentId::from_transcript_path("/tip/ultracode.jsonl");
        let mut slot = crate::character::test_support::make_slot(id, ActivityState::Idle);
        slot.effort = Some(EffortObservation::new("xhigh".into(), t0));
        slot.ultracode = true;
        let long_after = t0 + std::time::Duration::from_secs(EFFORT_TTL_SECS + 1);
        assert_eq!(shown_effort(&slot, long_after), Some("ultra"));
        slot.ultracode = false;
        assert_eq!(shown_effort(&slot, t0), Some("xhigh"));
    }

    /// The body rows of `tip`, uncut.
    fn texts(tip: &Tooltip) -> Vec<String> {
        let of = |row: &TipRow| match row {
            TipRow::Spans(spans) => Some(spans.iter().map(|s| s.text.as_str()).collect()),
            TipRow::Heading { .. } | TipRow::Rule => None,
        };
        tip.rows.iter().filter_map(of).collect()
    }

    /// The card's `★` row shows the effort whether or not a model is known.
    #[test]
    fn the_cards_star_row_shows_the_effort_with_or_without_a_model() {
        use pixtuoid_core::state::EffortObservation;
        let now = SystemTime::UNIX_EPOCH;
        let id = AgentId::from_transcript_path("/tip/star.jsonl");
        let star_row = |model: Option<&str>, ultracode: bool| {
            let mut office = SceneState::uniform(1);
            let mut slot = crate::character::test_support::make_slot(id, ActivityState::Idle);
            slot.model = model.map(std::sync::Arc::from);
            slot.effort = Some(EffortObservation::new("xhigh".into(), now));
            slot.ultracode = ultracode;
            office.agents.insert(id, slot);
            let tip = agent(&office, id, now).expect("the agent's card");
            (texts(&tip).into_iter()).find(|text| text.starts_with('\u{2605}'))
        };
        let row = |model: Option<&str>, ultracode| star_row(model, ultracode).unwrap_or_default();
        assert_eq!(
            row(Some("claude-fable-5"), false),
            "\u{2605} claude-fable-5 \u{b7} xhigh"
        );
        assert_eq!(row(None, false), "\u{2605} xhigh");
        assert_eq!(row(None, true), "\u{2605} ultra");
    }

    /// The `▤` row of the card of an agent in `cwd`.
    fn folder_row(cwd: &str, unknown_cwd: bool) -> Option<String> {
        let mut slot = crate::character::test_support::make_slot_cwd("/tip/folder.jsonl", cwd);
        slot.unknown_cwd = unknown_cwd;
        let id = slot.agent_id;
        let mut office = SceneState::uniform(1);
        office.agents.insert(id, slot);
        let tip = agent(&office, id, SystemTime::UNIX_EPOCH).expect("the agent's card");
        (texts(&tip).into_iter()).find(|text| text.starts_with('\u{25a4}'))
    }

    /// The card's `▤` row is left out while no folder is known, which
    /// `unknown_cwd` does not say of a subagent whose start names none.
    #[test]
    fn the_cards_folder_row_is_left_out_without_a_folder() {
        assert_eq!(
            folder_row("/repo", false).as_deref(),
            Some("\u{25a4} /repo")
        );
        for unknown_cwd in [false, true] {
            assert_eq!(folder_row("", unknown_cwd), None, "{unknown_cwd}");
        }
    }

    /// The stats row of `slot`'s card, `secs` after its session began.
    fn stats_row(slot: pixtuoid_core::AgentSlot, secs: u64) -> String {
        let (id, now) = (slot.agent_id, slot.created_at + Duration::from_secs(secs));
        let mut office = SceneState::uniform(1);
        office.agents.insert(id, slot);
        let tip = agent(&office, id, now).expect("the agent's card");
        texts(&tip).pop().expect("a stats row")
    }

    /// Every letter of a card is text, so it holds WCAG AA's text contrast
    /// (<https://www.w3.org/TR/WCAG22/#contrast-minimum>) whatever the source.
    #[test]
    fn every_letter_of_an_agents_card_reads_in_every_theme() {
        use palette::color_difference::Wcag21RelativeContrast as _;
        for source in pixtuoid_core::source::registry::REGISTRY {
            let id = AgentId::from_transcript_path("/p/a.jsonl");
            let mut slot = crate::character::test_support::make_slot(id, ActivityState::Idle);
            slot.source = std::sync::Arc::from(source.name);
            let now = slot.created_at;
            let mut office = SceneState::uniform(1);
            office.agents.insert(id, slot);
            let tip = agent(&office, id, now).expect("the agent's card");
            for theme in crate::theme::ALL_THEMES {
                let (card, ground) = (tip.card(theme, u16::MAX), theme.ui.tooltip_bg.srgb());
                let cells = (0..card.height())
                    .flat_map(|y| (0..card.width()).map(move |x| (x, y)))
                    .filter_map(|(x, y)| card.get(x, y));
                for cell in cells.filter(|c| c.symbol.contains(char::is_alphanumeric)) {
                    let ink = cell.fg.unwrap_or(theme.ui.tooltip_text).srgb();
                    assert!(
                        ink.has_min_contrast_text(ground),
                        "{} in {}: {:?} is {:.2}:1",
                        source.name,
                        theme.name,
                        cell.symbol,
                        ink.relative_contrast(ground)
                    );
                }
            }
        }
    }

    #[test]
    fn the_cards_meter_counts_the_open_span() {
        let mut slot = crate::character::test_support::make_slot(
            AgentId::from_transcript_path("/tip/busy.jsonl"),
            ActivityState::Running { item: None },
        );
        slot.running_ms = 10_000;
        slot.state_started_at = slot.created_at + Duration::from_secs(20);
        let row = stats_row(slot, 40);
        assert!(row.ends_with("75%"), "10 s, then 20 s, of 40: {row}");
    }

    #[test]
    fn the_cards_calls_count_one_as_one() {
        for (calls, words) in [(0, "0 calls"), (1, "1 call"), (2, "2 calls")] {
            let mut slot = crate::character::test_support::make_slot(
                AgentId::from_transcript_path("/tip/calls.jsonl"),
                ActivityState::Idle,
            );
            slot.tool_call_count = calls;
            let row = stats_row(slot, 1);
            assert!(row.ends_with(words), "{row}");
        }
    }

    #[test]
    fn an_effort_is_shown_only_while_fresh() {
        use pixtuoid_core::state::{ActivityState, EffortObservation};
        let t0 = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let id = AgentId::from_transcript_path("/tip/ttl.jsonl");
        let mut slot = crate::character::test_support::make_slot(id, ActivityState::Idle);
        slot.effort = Some(EffortObservation::new("max".into(), t0));
        let at = |secs| t0 + std::time::Duration::from_secs(secs);
        assert_eq!(shown_effort(&slot, at(EFFORT_TTL_SECS)), Some("max"));
        assert_eq!(shown_effort(&slot, at(EFFORT_TTL_SECS + 1)), None);
    }

    fn span(text: &str, tone: TipTone) -> TipSpan {
        TipSpan::new(text, tone)
    }

    fn row(card: &CellGrid, y: u16) -> String {
        (0..card.width())
            .filter_map(|x| card.get(x, y).map(|c| c.symbol.clone()))
            .collect()
    }

    /// The card pads its rows a cell all round on the tooltip's fill, flushes
    /// a heading's right run to the widest row and draws a rule across.
    #[test]
    fn a_card_lays_its_rows_out_in_padded_cells() {
        let theme = crate::theme::ALL_THEMES[0];
        let tip = Tooltip {
            rows: vec![
                TipRow::Heading {
                    left: vec![span("ab", TipTone::Title)],
                    right: span("z", TipTone::Dim),
                },
                TipRow::Rule,
                TipRow::Spans(vec![span("0123456789", TipTone::Text)]),
            ],
            anchor: TipAnchor::Above,
        };
        let card = tip.card(theme, u16::MAX);
        assert_eq!((card.width(), card.height()), (12, 5));
        assert_eq!(row(&card, 1), " ab       z ");
        assert_eq!(row(&card, 2), format!(" {} ", "\u{2500}".repeat(10)));
        assert_eq!(row(&card, 3), " 0123456789 ");
        assert!((0..card.height()).all(|y| {
            (0..card.width())
                .all(|x| card.get(x, y).and_then(|c| c.bg) == Some(theme.ui.tooltip_bg))
        }));
        assert!(card.get(1, 1).is_some_and(|c| c.bold));
    }

    /// A tool's name and target and a reason show their line breaks and tabs
    /// as spaces on the card, whose cells draw no control, so a multi-line
    /// command's words stay apart.
    #[test]
    fn a_details_line_breaks_read_as_spaces() {
        let theme = crate::theme::ALL_THEMES[0];
        let id = AgentId::from_transcript_path("/tip/detail.jsonl");
        let card_rows = |state| {
            let mut office = SceneState::uniform(1);
            let slot = crate::character::test_support::make_slot(id, state);
            office.agents.insert(id, slot);
            let card = agent(&office, id, SystemTime::UNIX_EPOCH)
                .expect("the agent's card")
                .card(theme, u16::MAX);
            (0..card.height())
                .map(|y| row(&card, y))
                .collect::<Vec<_>>()
        };
        let running = ActivityState::Running {
            item: Some(ToolUse {
                tool_use_id: None,
                detail: Some("run\tall: cd crates\ncargo\ttest".into()),
                kind: ToolKind::Shell,
            }),
        };
        let rows = card_rows(running);
        for text in [" run all ", "  cd crates cargo test "] {
            assert!(rows.iter().any(|r| r.contains(text)), "{rows:#?}");
        }
        let asking = ActivityState::RequiresAction {
            reason: Some("allow\r\nthis".into()),
        };
        let rows = card_rows(asking);
        assert!(
            rows.iter().any(|r| r.contains("  ?allow this ")),
            "{rows:#?}"
        );
    }

    /// The painted rows of `tip` in an area `area_w` cells wide, with no
    /// padding.
    fn card_rows(tip: &Tooltip, area_w: u16) -> Vec<String> {
        let card = tip.card(crate::theme::ALL_THEMES[0], area_w);
        (CARD_PAD..card.height() - CARD_PAD)
            .map(|y| row(&card, y)[usize::from(CARD_PAD)..].trim_end().to_owned())
            .collect()
    }

    /// The card of an agent whose every name is long.
    fn long_card() -> Tooltip {
        use pixtuoid_core::state::EffortObservation;
        let now = SystemTime::UNIX_EPOCH;
        let mut office = two_floor_office();
        let long = |of: &str| format!("{of}{}", "\u{65e5}x".repeat(MAX_CARD_W.into()));
        let lead = seat(&mut office, ("lead", &long("cc\u{b7}lead")), (0, 0), None);
        seat(&mut office, ("twin", &long("cc\u{b7}lead")), (1, 0), None);
        let id = seat(
            &mut office,
            ("sub", &long("cc\u{b7}sub")),
            (2, 0),
            Some(lead),
        );
        if let Some(slot) = office.agents.get_mut(&id) {
            slot.state = ActivityState::Running {
                item: Some(ToolUse {
                    tool_use_id: None,
                    detail: Some(format!("{}: {}", long("mcp__"), long("on")).as_str().into()),
                    kind: ToolKind::Other,
                }),
            };
            slot.cwd = std::sync::Arc::from(std::path::Path::new(&format!("{}/app", long("/"))));
            slot.model = Some(long("model").into());
            slot.effort = Some(EffortObservation::new("max".into(), now));
        }
        agent(&office, id, now).expect("the agent's card")
    }

    /// The room that just holds the rest of the row is where the run that gives
    /// way has no cell of its own.
    #[test]
    fn a_row_shows_its_cut_at_every_room() {
        let run = |text: &str| TipSpan::new(text, TipTone::Dim);
        for end in [End::First, End::Last] {
            let row = || [run("* "), run("model").giving(end), run(" max")];
            let whole = width(&row());
            for room in 1..=whole {
                let mut spans = row();
                fit(&mut spans, room);
                let text: String = spans.iter().map(|s| s.text.as_str()).collect();
                assert!(cells(&text) <= room, "{end:?} {room}: {text:?}");
                assert_eq!(
                    text.contains('\u{2026}'),
                    room < whole,
                    "{end:?} {room}: {text:?}"
                );
            }
        }
    }

    /// A row wider than its card says it was cut, whatever it holds and however
    /// narrow the area; what a cut would hide is kept: a name's suffix, a
    /// folder's end, the effort.
    #[test]
    fn every_row_of_a_card_fits_it_or_shows_its_cut() {
        let tip = long_card();
        let tail = |key: &str| {
            let id = AgentId::from_transcript_path(&format!("/p/{key}.jsonl"));
            Suffix::of(id).tail()
        };
        for area_w in MIN_CARD_W..=2 * MAX_CARD_W {
            let card = tip.card(crate::theme::ALL_THEMES[0], area_w);
            assert_eq!(card.width(), area_w.min(MAX_CARD_W), "it takes its room");
            let rows = card_rows(&tip, area_w);
            let ends = [
                tail("sub"),
                RULE.to_owned(),
                "\u{2026}".to_owned(),
                "\u{2026}".to_owned(),
                tail("lead"),
                "/app".to_owned(),
                "max".to_owned(),
            ];
            for (row, end) in rows.iter().zip(&ends) {
                assert!(
                    row.ends_with(end.as_str()),
                    "{area_w}: {row:?} ends {end:?}"
                );
                let marked = row.contains('\u{2026}') || row.starts_with(RULE);
                assert!(marked, "{area_w}: {row:?} is cut");
            }
            let stats = rows.get(ends.len()).expect("the stats");
            assert!(
                stats.ends_with("0 calls") || stats.ends_with('\u{2026}'),
                "{stats:?}"
            );
            let label = Tooltip::label(&"x".repeat(MAX_CARD_W.into()));
            let rows = card_rows(&label, area_w);
            let whole = area_w >= MAX_CARD_W + 2 * CARD_PAD;
            assert_ne!(rows[0].ends_with('\u{2026}'), whole, "{area_w}: {rows:?}");
        }
    }

    /// The stats of a week's session are whole on its card.
    #[test]
    fn a_card_holds_its_own_rows_whole() {
        const WEEK: u64 = 7 * 24 * 3600 + 59 * 60;
        let mut slot = crate::character::test_support::make_slot(
            AgentId::from_transcript_path("/tip/week.jsonl"),
            ActivityState::Running { item: None },
        );
        slot.tool_call_count = 9_999;
        slot.tokens_used = 999_000_000;
        slot.running_ms = WEEK * 1000;
        let (id, now) = (slot.agent_id, slot.created_at + Duration::from_secs(WEEK));
        let mut office = SceneState::uniform(1);
        office.agents.insert(id, slot);
        let tip = agent(&office, id, now).expect("the agent's card");
        let rows = card_rows(&tip, u16::MAX);
        assert!(rows.iter().all(|r| !r.contains('\u{2026}')), "{rows:#?}");
        let stats = rows.last().expect("the stats");
        assert!(stats.ends_with("100%"), "{stats:?}");
        assert_eq!(
            cells(stats) + 2 * CARD_PAD,
            MAX_CARD_W,
            "no wider than they need"
        );
    }

    /// An office of two four-desk floors.
    fn two_floor_office() -> SceneState {
        let mut capacities = [0; pixtuoid_core::state::MAX_FLOORS];
        capacities[..2].copy_from_slice(&[4, 4]);
        SceneState::new(capacities)
    }

    /// Seat `key`, labelled `label`, at `desk` on `floor`, under `lead`.
    fn seat(
        office: &mut SceneState,
        (key, label): (&str, &str),
        (desk, floor): (usize, usize),
        lead: Option<AgentId>,
    ) -> AgentId {
        let id = AgentId::from_transcript_path(&format!("/p/{key}.jsonl"));
        let mut a = crate::character::test_support::make_slot(id, ActivityState::Idle);
        a.label = label.into();
        a.desk = Some(pixtuoid_core::state::FloorDesk::new(floor, desk));
        a.parent_id = lead;
        office.agents.insert(id, a);
        id
    }

    /// `id`'s whole nameplate on `floor`, as that floor's projection counts
    /// it: the name its badge cuts to fit.
    fn floor_nameplate(office: &SceneState, floor: usize, id: AgentId) -> String {
        let floor_scene = crate::floor::project_floor_scene(office, floor);
        let projection = floor_scene.scene();
        crate::nameplate::Namesakes::of(projection.agents.values())
            .nameplate(&projection.agents[&id])
            .to_string()
    }

    /// The `↳ under` rows of `office`'s card for `id`.
    fn lineage(office: &SceneState, id: AgentId) -> Vec<String> {
        let tip = agent(office, id, SystemTime::UNIX_EPOCH).expect("the agent's card");
        let mut rows = texts(&tip);
        rows.retain(|text| text.contains("under"));
        rows
    }

    /// A card names its subagent's lead as the lead's badge does, apart from
    /// another lead of that repo.
    #[test]
    fn a_subagents_card_names_its_lead_by_its_nameplate() {
        let mut office = two_floor_office();
        let lead = seat(&mut office, ("lead", "cc\u{b7}api"), (0, 0), None);
        seat(&mut office, ("other-lead", "cc\u{b7}api"), (1, 0), None);
        let sub = seat(&mut office, ("sub", "subagent"), (2, 0), Some(lead));
        let named = floor_nameplate(&office, 0, lead);
        assert!(named.len() > "cc\u{b7}api".len(), "premise: {named:?}");
        assert_eq!(lineage(&office, sub), [format!("\u{21b3} under {named}")]);
    }

    /// A namesake upstairs leaves the lead's badge bare, and so its card name.
    #[test]
    fn a_subagents_card_counts_its_leads_floor() {
        let mut office = two_floor_office();
        let lead = seat(&mut office, ("lead", "cc\u{b7}api"), (0, 0), None);
        let sub = seat(&mut office, ("sub", "subagent"), (1, 0), Some(lead));
        seat(&mut office, ("upstairs", "cc\u{b7}api"), (0, 1), None);
        let named = floor_nameplate(&office, 0, lead);
        assert_eq!(lineage(&office, sub), [format!("\u{21b3} under {named}")]);
    }

    /// An agent's card is at least [`MIN_CARD_W`] wide; a label is its text.
    #[test]
    fn an_agents_card_is_never_narrower_than_its_minimum() {
        let theme = crate::theme::ALL_THEMES[0];
        let label = Tooltip::label("hi");
        assert_eq!(label.card(theme, u16::MAX).width(), 4);
        let card = Tooltip {
            anchor: TipAnchor::Below,
            ..label
        };
        assert_eq!(card.card(theme, u16::MAX).width(), MIN_CARD_W);
    }

    /// A card opens right of the pointer below (a label above) and flips
    /// where it would cross the area's edge.
    #[test]
    fn a_card_flips_off_the_areas_edges() {
        let area = CellRect {
            x: 0,
            y: 0,
            w: 80,
            h: 24,
        };
        let card = CellRect {
            w: 20,
            h: 5,
            ..CellRect::default()
        };
        let at = |pointer, anchor| place(card, pointer, area, anchor);
        assert_eq!(
            at((10, 5), TipAnchor::Below),
            CellRect {
                x: 12,
                y: 6,
                w: 20,
                h: 5
            }
        );
        assert_eq!(at((10, 22), TipAnchor::Below).y, 17);
        assert_eq!(at((70, 5), TipAnchor::Below).x, 49);
        assert_eq!(at((10, 10), TipAnchor::Above).y, 5);
        assert_eq!(at((10, 2), TipAnchor::Above).y, 3);
    }
}
