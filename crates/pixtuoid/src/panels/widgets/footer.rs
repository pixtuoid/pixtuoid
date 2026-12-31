use std::sync::LazyLock;

use pixtuoid_core::SceneState;
use pixtuoid_scene::footer::{FooterContext, FooterInputs, KeyHints, build_footer};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Span;
use ratatui::widgets::Paragraph;

use super::{to_color, up_down};
use crate::panels::keys;
use crate::panels::ui_state::RenderFrames;

/// `word`'s hint: its command's `key` in brackets, standing for the word's
/// first letter where it is that letter (`[x]ray` for `x`), else before the word.
fn hint(key: crossterm::event::KeyCode, word: &str) -> String {
    let key = key.to_string();
    format!("[{key}]{}", word.strip_prefix(key.as_str()).unwrap_or(word))
}

/// The bare office's stats-tier keys, the pause key hinted as `pause_word`.
fn office_keys(pause_word: &str) -> String {
    let hints = [
        (keys::HELP, "help"),
        (keys::PAUSE, pause_word),
        (keys::APPEARANCE, "theme"),
        (keys::QUIT, "quit"),
    ];
    format!(" {} ", hints.map(|(key, word)| hint(key, word)).join(" "))
}

/// The keys that work under `frames`: an open panel takes them all but the
/// quit, and lists its own.
fn key_hints(frames: &RenderFrames) -> KeyHints<'static> {
    static RUNNING: LazyLock<String> = LazyLock::new(|| office_keys("pause"));
    static PAUSED: LazyLock<String> = LazyLock::new(|| office_keys("play"));
    static QUIT: LazyLock<String> = LazyLock::new(|| format!(" {} ", hint(keys::QUIT, "quit")));
    static FLOORS: LazyLock<String> = LazyLock::new(|| format!(" [{}]", up_down()));
    if frames.any_open() {
        return KeyHints {
            stats: &QUIT,
            alert: &QUIT,
            floors: "",
        };
    }
    KeyHints {
        stats: if frames.paused { &PAUSED } else { &RUNNING },
        alert: &QUIT,
        floors: &FLOORS,
    }
}

/// [`FooterContext::new`] with `frames`' warning and the keys that work under
/// them.
pub(crate) fn footer_context<'a>(
    office: &SceneState,
    audio_audible: bool,
    volume_flash: Option<u8>,
    frames: &'a RenderFrames,
) -> FooterContext<'a> {
    FooterContext::new(
        office,
        audio_audible,
        volume_flash,
        frames.warning.as_deref(),
        key_hints(frames),
    )
}

pub(crate) fn paint_footer(
    f: &mut ratatui::Frame<'_>,
    inputs: &FooterInputs<'_>,
    full_rect: Rect,
    theme: &pixtuoid_scene::theme::Theme,
) {
    use ratatui::text::Line;
    let spans = build_status_spans(inputs, full_rect.width, theme);
    // On the whole row, so the cells past the spans are the footer's too.
    let footer = Paragraph::new(Line::from(spans)).style(
        Style::default()
            .fg(to_color(theme.ui.label_idle))
            .bg(to_color(theme.surface.bg_fallback)),
    );
    f.render_widget(
        footer,
        Rect {
            x: full_rect.x,
            y: full_rect.y + full_rect.height.saturating_sub(1),
            width: full_rect.width,
            height: 1,
        },
    );
}

pub(crate) fn build_status_spans<'a>(
    inputs: &FooterInputs<'_>,
    term_width: u16,
    theme: &pixtuoid_scene::theme::Theme,
) -> Vec<Span<'a>> {
    build_footer(inputs, term_width)
        .segments
        .into_iter()
        .map(|seg| Span::styled(seg.text, Style::default().fg(to_color(seg.tone.rgb(theme)))))
        .collect()
}

/// Byte-identical to `build_status_spans`'s content — the oracle that locks the exact
/// footer wording.
#[cfg(test)]
pub(crate) fn build_status_summary(inputs: &FooterInputs<'_>, term_width: u16) -> String {
    build_footer(inputs, term_width).text()
}

#[cfg(test)]
mod tests {
    use super::*;
    use pixtuoid_core::state::{ActivityState, ToolUse};
    use pixtuoid_core::{AgentId, AgentSlot, FloorDesk};
    use pixtuoid_scene::footer::{FooterTone, RungKind};
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::SystemTime;

    /// The themes grade the footer's inks on their own ground, so the row
    /// paints it and never shows the terminal's.
    #[test]
    fn the_footer_row_paints_the_themes_ground() {
        let scene = SceneState::uniform(16);
        let inputs = FooterInputs::new(
            &pixtuoid_scene::floor::project_floor_scene(&scene, 0),
            footer_context(&scene, false, None, RenderFrames::closed()),
        );
        for theme in pixtuoid_scene::theme::ALL_THEMES {
            let backend = ratatui::backend::TestBackend::new(80, 1);
            let mut term = ratatui::Terminal::new(backend).expect("test backend");
            term.draw(|f| paint_footer(f, &inputs, f.area(), theme))
                .expect("a frame");
            let ground = to_color(theme.surface.bg_fallback);
            let cells = &term.backend().buffer().content;
            assert!(cells.iter().all(|c| c.bg == ground), "{}", theme.name);
        }
    }

    #[test]
    fn build_status_spans_tints_the_running_rung_via_the_shared_tone_authority() {
        let theme = &pixtuoid_scene::theme::NORMAL;
        let slot = AgentSlot {
            agent_id: AgentId::from_transcript_path("/p/a.jsonl"),
            source: Arc::from("cc"),
            session_id: Arc::from("s"),
            cwd: Arc::from(PathBuf::from("/p").as_path()),
            label: "a".into(),
            state: ActivityState::Running {
                item: Some(ToolUse {
                    tool_use_id: Some(Arc::from("t")),
                    detail: Some("Bash: ls".into()),
                    kind: pixtuoid_core::state::ToolKind::Shell,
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
        };
        let mut scene = SceneState::uniform(16);
        scene.agents.insert(slot.agent_id, slot);
        let inputs = FooterInputs::new(
            &pixtuoid_scene::floor::project_floor_scene(&scene, 0),
            footer_context(&scene, false, None, RenderFrames::closed()),
        );
        let spans = build_status_spans(&inputs, 200, theme);
        let running_rgb = FooterTone::Rung(RungKind::Running).rgb(theme);
        let rung = spans
            .iter()
            .find(|s| s.content.contains("\u{25cf}1 R"))
            .expect("running rung span present");
        assert_eq!(rung.style.fg, Some(to_color(running_rgb)));
    }
}
