//! The first-run onboarding overlay painter (ratatui). Pure presentation over a
//! `panels::welcome::WelcomeRow` snapshot + an `elapsed_ms` clock that drives the
//! typewriter reveal and the staged "move-in" of roster rows.

use std::time::Duration;

use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{Overflow, Panel, cursor, source_tag, to_color, up_down};
use crate::panels::keys;
use crate::panels::welcome::OnboardingFrame;
use pixtuoid_scene::display::Icon;
use pixtuoid_scene::theme::Theme;

const WELCOME_W: u16 = 54;
const TYPE_MS_PER_CHAR: u64 = 38;
const ROW_LEAD_MS: u64 = 140;
const ROW_STAGGER_MS: u64 = 110;
const SUBTITLE: &str = "Let's move your agents in. Pick who walks in:";

/// When the list's row `i` shows, from the card's opening on.
fn row_shown_ms(i: usize) -> u64 {
    let typed = SUBTITLE.chars().count() as u64 * TYPE_MS_PER_CHAR;
    typed + ROW_LEAD_MS + i as u64 * ROW_STAGGER_MS
}

/// How long after opening a card of `rows` rows has shown them all, and its
/// keys with the last.
pub(crate) fn rows_shown_after(rows: usize) -> Duration {
    Duration::from_millis(row_shown_ms(rows.saturating_sub(1)))
}

pub(crate) fn paint_welcome(
    f: &mut ratatui::Frame<'_>,
    frame: &OnboardingFrame,
    bounds: Rect,
    theme: &Theme,
) {
    let &OnboardingFrame {
        open: _,
        ref rows,
        selected,
        elapsed_ms,
        dim: _,
        busy,
    } = frame;
    let dim = Style::default().fg(to_color(theme.ui.label_idle));
    let bright = Style::default().fg(to_color(theme.ui.neon_brand));

    let total = SUBTITLE.chars().count();
    let typed = ((elapsed_ms / TYPE_MS_PER_CHAR) as usize).min(total);
    let shown: String = SUBTITLE.chars().take(typed).collect();
    let caret = if typed < total && (elapsed_ms / 450).is_multiple_of(2) {
        "\u{2588}"
    } else {
        ""
    };
    let above = vec![
        Line::from(Span::styled(format!("  {shown}{caret}"), dim)),
        Line::from(""),
    ];

    // A not-yet-due row reserves a BLANK line, so the staged reveal never resizes
    // the panel.
    let list: Vec<Line<'static>> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            if elapsed_ms < row_shown_ms(i) {
                return Line::from("");
            }
            let is_sel = i == selected;
            // `[x]`/`[ ]` (not a check glyph) so the checkbox reads in any font.
            let check = if row.checked { "[x]" } else { "[ ]" };
            let mut name_style = if row.checked {
                Style::default().fg(to_color(theme.ui.label_ok))
            } else {
                dim
            };
            if is_sel {
                name_style = name_style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
            }
            let [marker, letters] = source_tag(row.label_prefix, theme);
            Line::from(vec![
                Span::raw(format!("  {} ", cursor(is_sel))),
                marker,
                letters,
                Span::raw(" "),
                Span::styled(check.to_string(), if row.checked { bright } else { dim }),
                Span::raw(" "),
                Span::styled(row.display_name.clone(), name_style),
            ])
        })
        .collect();

    // The hint rows stay RESERVED (blank) until the last row shows, so the panel height is
    // constant across the whole reveal.
    let shown_hints = Duration::from_millis(elapsed_ms) >= rows_shown_after(rows.len());
    let mut below = vec![Line::from("")];
    below.push(if busy {
        Line::from(Span::styled(
            format!(
                "  {} \u{2026} \u{00b7} esc hide",
                crate::panels::connection::SourceOp::Connect.progress_word()
            ),
            dim,
        ))
    } else if shown_hints {
        Line::from(Span::styled(
            // The legend's keys are lower case.
            format!(
                "  {} move \u{00b7} {} toggle \u{00b7} enter connect \u{00b7} esc skip",
                up_down(),
                keys::ONBOARDING_TOGGLE.to_string().to_lowercase()
            ),
            dim,
        ))
    } else {
        Line::from("")
    });
    if cfg!(feature = "audio") {
        // A busy card takes no mute key, so it offers none.
        below.push(if shown_hints && !busy {
            Line::from(Span::styled(
                // Must fit WELCOME_W incl. the 2-col indent, or it clips mid-word.
                // Absent on no-audio builds: a dead mute key reads as broken.
                format!(
                    "  {} office sound \u{2014} press {} anytime",
                    Icon::Sound.terminal(),
                    keys::MUTE
                ),
                dim,
            ))
        } else {
            Line::from("")
        });
    }

    Panel {
        title: Some("Welcome to pixtuoid"),
        content_w: WELCOME_W,
        above,
        list,
        below,
        overflow: Overflow::Follow {
            selected: Some(selected),
            scroll: 0,
            cap: None,
        },
    }
    .paint(f, bounds, theme);
}
