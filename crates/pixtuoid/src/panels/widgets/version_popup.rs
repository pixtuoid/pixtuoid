use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::{Overflow, Panel, PanelGeometry, to_color};

use pixtuoid_scene::display::Icon;
use pixtuoid_scene::display::text::cells;
use pixtuoid_scene::hit::REPO_URL;

/// The scheme this popup's body row drops. A terminal that cannot click still
/// has to be able to COPY the destination, and the scheme is the one part of it
/// every browser infers.
const URL_SCHEME: &str = "https://";

/// The GitHub release for `version` — the only home of the changelog, since the
/// binary ships no notes of its own. `release.yml` publishes it from the
/// `v<version>` tag, so the two spellings meet on that tag name. A pre-release
/// tester build is the exception: `release.yml` strips the `-rc.N` suffix
/// before matching the manifest, so its `CARGO_PKG_VERSION` names a release
/// that exists only once the final tag lands.
pub(crate) fn release_url(version: &str) -> String {
    format!("{REPO_URL}/releases/tag/v{version}")
}

/// The body row: the destination itself, so the popup's one payload survives a
/// terminal with no mouse reporting (tmux's default, most SSH) where the link
/// below cannot be clicked.
fn body_row(version: &str) -> String {
    let url = release_url(version);
    format!("{INDENT}{}", url.strip_prefix(URL_SCHEME).unwrap_or(&url))
}

/// The left indent the body and the link sit at, and the column the link's
/// click target starts at.
const INDENT: &str = "  ";

/// The clickable link's VISIBLE text — a compact label decouples display width
/// from the link, so it fits any usable terminal, where the raw URL
/// hard-clipped.
fn link_label() -> String {
    format!("{} Release notes", Icon::Link.terminal())
}

/// Target content width. Sized so the indented body row holds the whole release
/// URL unclipped at this measure — `the_release_url_fits_the_measure_unclipped`
/// is what fails if either outgrows the other.
const VERSION_POPUP_W: u16 = 56;

/// The popup's rows: a leading blank, the body, a trailing blank, and the link.
const FRAME_ROWS: u16 = 4;

/// The popup's geometry, for its title's width and its link's click target:
/// [`Panel::paint`] frames the popup by the same width and [`FRAME_ROWS`].
fn version_geometry(bounds: Rect) -> Option<PanelGeometry> {
    // The title TEXT is irrelevant to geometry — only the reserved title row
    // (is_some) matters here; the painter draws the real title into it.
    PanelGeometry::compute(bounds, VERSION_POPUP_W, FRAME_ROWS, Some(""))
}

/// The popup's title, sized to the panel's real inner width. The dismiss hint
/// outranks the prose: the title is the ONLY place the modal says how to close
/// itself, so a narrow panel drops the leading name ("Updated to" or
/// "pixtuoid"), then the version, rather than cutting mid-word and leaving a
/// key-swallowing overlay with no exit instruction.
fn version_title(version: &str, upgraded: bool, inner_w: u16) -> String {
    let named = if upgraded { "Updated to" } else { "pixtuoid" };
    let close = "Enter to close";
    let version = format!("v{version} \u{2014} {close}");
    [format!("{named} {version}"), version]
        .into_iter()
        .find(|title| cells(title) <= inner_w)
        .unwrap_or_else(|| close.to_owned())
}

/// The popup for `version`.
pub(crate) fn paint_version_popup(
    f: &mut ratatui::Frame<'_>,
    version: &str,
    popup: &crate::panels::ui_state::VersionPopupFrame,
    bounds: Rect,
    theme: &pixtuoid_scene::theme::Theme,
) {
    let Some(geom) = version_geometry(bounds) else {
        return;
    };

    let items: [Line<'static>; FRAME_ROWS as usize] = [
        Line::from(""),
        Line::from(Span::styled(
            body_row(version),
            Style::default().fg(to_color(theme.ui.label_idle)),
        )),
        Line::from(""),
        Line::from(vec![
            Span::raw(INDENT),
            Span::styled(
                link_label(),
                Style::default()
                    .fg(to_color(theme.ui.neon_brand))
                    .add_modifier(Modifier::UNDERLINED),
            ),
        ]),
    ];

    let title = version_title(version, popup.upgraded, geom.inner().width);
    Panel {
        title: Some(&title),
        content_w: VERSION_POPUP_W,
        above: Vec::new(),
        list: items.into(),
        below: Vec::new(),
        overflow: Overflow::None,
    }
    .paint(f, bounds, theme);
}

/// The screen rect of the clickable link, or `None` when it isn't rendered.
pub(crate) fn version_popup_url_rect(bounds: Rect) -> Option<Rect> {
    version_geometry(bounds)?.cell_rect(FRAME_ROWS - 1, INDENT.len() as u16, cells(&link_label()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide() -> Rect {
        Rect::new(0, 0, 200, 60)
    }

    /// The width the PAINTER lays out against, so a test never measures against
    /// a second derivation of it.
    fn inner_width(bounds: Rect) -> u16 {
        version_geometry(bounds).expect("renders").inner().width
    }

    #[test]
    fn release_url_is_the_tag_release_page() {
        assert_eq!(
            release_url("1.2.3"),
            format!("{REPO_URL}/releases/tag/v1.2.3")
        );
    }

    /// The body row is the only copyable destination a mouse-less terminal gets,
    /// so it must reach the panel WHOLE at the popup's own measure. Fails from
    /// either side: a longer repo path, or a narrower `VERSION_POPUP_W`.
    #[test]
    fn the_release_url_fits_the_measure_unclipped() {
        let version = "0.100.100";
        let screen = painted(version, wide());
        let row = body_row(version);
        assert!(
            screen.iter().any(|r| r.contains(&row)),
            "{row:?}: {screen:#?}"
        );
    }

    #[test]
    fn the_body_row_drops_only_the_scheme() {
        let host_path = REPO_URL
            .strip_prefix("https://")
            .expect("an https repository");
        assert_eq!(
            body_row("1.2.3").trim_start(),
            format!("{host_path}/releases/tag/v1.2.3")
        );
    }

    /// `version`'s popup as painted, one string per screen row.
    fn painted(version: &str, bounds: Rect) -> Vec<String> {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let mut term = Terminal::new(TestBackend::new(bounds.width, bounds.height)).unwrap();
        term.draw(|f| {
            paint_version_popup(
                f,
                version,
                &crate::panels::ui_state::VersionPopupFrame {
                    open: true,
                    upgraded: true,
                },
                bounds,
                &pixtuoid_scene::theme::NORMAL,
            );
        })
        .unwrap();
        let buf = term.backend().buffer();
        (0..bounds.height)
            .map(|y| (0..bounds.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    #[test]
    fn link_click_rect_is_the_painted_link_cell() {
        let bounds = Rect::new(0, 0, 80, 30);
        let screen = painted("1.2.3", bounds);
        let row = screen
            .iter()
            .position(|r| r.contains(&link_label()))
            .unwrap_or_else(|| panic!("the link is painted: {screen:#?}"));
        let col = screen[row]
            .chars()
            .position(|c| c == '\u{2197}')
            .expect("the label");
        let rect = version_popup_url_rect(bounds).expect("clickable");
        assert_eq!((usize::from(rect.y), usize::from(rect.x)), (row, col));
        assert_eq!(rect.width, cells(&link_label()));
    }

    /// On a terminal narrower than the measure, the release URL shows its cut
    /// and the link, the popup's CTA, stays whole.
    #[test]
    fn a_narrow_popup_marks_its_url_and_keeps_its_link() {
        let screen = painted("1.2.3", Rect::new(0, 0, 32, 31));
        let url = (screen.iter().find(|r| r.contains("github.com"))).expect("the URL");
        assert!(url.trim_end().ends_with('\u{2026}'), "{url:?}");
        assert!(
            screen.iter().any(|r| r.contains(&link_label())),
            "{screen:#?}"
        );
    }

    #[test]
    fn a_terminal_too_narrow_for_the_popup_has_no_link() {
        assert!(version_popup_url_rect(Rect::new(0, 0, 3, 60)).is_none());
    }

    #[test]
    fn a_narrow_title_keeps_the_dismiss_hint() {
        for (cols, upgraded) in [(32, true), (32, false), (24, true), (24, false)] {
            let inner_w = inner_width(Rect::new(0, 0, cols, 31));
            let title = version_title("0.16.0", upgraded, inner_w);
            assert!(
                cells(&title) <= inner_w,
                "the title must fit its row: {title:?} in {inner_w}"
            );
            assert!(
                title.contains("Enter to close"),
                "the dismiss hint outranks the prose: {title:?}"
            );
        }
        let wide_title = version_title("0.16.0", true, 60);
        assert_eq!(wide_title, "Updated to v0.16.0 \u{2014} Enter to close");
    }

    /// Reopened on a run no upgrade booted, the popup claims no update.
    #[test]
    fn a_popup_no_upgrade_opened_names_the_version_alone() {
        assert_eq!(
            version_title("0.16.0", false, 60),
            "pixtuoid v0.16.0 \u{2014} Enter to close"
        );
    }
}
