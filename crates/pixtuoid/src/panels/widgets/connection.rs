//! The Sources panel painter (ratatui). Pure presentation over the pre-built row
//! list + per-frame live facet from `panels::connection`; all model logic lives
//! there.

use std::time::{Duration, SystemTime};

use super::{
    Overflow, Panel, SOURCE_TAG_W, cursor, marquee_or_truncate, marquee_window, pad, source_tag,
    to_color, wrap_options,
};

use crate::panels::connection::{
    ConnState, ConnectionFrame, ConnectionRow, LiveFacet, LiveInfo, no_action_hint,
};
use crate::panels::keys;
use pixtuoid_scene::display::Icon;
use pixtuoid_scene::display::text::{cells, truncate_start};
use pixtuoid_scene::theme::Theme;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

const CONNECTION_POPUP_W: u16 = 66;
/// A row's lead cell: the selected row's cursor and its gap.
const CURSOR_W: usize = 2;
/// The name's cell: as much of the name as [`NAME_FIT`] holds, then its [`GAP`].
const NAME_W: usize = 13;
/// What follows the tag and the name, so a cut name still stands apart from
/// its state glyph.
const GAP: &str = " ";
const NAME_FIT: usize = NAME_W - GAP.len();
/// The CLI column: the source's tag, its gap and the name's cell.
const CLI_W: usize = SOURCE_TAG_W + GAP.len() + NAME_W;
const CONN_W: usize = 15;
/// A sign and its gap, before a state's word; the health flag's slot is one
/// too, blank on a healthy row.
const SIGN_W: usize = 2;
/// The left indent of the socket, detail and key-hint rows; the detail's right
/// margin mirrors it.
const INDENT: &str = "  ";
/// The Live column's header.
const LIVE: &str = "Live";

/// The cells the Live column has in a panel `inner_w` wide; `None` where they
/// don't hold its header: a column left out says more than a `…` on every row.
fn live_room(inner_w: u16) -> Option<usize> {
    usize::from(inner_w)
        .checked_sub(CURSOR_W + CLI_W + CONN_W + SIGN_W)
        .filter(|&room| room >= LIVE.len())
}

/// The column header, its columns a data row's: the blanks stand over the cursor
/// and the health flag.
fn column_header(inner_w: u16) -> String {
    let live = live_room(inner_w).map_or("", |_| LIVE);
    format!(
        "{:CURSOR_W$}{:<CLI_W$}{:<CONN_W$}{:SIGN_W$}{live}",
        "", "CLI", "Connection", ""
    )
}

pub(crate) fn paint_connection_panel(
    f: &mut ratatui::Frame<'_>,
    frame: &ConnectionFrame,
    now: SystemTime,
    bounds: Rect,
    theme: &Theme,
) {
    let &ConnectionFrame {
        open: _,
        ref rows,
        selected,
        confirm,
        ref result,
        ref socket_path,
    } = frame;
    let dim = Style::default().fg(to_color(theme.ui.label_idle));

    // The detail's width budget needs the inner WIDTH before the row count
    // (hence the height) is known. `None` ⇒ the terminal is too small to render
    // at all.
    let Some(inner_w) = Panel::inner_width(bounds, CONNECTION_POPUP_W) else {
        return;
    };

    // The path alone, never "(listening)": a second pixtuoid instance subscribes
    // to the lock-holding owner, so THIS process may own no socket at all.
    let socket = format!("{INDENT}socket  ");
    let path = truncate_start(
        &socket_path.to_string_lossy(),
        usize::from(inner_w.saturating_sub(cells(&socket))),
    );

    let above = vec![
        Line::from(Span::styled(socket + &path, dim)),
        Line::from(""),
        Line::from(Span::styled(column_header(inner_w), dim)),
    ];

    let list: Vec<Line<'static>> = rows
        .iter()
        .enumerate()
        .map(|(i, (row, live))| connection_line(row, live, selected == i, now, inner_w, theme))
        .collect();

    let title = format!("Sources \u{2014} {}/esc close", keys::SOURCES);
    // Built before the detail so the result's room counts the rows `below` adds.
    let around = [
        Line::from(""),
        Line::from(Span::styled(
            format!(
                "{INDENT}j/k move \u{00b7} {} toggle \u{00b7} {} reconnect \u{00b7} {}/esc close",
                keys::SOURCE_TOGGLE,
                keys::SOURCE_RECONNECT,
                keys::SOURCES
            ),
            dim,
        )),
    ];

    // The indent and its mirrored right margin, so no scrolled or wrapped row runs
    // flush to the panel edge.
    let detail_w = usize::from(inner_w).saturating_sub(2 * INDENT.len());
    let scroll = |s: &str| vec![marquee_window(s, detail_w, now)];
    let detail = if let Some(ci) = confirm {
        let name = rows.get(ci).map_or("", |(r, _)| r.display_name);
        scroll(&format!(
            "{} disconnect {name}? ({}/{})",
            Icon::Warning.terminal(),
            keys::CONFIRM,
            keys::DECLINE
        ))
    } else if let Some(res) = result {
        // A result is read whole, wrapped, where the shed list leaves it the rows;
        // else it scrolls in one, keeping its head and the hint where one row would.
        let room = Panel::max_inner_height(bounds, CONNECTION_POPUP_W, Some(&title))
            .map_or(0, usize::from)
            .saturating_sub(above.len() + around.len());
        let wrapped: Vec<String> = textwrap::wrap(res, wrap_options(detail_w))
            .into_iter()
            .map(std::borrow::Cow::into_owned)
            .collect();
        if wrapped.len() <= room {
            wrapped
        } else {
            // ratatui drops the line breaks of a row (ratatui-core-0.1.2
            // `text/span.rs:314`), so they go first, as spaces.
            scroll(&crate::strip_control_chars(res))
        }
    } else if let Some((row, live)) = rows.get(selected) {
        scroll(&if let Some(op) = live.in_flight {
            format!("{} \u{2026}", op.progress_word())
        } else if let Some(line) =
            row.health_line(&format!("press {} to reconnect", keys::SOURCE_RECONNECT))
        {
            line
        } else {
            // The install path is surfaced ONLY when Connected — otherwise it is a
            // meaningless future destination.
            match row.state {
                ConnState::Connected => match &row.config_path {
                    Some(p) => format!("installed at: {}", p.display()),
                    None => row.state.word().to_owned(),
                },
                ConnState::Disconnected => {
                    format!(
                        "{} \u{2014} press {} to connect",
                        row.state.word(),
                        keys::SOURCE_TOGGLE
                    )
                }
                ConnState::NoCli { .. } => no_action_hint(row),
            }
        })
    } else {
        scroll("")
    };
    let [gap, hint] = around;
    let below = std::iter::once(gap)
        .chain(
            detail
                .into_iter()
                .map(|d| Line::from(Span::styled(format!("{INDENT}{d}"), dim))),
        )
        .chain([hint])
        .collect();

    Panel {
        title: Some(&title),
        content_w: CONNECTION_POPUP_W,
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

/// One CLI row: its [`source_tag`], the name (tinted/reversed by selection), the
/// connection-state column, and the live-activity column where it has room.
fn connection_line(
    row: &ConnectionRow,
    live: &LiveInfo,
    is_selected: bool,
    now: SystemTime,
    inner_w: u16,
    theme: &Theme,
) -> Line<'static> {
    let base = if is_selected {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default()
    };

    let (c_glyph, c_text, c_color) = match (live.in_flight, row.state) {
        (Some(op), _) => ('\u{2026}', op.progress_word(), theme.ui.label_warn),
        (None, ConnState::Connected) => ('\u{25cf}', row.state.word(), theme.ui.label_ok),
        (None, ConnState::Disconnected) => ('\u{25cb}', row.state.word(), theme.ui.label_idle),
        (None, ConnState::NoCli { .. }) => ('\u{2014}', row.state.word(), theme.ui.label_idle),
    };
    let conn_cell = pad(format!("{c_glyph} {c_text}"), CONN_W);

    let (l_glyph, l_text, l_color) = if live.dead {
        (
            Icon::Warning.terminal(),
            "transport died".to_string(),
            theme.ui.label_warn,
        )
    } else {
        match &live.facet {
            LiveFacet::Agents {
                agents: 0,
                last_event_age: _,
            } => ("\u{25cc}", "idle".to_string(), theme.ui.label_idle),
            LiveFacet::Agents {
                agents,
                last_event_age,
            } => {
                let age = last_event_age.map(fmt_age).unwrap_or_default();
                let plural = if *agents == 1 { "" } else { "s" };
                (
                    "\u{25cf}",
                    format!("{agents} agent{plural} \u{00b7} {age} ago"),
                    theme.ui.label_ok,
                )
            }
            // Zero instances reports the OBSERVATION, not a verdict: presence is
            // announce-driven, so a gateway that announced before this pixtuoid
            // started is alive and merely unheard. A diagnosis surface must not
            // assert a fact it cannot observe.
            LiveFacet::Daemon(None) => (
                "\u{25cc}",
                "no gateway seen".to_string(),
                theme.ui.label_idle,
            ),
            LiveFacet::Daemon(Some(rollup)) => {
                let instances = rollup.instances.get();
                let plural = if instances == 1 { "" } else { "s" };
                // The WORD and the hue both come from the shared board model, the
                // exact pair the footer's `⬢gw` chip renders, so the panel can't
                // describe the same gateway differently from the chip below it.
                let rolled = rollup.state;
                (
                    "\u{25cf}",
                    format!(
                        "{instances} gateway{plural} \u{00b7} {}",
                        pixtuoid_scene::neon_sign::gateway_label(rolled)
                    ),
                    pixtuoid_scene::neon_sign::gateway_tone(rolled).rgb(theme),
                )
            }
        }
    };

    let name = marquee_or_truncate(row.display_name, NAME_FIT, is_selected, now);
    let name_cell = pad(name, NAME_FIT) + GAP;

    // Blank rather than absent, to keep the Live column aligned. SEPARATE from
    // the Connection column on purpose: ConnState is the lifecycle, health is the
    // sub-state it annotates.
    let (flag, flag_color) = if row.health.is_some() {
        (Icon::Warning.terminal(), theme.ui.label_warn)
    } else {
        // Reversed, a blank shows its ink as a block, so it takes its neighbor's.
        (" ", c_color)
    };

    let [marker, letters] = source_tag(row.label_prefix, theme);
    let mut line = Line::from(vec![
        Span::raw(pad(cursor(is_selected).to_owned(), CURSOR_W)),
        marker,
        letters,
        Span::raw(GAP),
        Span::styled(name_cell, base.fg(to_color(theme.ui.tooltip_text))),
        Span::styled(conn_cell, base.fg(to_color(c_color))),
        Span::styled(pad(flag.to_owned(), SIGN_W), base.fg(to_color(flag_color))),
    ]);
    if let Some(room) = live_room(inner_w) {
        let text = marquee_or_truncate(&l_text, room - SIGN_W, is_selected, now);
        line.push_span(Span::styled(
            format!("{l_glyph} {text}"),
            base.fg(to_color(l_color)),
        ));
    }
    line
}

pub(crate) fn fmt_age(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m", s / 60)
    } else {
        format!("{}h", s / 3600)
    }
}

#[cfg(test)]
mod tests {

    /// `n == 0` is `Daemon(None)` by construction — the point of the atomic pair.
    fn daemon_facet(n: usize, state: pixtuoid_core::state::DaemonState) -> LiveFacet {
        LiveFacet::Daemon(
            std::num::NonZeroUsize::new(n).map(|instances| DaemonRollup { instances, state }),
        )
    }
    use super::*;
    use crate::panels::connection::DaemonRollup;
    use crate::panels::widgets::{MARQUEE_END_PAUSE_MS, MARQUEE_MS_PER_CHAR};
    use crate::sources::Health;
    use pixtuoid_core::state::DaemonState;
    use pixtuoid_scene::display::text::cells;
    use pixtuoid_scene::theme::NORMAL;

    fn row(source_id: &'static str, label_prefix: &'static str, state: ConnState) -> ConnectionRow {
        ConnectionRow {
            source_id,
            label_prefix,
            display_name: "Name",
            state,
            config_path: None,
            target: None,
            health: None,
        }
    }

    #[test]
    fn a_selected_sources_tag_keeps_its_hue_and_its_ground() {
        let r = row("codex", "cx", ConnState::Disconnected);
        let line = connection_line(
            &r,
            &LiveInfo::default(),
            true,
            SystemTime::UNIX_EPOCH,
            CONNECTION_POPUP_W,
            &NORMAL,
        );
        let tag = &line.spans[1..3];
        assert_eq!(tag[0].style.fg, Some(to_color(NORMAL.source.codex)));
        for span in tag {
            assert!(!span.style.add_modifier.contains(Modifier::REVERSED));
        }
        assert!(
            line.spans[4]
                .style
                .add_modifier
                .contains(Modifier::REVERSED)
        );
    }

    #[test]
    fn a_selected_healthy_rows_flag_slot_takes_its_neighbors_color() {
        let r = row("codex", "cx", ConnState::Connected);
        let line = connection_line(
            &r,
            &LiveInfo::default(),
            true,
            SystemTime::UNIX_EPOCH,
            CONNECTION_POPUP_W,
            &NORMAL,
        );
        let [connection, flag] = [&line.spans[5], &line.spans[6]];
        assert_eq!(flag.content.trim(), "", "premise: a healthy slot is blank");
        assert_eq!(flag.style, connection.style);
    }

    #[test]
    fn live_header_aligns_with_the_live_data_column() {
        let header = column_header(CONNECTION_POPUP_W);
        let header_live_col = header.find("Live").expect("header has a Live column");

        for health in [
            None,
            Some(Health::Broken {
                summary: "install broken".into(),
                repair: crate::install::verify::Repair::Reconnect,
            }),
        ] {
            let r = ConnectionRow {
                source_id: "claude",
                label_prefix: "cc",
                display_name: "Name",
                state: ConnState::Connected,
                config_path: None,
                target: None,
                health,
            };
            let line = connection_line(
                &r,
                &LiveInfo::default(),
                false,
                SystemTime::UNIX_EPOCH,
                CONNECTION_POPUP_W,
                &NORMAL,
            );
            let n = line.spans.len();
            let live_col: usize = line.spans[..n - 1]
                .iter()
                .map(|s| usize::from(cells(&s.content)))
                .sum();
            assert_eq!(
                header_live_col, live_col,
                "header Live col must match data live col; header={header:?}"
            );
        }
    }

    /// A row of a narrow panel is whole or shows its cut: the Live column goes
    /// whole, its header and its cells, and the socket's path keeps its end.
    #[test]
    fn a_narrow_panel_shows_what_it_cuts() {
        use ratatui::{Terminal, backend::TestBackend};
        let live = LiveInfo {
            facet: LiveFacet::Agents {
                agents: 12,
                last_event_age: Some(Duration::from_secs(3)),
            },
            ..Default::default()
        };
        let ill = ConnectionRow {
            health: Some(Health::Drift(1)),
            ..row("claude", "cc", ConnState::Connected)
        };
        let frame = ConnectionFrame {
            open: true,
            // The first is selected, so it scrolls.
            rows: vec![
                (row("codex", "cx", ConnState::Disconnected), live.clone()),
                (ill, live.clone()),
                (row("kimi", "km", ConnState::Connected), live),
            ],
            socket_path: format!("/run/{}/pixtuoid.sock", "user/".repeat(12)).into(),
            ..Default::default()
        };
        let mut kept = std::collections::BTreeSet::new();
        let (window, at) = crate::floating::fixtures::smallest_window();
        let (narrowest, _) = crate::floating::overlays::panel_cells(window, at);
        for cols in narrowest..=CONNECTION_POPUP_W + 4 {
            let mut term = Terminal::new(TestBackend::new(cols, 24)).expect("a terminal");
            term.draw(|f| {
                paint_connection_panel(f, &frame, SystemTime::UNIX_EPOCH, f.area(), &NORMAL);
            })
            .expect("a frame");
            let buf = term.backend().buffer();
            let painted = |of: &str| -> String {
                let mut rows = (0..buf.area.height)
                    .map(|y| -> String { (0..cols).map(|x| buf[(x, y)].symbol()).collect() });
                let row = rows.find(|r| r.contains(of));
                row.expect("the row").trim().to_owned()
            };
            let live = painted("CLI").ends_with(LIVE);
            let stub = !live && painted("CLI").contains("Connection ");
            assert!(!stub, "{cols} cells: {:?}", painted("CLI"));
            let [header, state] = if live {
                [LIVE, "12 agents \u{b7} 3s ago"]
            } else {
                ["Connection", "connected"]
            };
            let flagged = if live { state } else { "\u{26a0}" };
            for (of, end) in [
                ("CLI", header),
                ("km Name", state),
                ("cc Name", flagged),
                ("j/k", "s/esc close"),
            ] {
                let row = painted(of);
                let whole = row.ends_with(end) || row.ends_with('\u{2026}');
                assert!(whole, "{cols} cells: {row:?} ends {end:?}");
            }
            let socket = painted("socket");
            let named = socket.starts_with("socket  \u{2026}") && socket.ends_with("oid.sock");
            assert!(named, "{cols} cells: {socket:?}");
            kept.insert(live);
        }
        assert_eq!(kept.len(), 2, "kept, and left out");
    }

    /// The registry's longest name overflows [`NAME_FIT`], scrolling when
    /// selected and cut to an ellipsis when not, and still stands apart from its
    /// state glyph, which sits under the header's Connection.
    #[test]
    fn the_longest_registered_name_stands_apart_from_its_state() {
        let longest = pixtuoid_core::source::registry::REGISTRY
            .iter()
            .max_by_key(|d| d.display_name.chars().count())
            .expect("a registered source");
        assert!(
            longest.display_name.chars().count() > NAME_FIT,
            "{:?} no longer overflows the name column, so this pins nothing",
            longest.display_name
        );
        let header_col = column_header(CONNECTION_POPUP_W)
            .find("Connection")
            .expect("header has a Connection column");
        let r = ConnectionRow {
            source_id: longest.name,
            label_prefix: longest.label_prefix,
            display_name: longest.display_name,
            state: ConnState::Connected,
            config_path: None,
            target: None,
            health: None,
        };
        for selected in [false, true] {
            let line = connection_line(
                &r,
                &LiveInfo::default(),
                selected,
                SystemTime::UNIX_EPOCH,
                CONNECTION_POPUP_W,
                &NORMAL,
            );
            let text: Vec<char> = line.spans.iter().flat_map(|s| s.content.chars()).collect();
            let glyph = text
                .iter()
                .position(|&c| c == '\u{25cf}')
                .expect("the connected glyph");
            let shown: String = text.iter().collect();
            assert_eq!(glyph, header_col, "under its header: {shown:?}");
            assert_eq!(text[glyph - 1], ' ', "a gap before the state: {shown:?}");
            if !selected {
                assert_eq!(
                    text[glyph - 2],
                    '\u{2026}',
                    "cut with an ellipsis: {shown:?}"
                );
            }
        }
    }

    #[test]
    fn connection_line_no_cli_state_renders_no_cli_cell() {
        let r = row("some-cli", "xx", ConnState::NoCli { connected: false });
        let line = connection_line(
            &r,
            &LiveInfo::default(),
            false,
            SystemTime::UNIX_EPOCH,
            CONNECTION_POPUP_W,
            &NORMAL,
        );
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("no CLI"), "NoCli cell text missing: {text:?}");
        assert!(
            text.contains('\u{2014}'),
            "NoCli em-dash glyph missing: {text:?}"
        );
        assert!(
            !text.contains("connected"),
            "NoCli must not say connected: {text:?}"
        );
        assert!(
            !text.contains("disconnected"),
            "NoCli must not say disconnected: {text:?}"
        );
    }

    #[test]
    fn connection_line_renders_state_and_live_text() {
        let r = row("claude", "cc", ConnState::Connected);
        let live = LiveInfo {
            facet: LiveFacet::Agents {
                agents: 2,
                last_event_age: Some(Duration::from_secs(3)),
            },
            dead: false,
            in_flight: None,
        };
        let line = connection_line(
            &r,
            &live,
            false,
            SystemTime::UNIX_EPOCH,
            CONNECTION_POPUP_W,
            &NORMAL,
        );
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("\u{258c}cc"));
        assert!(text.contains("connected"));
        assert!(text.contains("2 agents"));
        assert!(text.contains("3s ago"));
    }

    #[test]
    fn connection_line_daemon_names_its_gateways_and_their_state() {
        let r = row("openclaw", "ok", ConnState::Connected);
        let cell = |facet: LiveFacet| -> String {
            let live = LiveInfo {
                facet,
                dead: false,
                in_flight: None,
            };
            connection_line(
                &r,
                &live,
                false,
                SystemTime::UNIX_EPOCH,
                CONNECTION_POPUP_W,
                &NORMAL,
            )
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect()
        };

        let stopped = cell(LiveFacet::Daemon(None));
        assert!(stopped.contains("no gateway seen"), "{stopped}");
        assert!(
            !stopped.chars().any(|c| c.is_ascii_digit()),
            "a zero-instance daemon must report no count: {stopped}"
        );
        for live_word in [
            pixtuoid_scene::neon_sign::gateway_label(DaemonState::Running),
            pixtuoid_scene::neon_sign::gateway_label(DaemonState::Degraded),
            pixtuoid_scene::neon_sign::gateway_label(DaemonState::Down),
        ] {
            assert!(
                !stopped.contains(live_word),
                "a zero-instance daemon must not borrow a live state word ({live_word}): {stopped}"
            );
        }

        let running = cell(daemon_facet(2, DaemonState::Running));
        assert!(running.contains("2 gateways"), "{running}");
        assert!(
            running.contains(pixtuoid_scene::neon_sign::gateway_label(
                DaemonState::Running
            )),
            "the state word must be the shared board vocabulary: {running}"
        );

        let one = cell(daemon_facet(1, DaemonState::Degraded));
        assert!(
            one.contains("1 gateway \u{00b7}"),
            "singular, no 's': {one}"
        );
        assert!(
            one.contains(pixtuoid_scene::neon_sign::gateway_label(
                DaemonState::Degraded
            )),
            "{one}"
        );
    }

    #[test]
    fn connection_line_dead_transport_overrides_live_column() {
        let r = row("codex", "cx", ConnState::Connected);
        let live = LiveInfo {
            facet: LiveFacet::Agents {
                agents: 1,
                last_event_age: Some(Duration::from_secs(1)),
            },
            dead: true,
            in_flight: None,
        };
        let line = connection_line(
            &r,
            &live,
            false,
            SystemTime::UNIX_EPOCH,
            CONNECTION_POPUP_W,
            &NORMAL,
        );
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("transport died"));
    }

    #[test]
    fn connection_line_singular_vs_plural_agents() {
        let r = row("claude", "cc", ConnState::Connected);
        let one = connection_line(
            &r,
            &LiveInfo {
                facet: LiveFacet::Agents {
                    agents: 1,
                    last_event_age: Some(Duration::from_secs(0)),
                },
                dead: false,
                in_flight: None,
            },
            false,
            SystemTime::UNIX_EPOCH,
            CONNECTION_POPUP_W,
            &NORMAL,
        );
        let t1: String = one.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(t1.contains("1 agent "), "singular: {t1}");
        assert!(!t1.contains("1 agents"));
    }

    #[test]
    fn connection_line_selected_long_name_scrolls_unselected_truncates() {
        let r = ConnectionRow {
            source_id: "x",
            label_prefix: "cc",
            display_name: "A-Very-Long-CLI-Display-Name-That-Overflows",
            state: ConnState::Connected,
            config_path: None,
            target: None,
            health: None,
        };
        let unsel = connection_line(
            &r,
            &LiveInfo::default(),
            false,
            SystemTime::UNIX_EPOCH,
            CONNECTION_POPUP_W,
            &NORMAL,
        );
        let name_unsel = unsel.spans[4].content.to_string();
        assert!(
            name_unsel.contains('\u{2026}'),
            "unselected long name must ellipsize: {name_unsel:?}"
        );
        let t1 = SystemTime::UNIX_EPOCH + Duration::from_millis(3000);
        let n0 = connection_line(
            &r,
            &LiveInfo::default(),
            true,
            SystemTime::UNIX_EPOCH,
            CONNECTION_POPUP_W,
            &NORMAL,
        )
        .spans[4]
            .content
            .to_string();
        let n1 = connection_line(
            &r,
            &LiveInfo::default(),
            true,
            t1,
            CONNECTION_POPUP_W,
            &NORMAL,
        )
        .spans[4]
            .content
            .to_string();
        assert!(
            !n0.contains('\u{2026}'),
            "selected scrolling name must not ellipsize: {n0:?}"
        );
        assert_ne!(n0, n1, "selected name must animate across time");
    }

    /// A real Codex connect failure (`format_failure`), long enough to wrap to several detail rows.
    fn codex_off_path() -> String {
        crate::panels::connection::format_failure(
            crate::panels::connection::SourceOp::Connect,
            "Codex CLI",
            "`codex` is not on PATH; pixtuoid installs its hooks as a plugin \
             through it \u{2014} put it on PATH",
        )
    }

    /// The panel painted alone on a `w`×`h` terminal, by row, at the marquee's head.
    fn painted(frame: &ConnectionFrame, w: u16, h: u16) -> Vec<String> {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            paint_connection_panel(f, frame, SystemTime::UNIX_EPOCH, f.area(), &NORMAL);
        })
        .unwrap();
        let buf = term.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect())
            .collect()
    }

    fn squash(s: &str) -> String {
        s.split_whitespace().collect()
    }

    /// Fifteen rows, about the roster, with `result` the panel's result line.
    fn with_result(result: &str) -> ConnectionFrame {
        let r = row("codex", "cx", ConnState::Disconnected);
        ConnectionFrame {
            open: true,
            rows: vec![(r, LiveInfo::default()); 15],
            result: Some(result.to_owned()),
            ..Default::default()
        }
    }

    /// A result is read whole at every height that still shows a row: the list
    /// sheds rows for it, and nothing paints on the footer row.
    #[test]
    fn a_long_result_shows_whole_while_any_row_shows() {
        let result = codex_off_path();
        let frame = with_result(&result);
        let mut shed_for_it = false;
        for h in 1..=30 {
            let screen = painted(&frame, 100, h);
            let footer = usize::from(h.saturating_sub(crate::panels::FOOTER_ROWS));
            assert!(
                screen[footer..].concat().trim().is_empty(),
                "{h} rows paint the footer:\n{}",
                screen.join("\n")
            );
            let shown = screen.iter().filter(|l| l.contains("\u{258c}cx")).count();
            if shown > 0 {
                assert!(
                    squash(&screen.concat()).contains(&squash(&result)),
                    "{h} rows cut the result:\n{}",
                    screen.join("\n")
                );
                shed_for_it |= shown < frame.rows.len();
            }
        }
        assert!(
            shed_for_it,
            "no height made the list shed rows for the result"
        );
    }

    /// Onboarding joins every failure into one result. Where even the shed list
    /// leaves it too few rows, it scrolls in one, keeping the key hint a one-row
    /// result keeps.
    #[test]
    fn a_result_the_bounds_cannot_hold_scrolls_and_keeps_the_hint() {
        let failures = vec![codex_off_path(); 6].join("  \u{b7}  ");
        let (mut wrapped, mut scrolled) = (false, false);
        for h in 1..=60 {
            if !painted(&with_result("done"), 100, h)
                .concat()
                .contains("j/k move")
            {
                continue;
            }
            let screen = painted(&with_result(&failures), 100, h);
            let text = screen.concat();
            assert!(
                text.contains("j/k move") && text.contains("Codex CLI: connect failed"),
                "{h} rows lose the hint or the result:\n{}",
                screen.join("\n")
            );
            let whole = squash(&text).contains(&squash(&failures));
            wrapped |= whole;
            scrolled |= !whole;
        }
        assert!(
            wrapped && scrolled,
            "wrapped at some height: {wrapped}, scrolled: {scrolled}"
        );
    }

    /// What the selection shows keeps its one scrolling row, so the panel's
    /// height never depends on which row is selected.
    #[test]
    fn a_long_selection_detail_scrolls_in_one_row() {
        let detail = codex_off_path();
        let mut r = row("codex", "cx", ConnState::Connected);
        r.health = Some(Health::Broken {
            summary: detail.clone(),
            repair: crate::install::verify::Repair::Reconnect,
        });
        let frame = ConnectionFrame {
            open: true,
            rows: vec![(r, LiveInfo::default())],
            ..Default::default()
        };
        let screen = painted(&frame, 100, 30).concat();
        assert!(screen.contains("Codex CLI: connect failed"), "{screen}");
        assert!(!squash(&screen).contains(&squash(&detail)), "{screen}");
    }

    /// A live word the column can't hold says it was cut, as the CLI's name does.
    #[test]
    fn a_cut_live_word_ends_in_an_ellipsis_on_a_narrow_panel() {
        let live = LiveInfo {
            facet: daemon_facet(1, DaemonState::Down),
            dead: false,
            in_flight: None,
        };
        let frame = ConnectionFrame {
            open: true,
            // The first row is the selected one, so the gateway's rests.
            rows: vec![
                (
                    row("claude", "cc", ConnState::Connected),
                    LiveInfo::default(),
                ),
                (row("openclaw", "ok", ConnState::Connected), live),
            ],
            ..Default::default()
        };
        let word = pixtuoid_scene::neon_sign::gateway_label(DaemonState::Down);
        for cols in [70, 55] {
            let screen = painted(&frame, cols, 24);
            let line = screen
                .iter()
                .find(|l| l.contains("\u{258c}ok"))
                .expect("the gateway's row")
                .trim_end();
            assert!(
                line.ends_with(word) || line.ends_with('\u{2026}'),
                "cut with no mark at {cols} columns: {line:?}"
            );
        }
    }

    /// A row whose live word is cut fills the panel to its edge: a column that
    /// drifts from its width leaves a gap there or is cut with no mark.
    #[test]
    fn a_row_with_a_cut_live_word_is_as_wide_as_the_panel() {
        let bounds = Rect::new(0, 0, 55, 24);
        let inner_w = Panel::inner_width(bounds, CONNECTION_POPUP_W).expect("room for a panel");
        let live = LiveInfo {
            dead: true,
            ..Default::default()
        };
        let r = row("codex", "cx", ConnState::Connected);
        for selected in [false, true] {
            let now = SystemTime::UNIX_EPOCH;
            let line = connection_line(&r, &live, selected, now, inner_w, &NORMAL);
            let shown = line.to_string();
            assert!(!shown.ends_with("transport died"), "premise: {shown:?}");
            assert_eq!(line.width(), usize::from(inner_w), "{shown:?}");
        }
    }

    #[test]
    fn the_selected_rows_cut_live_word_scrolls() {
        let bounds = Rect::new(0, 0, 55, 24);
        let inner_w = Panel::inner_width(bounds, CONNECTION_POPUP_W).expect("room for a panel");
        let live = LiveInfo {
            dead: true,
            ..Default::default()
        };
        let r = row("codex", "cx", ConnState::Connected);
        let word_at = |now| {
            let line = connection_line(&r, &live, true, now, inner_w, &NORMAL);
            line.spans
                .last()
                .expect("the live word")
                .content
                .to_string()
        };
        let one_step = Duration::from_millis(MARQUEE_END_PAUSE_MS + MARQUEE_MS_PER_CHAR);
        assert_ne!(
            word_at(SystemTime::UNIX_EPOCH),
            word_at(SystemTime::UNIX_EPOCH + one_step)
        );
    }
}
