//! The agent-dashboard popup painter (ratatui). Pure presentation over the
//! pre-built row list from `panels::dashboard`; all model / fold / selection logic
//! lives there.

use std::time::SystemTime;

use pixtuoid_core::source::registry::descriptor_for;
use pixtuoid_core::state::{ActivityState, ToolUse};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{
    Overflow, Panel, SOURCE_TAG_W, left_right, marquee_or_truncate, source_tag, to_color, up_down,
};
use crate::panels::dashboard::{DASHBOARD_VIEWPORT_ROWS, DashboardFrame, DashboardRow};
use pixtuoid_scene::display::Icon;
use pixtuoid_scene::display::text::{cells, one_line};
use pixtuoid_scene::footer::{FooterTone, RungKind};
use pixtuoid_scene::theme::Theme;

/// The floor cell of an unseated agent, on no floor yet.
const UNSEATED: &str = "—";
const POPUP_W: u16 = 76;
/// A row's cells beside its two texts, which halve the rest: the source's tag
/// with its gap, ` F1  `, and the state's sign with its gap.
const FIXED_W: usize = SOURCE_TAG_W + " ".len() + " F1  ".len() + "x ".len();

pub(crate) fn paint_dashboard(
    f: &mut ratatui::Frame<'_>,
    frame: &DashboardFrame,
    now: SystemTime,
    bounds: Rect,
    theme: &Theme,
) {
    let &DashboardFrame {
        open: _,
        ref rows,
        selected,
        scroll,
    } = frame;
    if rows.is_empty() {
        /// Fits "No agents".
        const EMPTY_W: u16 = 24;
        Panel {
            title: Some("Agents"),
            content_w: EMPTY_W,
            above: vec![],
            list: vec![Line::from(Span::styled(
                "No agents",
                Style::default().fg(to_color(theme.ui.label_idle)),
            ))],
            below: vec![],
            overflow: Overflow::None,
        }
        .paint(f, bounds, theme);
        return;
    }

    let Some(inner_w) = Panel::inner_width(bounds, POPUP_W) else {
        return;
    };
    let title = format!(
        " Agents ({})  [{} {} {} {} esc] ",
        rows.len(),
        up_down(),
        left_right(),
        crate::panels::keys::DASHBOARD_FOLD_ALL,
        Icon::Enter.terminal()
    );
    // Build EVERY row; `Panel::paint` windows the list at the real inner height,
    // follows the selection, and appends the `⋮ N more ▾` cue. A `None` selection
    // (unselected OR exited) keeps the persisted scroll.
    let selected_idx = selected.and_then(|s| rows.iter().position(|r| r.agent_id == s));
    let list: Vec<Line<'static>> = rows
        .iter()
        .map(|row| {
            let is_selected = selected == Some(row.agent_id);
            dashboard_line(row, is_selected, now, inner_w, theme)
        })
        .collect();
    Panel {
        title: Some(&title),
        content_w: POPUP_W,
        above: vec![],
        list,
        below: vec![],
        overflow: Overflow::Follow {
            selected: selected_idx,
            scroll,
            cap: Some(DASHBOARD_VIEWPORT_ROWS as u16),
        },
    }
    .paint(f, bounds, theme);
}

fn dashboard_line(
    row: &DashboardRow,
    is_selected: bool,
    now: SystemTime,
    inner_w: u16,
    theme: &Theme,
) -> Line<'static> {
    let texts_w = usize::from(inner_w).saturating_sub(FIXED_W);
    let name_w = texts_w / 2;
    let (prefix, count) = if !row.can_fold() {
        let indent = if row.depth == 0 { "  " } else { "  └ " };
        (indent.to_string(), String::new())
    } else if row.collapsed {
        let marker = Icon::Pointer.terminal();
        (format!("{marker} "), format!(" ({})", row.child_count))
    } else {
        (format!("{} ", Icon::Fold.terminal()), String::new())
    };
    // A row the marquee doesn't scroll is cut as a badge is, so a namesake
    // keeps the suffix that tells it apart.
    let shown = if is_selected {
        std::borrow::Cow::Owned(row.name.to_string())
    } else {
        let room = name_w.saturating_sub(usize::from(cells(&prefix) + cells(&count)));
        row.name.fit(u16::try_from(room).unwrap_or(u16::MAX))
    };
    let mut label_cell =
        marquee_or_truncate(&format!("{prefix}{shown}{count}"), name_w, is_selected, now);
    // By cells, since a wide character takes two.
    label_cell.extend(std::iter::repeat_n(
        ' ',
        name_w.saturating_sub(cells(&label_cell).into()),
    ));

    let rung = RungKind::from(row.activity.as_ref());
    let text = match &row.activity {
        Some(ActivityState::Running {
            item: Some(ToolUse {
                detail: Some(d), ..
            }),
        }) => one_line(&d.display()),
        Some(ActivityState::RequiresAction { reason: Some(why) }) => one_line(why),
        _ => rung.word().to_lowercase(),
    };
    let color = FooterTone::Rung(rung).rgb(theme);
    let state_cell = format!(
        "{} {}",
        rung.glyph(),
        marquee_or_truncate(&text, texts_w - name_w, is_selected, now)
    );

    let base = if is_selected {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default()
    };

    let label_prefix = descriptor_for(row.source.as_ref()).map_or("??", |d| d.label_prefix);

    let [marker, letters] = source_tag(label_prefix, theme);
    Line::from(vec![
        marker,
        letters,
        Span::raw(" "),
        Span::styled(label_cell, base.fg(to_color(color))),
        Span::styled(
            format!(
                " {:<3} ",
                row.floor
                    .map_or_else(|| UNSEATED.to_owned(), |f| format!("F{}", f + 1))
            ),
            base.fg(to_color(theme.ui.neon_brand)),
        ),
        Span::styled(state_cell, base.fg(to_color(color))),
    ])
}

#[cfg(test)]
mod tests {
    use super::super::tests::slot_with;
    use super::*;
    use pixtuoid_core::AgentId;
    use pixtuoid_core::state::ToolKind;
    use pixtuoid_scene::nameplate::{Nameplate, Namesakes};
    use pixtuoid_scene::theme::NORMAL;
    use std::sync::Arc;

    /// The name's cells in a full panel.
    const NAME_W: usize = (POPUP_W as usize - FIXED_W) / 2;

    /// Running a tool whose detail is `detail`.
    fn running(detail: Option<&str>) -> ActivityState {
        ActivityState::Running {
            item: Some(ToolUse {
                tool_use_id: None,
                detail: detail.map(Into::into),
                kind: ToolKind::Other,
            }),
        }
    }

    /// The row of a lone agent labelled `label`.
    fn make_row(source: &str, activity: ActivityState, label: &str) -> DashboardRow {
        let slot = slot_with(ActivityState::Idle, label);
        row_named(source, activity, Namesakes::of([&slot]).nameplate(&slot))
    }

    fn row_named(source: &str, activity: ActivityState, name: Nameplate) -> DashboardRow {
        DashboardRow {
            agent_id: AgentId::from_transcript_path("/x.jsonl"),
            depth: 0,
            name,
            source: Arc::from(source),
            floor: Some(0),
            activity: Some(activity),
            child_count: 0,
            collapsed: false,
        }
    }

    #[test]
    fn the_floor_cell_reads_the_floor_or_a_dash_while_unseated() {
        let mut row = make_row("cc", ActivityState::Idle, "cc\u{b7}a");
        let cell = |row: &DashboardRow| {
            let line = dashboard_line(row, false, SystemTime::UNIX_EPOCH, POPUP_W, &NORMAL);
            line.spans[4].content.to_string()
        };
        assert_eq!(cell(&row), " F1  ");
        row.floor = None;
        assert_eq!(cell(&row), " \u{2014}   ");
    }

    #[test]
    fn only_a_root_with_subagents_wears_a_fold_marker() {
        let cell = |depth, child_count, collapsed| {
            let row = DashboardRow {
                depth,
                child_count,
                collapsed,
                ..make_row("cc", ActivityState::Idle, "a")
            };
            let line = dashboard_line(&row, false, SystemTime::UNIX_EPOCH, POPUP_W, &NORMAL);
            line.spans[3].content.trim_end().to_owned()
        };
        assert_eq!(cell(0, 2, false), "\u{25be} a");
        assert_eq!(cell(0, 2, true), "\u{25b8} a (2)");
        assert_eq!(cell(0, 0, false), "  a");
        assert_eq!(cell(0, 0, true), "  a");
        assert_eq!(cell(1, 2, false), "  \u{2514} a");
    }

    /// A lone label one char past the column keeps its source prefix: only a
    /// namesake's suffix is kept by cutting the label.
    #[test]
    fn a_lone_label_just_past_the_column_keeps_its_source_prefix() {
        let label = format!("cc\u{b7}{}", "r".repeat(28));
        let row = make_row("cc", ActivityState::Idle, &label);
        let line = dashboard_line(&row, false, SystemTime::UNIX_EPOCH, POPUP_W, &NORMAL);
        let cell = line.spans[3].content.to_string();
        let room = NAME_W - 2;
        assert_eq!(
            cell.trim_start(),
            label.chars().take(room).collect::<String>()
        );
    }

    /// Two namesakes too long for the column keep their suffixes, cut as a
    /// badge is, so their rows stay apart.
    #[test]
    fn long_namesake_rows_keep_their_suffixes() {
        let label = "cc\u{b7}a-very-long-project-name-xyz";
        let a = slot_with(ActivityState::Idle, label);
        let mut b = slot_with(ActivityState::Idle, label);
        b.agent_id = AgentId::from_transcript_path("/p/namesake.jsonl");
        let namesakes = Namesakes::of([&a, &b]);
        let mut cells = Vec::new();
        for agent in [&a, &b] {
            let name = namesakes.nameplate(agent);
            let tail = name.suffix().expect("a namesake's suffix").tail();
            let row = row_named("cc", ActivityState::Idle, name);
            let line = dashboard_line(&row, false, SystemTime::UNIX_EPOCH, POPUP_W, &NORMAL);
            let cell = line.spans[3].content.to_string();
            assert_eq!(cell.chars().count(), NAME_W, "{cell:?}");
            assert!(cell.ends_with(&tail), "{cell:?}");
            assert!(cell.trim_start().starts_with("cc\u{b7}a-very"), "{cell:?}");
            cells.push(cell);
        }
        assert_ne!(cells[0], cells[1]);
    }

    /// A row wears its state: the name in its tone, then its sign and, on one
    /// line, what the agent does, or the state's word where nothing names it.
    #[test]
    fn a_row_reads_its_state_and_wears_its_tone() {
        let ui = &NORMAL.ui;
        let asking = |reason: Option<&str>| ActivityState::RequiresAction {
            reason: reason.map(Arc::from),
        };
        for (activity, state, reads, tone) in [
            (
                Some(running(None)),
                RungKind::Running,
                "running",
                ui.label_running,
            ),
            (
                Some(running(Some("cd a\nb"))),
                RungKind::Running,
                "cd a b",
                ui.label_running,
            ),
            (
                Some(asking(None)),
                RungKind::RequiresAction,
                "requires action",
                ui.label_requires_action,
            ),
            (
                Some(asking(Some("allow\r\nthis"))),
                RungKind::RequiresAction,
                "allow this",
                ui.label_requires_action,
            ),
            (
                Some(ActivityState::Idle),
                RungKind::Idle,
                "idle",
                ui.label_idle,
            ),
            (None, RungKind::Exiting, "exiting", ui.label_exiting),
        ] {
            let row = DashboardRow {
                activity,
                ..make_row("cc", ActivityState::Idle, "agent")
            };
            let line = dashboard_line(&row, false, SystemTime::UNIX_EPOCH, POPUP_W, &NORMAL);
            assert_eq!(line.spans[3].style.fg, Some(to_color(tone)), "{reads}");
            assert_eq!(line.spans[5].content, format!("{} {reads}", state.glyph()));
        }
    }

    #[test]
    fn dashboard_line_selected_reverses_name_and_state_not_tag() {
        let row = make_row("codex", running(None), "agent");
        let line = dashboard_line(&row, true, SystemTime::UNIX_EPOCH, POPUP_W, &NORMAL);
        let tag = &line.spans[..2];
        assert_eq!(tag[0].style.fg, Some(to_color(NORMAL.source.codex)));
        for span in tag {
            assert!(
                !span.style.add_modifier.contains(Modifier::REVERSED),
                "tag must not be reversed"
            );
        }
        assert!(
            line.spans[3]
                .style
                .add_modifier
                .contains(Modifier::REVERSED),
            "name must be reversed when selected"
        );
        assert!(
            line.spans[5]
                .style
                .add_modifier
                .contains(Modifier::REVERSED),
            "state must be reversed when selected"
        );
    }

    #[test]
    fn dashboard_line_unknown_source_falls_back_without_panic() {
        let row = make_row("not-a-source", ActivityState::Idle, "mystery");
        let line = dashboard_line(&row, false, SystemTime::UNIX_EPOCH, POPUP_W, &NORMAL);
        let (marker, letters) = (&line.spans[0], &line.spans[1]);
        assert_eq!(letters.content, "??", "an unknown source's letters");
        assert_eq!(
            marker.style.fg,
            Some(to_color(NORMAL.ui.label_idle)),
            "unknown source marker must fall back to label_idle"
        );
    }

    #[test]
    fn dashboard_line_selected_long_field_scrolls_unselected_truncates() {
        let long = "a-very-long-agent-name-that-far-exceeds-the-label-budget-here";
        let detail = "Edit: some/very/long/path/to/a/file/that/overflows.rs";
        let row = make_row("cc", running(Some(detail)), long);
        let unsel = dashboard_line(&row, false, SystemTime::UNIX_EPOCH, POPUP_W, &NORMAL);
        let name_unsel = unsel.spans[3].content.to_string();
        assert_eq!(name_unsel.chars().count(), NAME_W, "{name_unsel:?}");
        assert!(
            long.starts_with(name_unsel.trim()),
            "unselected long name must be cut to the column: {name_unsel:?}"
        );
        let t0 = SystemTime::UNIX_EPOCH;
        let t1 = SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(3000);
        let sel0 = dashboard_line(&row, true, t0, POPUP_W, &NORMAL);
        let sel1 = dashboard_line(&row, true, t1, POPUP_W, &NORMAL);
        let (n0, n1) = (
            sel0.spans[3].content.to_string(),
            sel1.spans[3].content.to_string(),
        );
        assert!(
            !n0.contains('\u{2026}'),
            "selected scrolling name must not ellipsize: {n0:?}"
        );
        assert_ne!(n0, n1, "selected name must animate across time");
        let (s0, s1) = (
            sel0.spans[5].content.to_string(),
            sel1.spans[5].content.to_string(),
        );
        assert_ne!(s0, s1, "selected state must animate across time");
    }

    /// The row reading `mark` as a screen `cols` wide shows it.
    fn shown(frame: &DashboardFrame, mark: &str, cols: u16, now: SystemTime) -> String {
        const ROWS: u16 = 24;
        let mut term =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(cols, ROWS)).unwrap();
        term.draw(|f| {
            paint_dashboard(f, frame, now, f.area(), &NORMAL);
        })
        .unwrap();
        let buf = term.backend().buffer();
        (0..ROWS)
            .map(|y| (0..cols).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .find(|line| line.contains(mark))
            .expect("the agent's row")
            .trim_end()
            .to_owned()
    }

    /// An agent walking out reads so, as on its badge and in the footer's
    /// count, whatever it last waited on.
    #[test]
    fn a_leaving_agents_row_reads_exiting() {
        use crate::panels::dashboard::{DashboardFolds, build_dashboard_rows};
        let reason = Some(Arc::from("permission"));
        let mut slot = slot_with(ActivityState::RequiresAction { reason }, "leaving");
        slot.exiting_at = Some(SystemTime::UNIX_EPOCH);
        let mut scene = pixtuoid_core::SceneState::uniform(16);
        scene.agents.insert(slot.agent_id, slot);
        let frame = DashboardFrame {
            open: true,
            rows: build_dashboard_rows(&scene, &DashboardFolds::default()),
            ..Default::default()
        };
        let line = shown(&frame, "leaving", 80, SystemTime::UNIX_EPOCH);
        let glyph = RungKind::Exiting.glyph();
        assert!(line.ends_with(&format!("{glyph} exiting")), "{line}");
    }

    /// A name in wide characters takes the cells its column has, so the
    /// columns after it stay under its neighbours'.
    #[test]
    fn a_wide_names_row_lines_up_with_its_neighbours() {
        let row = |label: &str, detail: &str| make_row("cc", running(Some(detail)), label);
        let frame = DashboardFrame {
            open: true,
            rows: vec![row("cc\u{b7}web", "plain"), row("cc\u{b7}项目", "wide")],
            ..Default::default()
        };
        let floor_at = |detail| {
            let line = shown(&frame, detail, 80, SystemTime::UNIX_EPOCH);
            let at = line.find("F1").expect("the floor's cell");
            line[..at].chars().count()
        };
        assert_eq!(floor_at("wide"), floor_at("plain"));
    }

    /// A detail longer than its column says so on a resting row, and on the
    /// selected one scrolls to its end, whatever width the panel has.
    #[test]
    fn a_long_detail_is_marked_as_cut_or_scrolls_to_its_end() {
        use super::super::{MARQUEE_END_PAUSE_MS, MARQUEE_MS_PER_CHAR};
        const DETAIL: &str = "Edit: /Users/dev/web/src/checkout/cart.rs";
        let row = |label: &str| DashboardRow {
            agent_id: AgentId::from_transcript_path(label),
            ..make_row("cc", running(Some(DETAIL)), label)
        };
        let rows = vec![row("resting"), row("chosen")];
        let frame = DashboardFrame {
            open: true,
            selected: Some(rows[1].agent_id),
            rows,
            scroll: 0,
        };
        // At least one whole cycle, in steps that cannot miss the hold at the tail.
        let cycle = 2 * (MARQUEE_END_PAUSE_MS + DETAIL.len() as u64 * MARQUEE_MS_PER_CHAR);
        // From the full panel down to a small desktop window's.
        for cols in [200, 76, 72, 60, 55, 40] {
            let resting = shown(&frame, "resting", cols, SystemTime::UNIX_EPOCH);
            assert!(resting.ends_with('\u{2026}'), "{cols} cells: {resting}");
            let ends = (0..cycle)
                .step_by(MARQUEE_END_PAUSE_MS as usize)
                .map(|ms| SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(ms))
                .any(|now| shown(&frame, "chosen", cols, now).ends_with("cart.rs"));
            assert!(ends, "{cols} cells: the file's name never shows");
        }
    }
}
