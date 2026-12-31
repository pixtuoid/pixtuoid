//! Asking the terminal what it can draw: the IO half of [`super`].
//!
//! The decisions — which protocol, which cell — are pure and tested; the bytes
//! both ways are [`super::wire`]'s, and only [`probe`] touches the terminal.

use ratatui::backend::{Backend, CrosstermBackend, WindowSize};

use super::wire::{self, Answer, Passthrough, Question, Reader, ReportedCell};
use super::{CellSize, Detected, ImageProtocol, Probe, TermEnv};
use crate::install::io::{SHORT_RUN_LIMIT, output_within};

/// The capability query's kitty image: kitty's own example's id
/// (<https://sw.kovidgoyal.net/kitty/graphics-protocol/#querying-support-and-available-transmission-mediums>).
const KITTY_QUERY_ID: u32 = 31;
/// What every terminal is asked, whichever it is: only its answer names it.
const QUESTIONS: [Question<'static>; 4] = [
    Question::Name,
    Question::Kitty {
        id: KITTY_QUERY_ID,
        shm: None,
    },
    Question::Attributes,
    Question::CellSize,
];

/// The terminal, as far as the cutaway's protocols go.
///
/// Its rows mirror ratatui-image 11.1.0's picker, cited per row, except those
/// of xterm.js, Warp and xterm, and that iTerm2 is told apart from what merely
/// speaks its images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Terminal {
    Iterm2,
    /// Seen live in v0.2026.09.30: it answers kitty's query but has no
    /// Unicode placeholders, draws no SIXEL, and never repaints an iTerm2
    /// image it replaces.
    Warp,
    WezTerm,
    Konsole,
    /// Built on xterm.js, which draws images only through its image addon,
    /// loaded where the user turns it on: VS Code's `enableImages`
    /// (<https://github.com/microsoft/vscode/blob/1.148.0/src/vs/workbench/contrib/terminal/browser/xterm/xtermTerminal.ts#L1056-L1060>),
    /// Tabby's `terminal.sixel`
    /// (<https://github.com/Eugeny/tabby/blob/v1.0.238/tabby-terminal/src/frontends/xtermFrontend.ts#L212-L214>),
    /// Hyper's `imageSupport`
    /// (<https://github.com/vercel/hyper/blob/v4.0.0-canary.5/lib/components/term.tsx#L238-L239>).
    XtermJs,
    /// Another terminal that speaks iTerm2's images and isn't iTerm2
    /// (<https://github.com/ratatui/ratatui-image/blob/v11.1.0/src/picker.rs#L372-L390>).
    SpeaksIterm2,
    Xterm,
    /// Any other, kitty, Ghostty and Alacritty among them.
    Other,
}

/// A protocol in a terminal's row, by what shows the terminal draws it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pick {
    /// kitty's, by its answer to kitty's query.
    Kitty,
    /// SIXEL, listed in its DA1.
    Sixel,
    /// iTerm2's images, which no [`Question`] asks about.
    Iterm2(Iterm2Sign),
}

/// What stands in for an answer about iTerm2's images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Iterm2Sign {
    /// The terminal's name: it always draws them.
    Name,
    /// SIXEL in its DA1, which xterm.js's image addon lists only once loaded
    /// (<https://github.com/xtermjs/xterm.js/blob/c58ea3637f3968e0e6e79cd92cf9aace7ef89ee2/addons/addon-image/src/ImageAddon.ts#L284-L296>;
    /// without it,
    /// <https://github.com/xtermjs/xterm.js/blob/c58ea3637f3968e0e6e79cd92cf9aace7ef89ee2/src/common/InputHandler.ts#L1706-L1716>).
    Sixel,
}

impl Pick {
    fn protocol(self) -> ImageProtocol {
        match self {
            Self::Kitty => ImageProtocol::Kitty,
            Self::Sixel => ImageProtocol::Sixel,
            Self::Iterm2(_) => ImageProtocol::Iterm2,
        }
    }

    fn shown_by(self, answer: &Answer) -> bool {
        match self {
            Self::Kitty => answer.kitty,
            Self::Sixel | Self::Iterm2(Iterm2Sign::Sixel) => answer.sixel,
            Self::Iterm2(Iterm2Sign::Name) => true,
        }
    }
}

impl Terminal {
    /// The terminal its own `name` gives. Where it gave none, `env` is trusted
    /// only to name Tabby or Hyper, since it can miss the terminal or name
    /// another: ssh passes on only `TERM` by default
    /// (<https://man.openbsd.org/OpenBSD-8.0/ssh_config.5#SendEnv>), a container
    /// starts with none of the host's variables
    /// (<https://docs.docker.com/engine/containers/run/#environment-variables>),
    /// tmux puts its own name there
    /// (<https://github.com/tmux/tmux/blob/3.8a/environ.c#L267>), and a Zellij
    /// pane has the environment its session was started in
    /// (<https://github.com/zellij-org/zellij/blob/v0.46.2/zellij-server/src/os_input_output_unix.rs#L173-L192>).
    fn of(name: Option<&str>, env: &TermEnv) -> Self {
        let Some(name) = name else {
            return match env.term_program.as_deref() {
                // They set it
                // (https://github.com/Eugeny/tabby/blob/v1.0.238/tabby-local/src/session.ts#L77,
                // https://github.com/vercel/hyper/blob/v4.0.0-canary.5/app/session.ts#L125)
                // and give no name until the xterm.js they ship
                // (https://github.com/Eugeny/tabby/blob/v1.0.238/tabby-terminal/package.json#L30,
                // https://github.com/vercel/hyper/blob/v4.0.0-canary.5/package.json#L63)
                // has https://github.com/xtermjs/xterm.js/pull/5502.
                Some("Tabby" | "Hyper") => Self::XtermJs,
                _ => Self::Other,
            };
        };
        // Its version follows, after a space or in brackets.
        match name.split([' ', '(']).next().unwrap_or_default() {
            // https://github.com/gnachman/iTerm2/blob/v3.7.10/sources/VT100/VT100Output.m#L1195-L1199
            "iTerm2" => Self::Iterm2,
            // https://github.com/warpdotdev/warp/blob/dff4ea8e19162c5d5cbe8cadefa9ff623582d67f/crates/warp_terminal/src/model/grid/ansi_handler.rs#L432-L436
            "Warp" => Self::Warp,
            // https://github.com/wezterm/wezterm/blob/5bd1a6af071cb65279e1bd0bd2aa2b455adb0050/term/src/terminalstate/mod.rs#L1444-L1452,
            // https://github.com/wezterm/wezterm/blob/5bd1a6af071cb65279e1bd0bd2aa2b455adb0050/mux/src/domain.rs#L621-L627
            "WezTerm" => Self::WezTerm,
            // https://github.com/KDE/konsole/blob/v26.12.0/src/Vt102Emulation.cpp#L2733-L2736
            "Konsole" => Self::Konsole,
            // https://github.com/xtermjs/xterm.js/blob/f70764dd3da05ebda0390605c6f9adbbea3f0e90/src/common/InputHandler.ts#L1776
            "xterm.js" => Self::XtermJs,
            // https://github.com/mintty/mintty/blob/3.8.4/src/termout.c#L3291-L3293,
            // https://github.com/mintty/mintty/blob/3.8.4/src/appinfo.h#L4,
            // https://github.com/raphamorim/rio/blob/v0.5.32/rio-vt/src/crosswords/mod.rs#L4121-L4127,
            // https://github.com/ismail-yilmaz/Bobcat/blob/0.9.9/Bobcat/Terminal.cpp#L40
            "mintty" | "Rio" | "Bobcat" => Self::SpeaksIterm2,
            // https://github.com/ThomasDickey/xterm-snapshots/blob/xterm-415/charproc.c#L5515-L5526,
            // https://github.com/ThomasDickey/xterm-snapshots/blob/xterm-415/version.h#L44-L46
            "XTerm" => Self::Xterm,
            _ => Self::Other,
        }
    }

    /// What the cutaway animates with in it, best first.
    fn animates(self) -> &'static [Pick] {
        use Pick::{Iterm2, Kitty, Sixel};
        match self {
            // Its kitty, "except animation" (https://iterm2.com/downloads.html,
            // 3.5.4beta2's changelog), is far too slow for 16x frames, and its inline
            // images nearly so; its SIXEL keeps up (measured in iTerm2 3.7.3, #1405).
            Self::Iterm2 => &[Sixel, Kitty, Iterm2(Iterm2Sign::Name)],
            Self::Warp => &[],
            // Neither implements kitty's placeholders correctly, Konsole's
            // SIXEL is buggy, and WezTerm draws better through iTerm2
            // (https://github.com/ratatui/ratatui-image/blob/v11.1.0/src/picker.rs#L119-L128).
            Self::WezTerm => &[Iterm2(Iterm2Sign::Name)],
            Self::Konsole => &[],
            // Its kitty answers but parses no Unicode placeholder (no `U` key,
            // https://github.com/xtermjs/xterm.js/blob/c58ea3637f3968e0e6e79cd92cf9aace7ef89ee2/addons/addon-image/src/kitty/KittyGraphicsTypes.ts#L39-L81).
            Self::XtermJs => &[Iterm2(Iterm2Sign::Sixel)],
            // Kitty over SIXEL where both answer
            // (https://github.com/ratatui/ratatui-image/blob/v11.1.0/src/picker.rs#L544-L554),
            // then the iTerm2 guess
            // (https://github.com/ratatui/ratatui-image/blob/v11.1.0/src/picker.rs#L136-L140).
            Self::SpeaksIterm2 => &[Kitty, Sixel, Iterm2(Iterm2Sign::Name)],
            // It repaints its window from the pictures it keeps
            // (https://github.com/ThomasDickey/xterm-snapshots/blob/xterm-415/graphics.c#L1568-L1579),
            // 16 at most
            // (https://github.com/ThomasDickey/xterm-snapshots/blob/xterm-415/graphics.h#L53),
            // fewer than a frame's tiles.
            Self::Xterm => &[],
            Self::Other => &[Kitty, Sixel],
        }
    }
}

/// The capability query in `env`, wrapped for tmux inside it.
fn query(env: &TermEnv) -> String {
    wire::ask(&QUESTIONS, Passthrough::new(env.tmux()))
}

/// What the terminal's answer and the environment together say: the first
/// protocol the terminal [animates](Terminal::animates) with that its answer
/// shows; the cell from its answer, unless that is in points, else from the
/// kernel's `window` size.
fn detected(answer: &Answer, env: &TermEnv, window: Option<WindowSize>) -> Detected {
    let animates = Terminal::of(answer.name.as_deref(), env).animates();
    let pick = animates.iter().copied().find(|p| p.shown_by(answer));
    let tmux = env.tmux();
    let divided = window.and_then(CellSize::of_window);
    // iTerm2 answers in points, half its pixels on a 2x screen, from 3.7.5
    // (<https://github.com/gnachman/iTerm2/blob/v3.7.5/sources/VT100/VT100Terminal.m#L2939-L2954>)
    // to 3.7.10
    // (<https://github.com/gnachman/iTerm2/blob/v3.7.10/sources/VT100/VT100Terminal.m#L3063-L3079>),
    // and in pixels from 3.7.11beta1
    // (<https://github.com/gnachman/iTerm2/blob/v3.7.11beta1/sources/VT100/VT100Terminal.m#L3101-L3116>).
    // Where it is in points, the window's cell is twice the answer.
    let in_points =
        |cell: &ReportedCell| divided.is_some_and(|d| d.w / 2 >= cell.w && d.h / 2 >= cell.h);
    // Inside tmux the window counts tmux's cell, 16x32
    // (<https://github.com/tmux/tmux/blob/3.8a/tmux.h#L122-L123>) until it learns
    // one (<https://github.com/tmux/tmux/blob/3.8a/window.c#L414-L417>), so it
    // says nothing about the terminal's answer.
    let answered = answer
        .cell
        .filter(|cell| tmux || !in_points(cell))
        .map(|ReportedCell { w, h }| CellSize { w, h });
    Detected {
        protocol: pick.map(Pick::protocol),
        named: pick == Some(Pick::Iterm2(Iterm2Sign::Name)),
        cell: answered.or(divided),
        window_cell: divided,
        tmux,
        unanimated: animates.is_empty(),
        shm: false,
    }
}

/// The most reply bytes read before a terminal that never sends the status
/// reply is given up on.
const MAX_REPLY_BYTES: usize = 4096;

/// Ask the terminal what it can do, when `ask`.
///
/// A failed query is a [`Probe`] outcome, not an error: every caller's fallback
/// is the classic profile, which is also what a terminal without graphics gets,
/// unless [`resolve`](super::resolve) goes on with a protocol the user names. A
/// visualiser that refuses to start because it could not ask a question would be
/// worse than one that draws the plain office.
///
/// Read-only: inside tmux it reads `allow-passthrough`, never turns it on.
pub(crate) fn probe(ask: bool) -> Probe {
    if !ask {
        return Probe::NotQueried;
    }
    let env = TermEnv::read();
    if passthrough_off(&env, tmux_passthrough) {
        return Probe::TmuxPassthroughOff;
    }
    let query = query(&env);
    let mut reader = Reader::new(KITTY_QUERY_ID);
    match crate::term::query_tty(query.as_bytes(), MAX_REPLY_BYTES, |chunk| {
        reader.feed(chunk)
    }) {
        None => Probe::NotQueried,
        Some(false) => Probe::NoAnswer(detected(reader.answer(), &env, window_size())),
        Some(true) => {
            let mut d = detected(reader.answer(), &env, window_size());
            d.shm = super::Route::may_share(d.protocol, d.tmux) && reads_shared_memory();
            Probe::Answered(d)
        }
    }
}

/// Whether the terminal reads kitty images from this host's shared memory:
/// asked to load an object we publish, it answers `OK` or an error.
fn reads_shared_memory() -> bool {
    let Ok(name) = super::shm::publish(&wire::PIXEL, std::time::Instant::now()) else {
        return false;
    };
    let id = super::kitty::process_base();
    let query = wire::ask(
        &[Question::Kitty {
            id,
            shm: Some(&name),
        }],
        Passthrough::new(false),
    );
    let mut reader = Reader::new(id);
    let answered = crate::term::query_tty(query.as_bytes(), MAX_REPLY_BYTES, |chunk| {
        reader.feed(chunk)
    });
    // The terminal unlinks what it read; this unlinks what it didn't.
    super::shm::unlink_all();
    answered == Some(true) && reader.answer().kitty
}

/// Whether tmux says that our pane passes no picture on, as `read` finds it.
/// Asked only of a tmux client (`$TMUX`): without it, as where ssh carried a
/// tmux `TERM` over, `tmux` asks the default server
/// (<https://github.com/tmux/tmux/blob/3.8a/tmux.c#L556-L577>), which isn't ours.
fn passthrough_off(env: &TermEnv, read: impl FnOnce() -> Option<bool>) -> bool {
    env.tmux_client && read() == Some(false)
}

/// Our pane's `allow-passthrough`, inherited value included
/// (<https://man.openbsd.org/OpenBSD-8.0/tmux.1#show-options>, `-A`); `None` when tmux cannot
/// say in time.
fn tmux_passthrough() -> Option<bool> {
    let mut tmux = std::process::Command::new("tmux");
    tmux.args(["show-options", "-Apv", "allow-passthrough"]);
    let out = output_within(tmux, SHORT_RUN_LIMIT).ok()??;
    if !out.status.success() {
        return None;
    }
    Some(matches!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "on" | "all"
    ))
}

/// The kernel's window size.
fn window_size() -> Option<WindowSize> {
    CrosstermBackend::new(std::io::stdout()).window_size().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(term: &str, term_program: &str) -> TermEnv {
        TermEnv {
            term: Some(term.to_string()).filter(|s| !s.is_empty()),
            term_program: Some(term_program.to_string()).filter(|s| !s.is_empty()),
            ..TermEnv::default()
        }
    }

    /// The answer of a terminal that gives `name`, if any, and speaks what its
    /// kitty and SIXEL answers say.
    fn answer(name: &str, (kitty, sixel): (bool, bool)) -> Answer {
        Answer {
            name: Some(name.to_string()).filter(|s| !s.is_empty()),
            kitty,
            sixel,
            cell: None,
        }
    }
    const NOTHING: (bool, bool) = (false, false);
    const KITTY: (bool, bool) = (true, false);
    const SIXEL: (bool, bool) = (false, true);
    const BOTH: (bool, bool) = (true, true);

    /// A window of `cells` columns and rows, `px` big.
    fn window(cells: (u16, u16), px: (u16, u16)) -> WindowSize {
        WindowSize {
            columns_rows: cells.into(),
            pixels: px.into(),
        }
    }

    /// An 80x24 window of 9x18 px cells.
    fn window_9x18() -> Option<WindowSize> {
        Some(window((80, 24), (80 * 9, 24 * 18)))
    }

    #[test]
    fn an_answer_is_in_points_only_when_both_its_sides_are() {
        for (w, h) in [(9, 9), (4, 18)] {
            let a = Answer {
                cell: Some(ReportedCell { w, h }),
                ..Answer::default()
            };
            assert_eq!(
                detected(&a, &TermEnv::default(), window_9x18()).cell,
                Some(CellSize { w, h })
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_tmux_that_never_answers_holds_up_no_start() {
        let dir = tempfile::tempdir().unwrap();
        let hung = [("tmux", "#!/bin/sh\nexec sleep 10\n", "")];
        let path = crate::install::tests::fake_on_path(dir.path(), &hung);
        temp_env::with_var("PATH", Some(path), || {
            let start = std::time::Instant::now();
            assert_eq!(tmux_passthrough(), None);
            assert!(start.elapsed() < std::time::Duration::from_secs(10));
        });
    }

    /// The cell each terminal's tiles are cut for, from its reply to the probe
    /// and the windows of a run, the first the probe's.
    #[test]
    fn the_cutaway_is_cut_for_the_terminals_cell() {
        const ITERM2: &[u8] =
            b"\x1b_Gi=31;OK\x1b\\\x1b[?64;1;2;4;6;17;18;21;22;52c\x1b[6;17;7t\x1b[0n";
        const GHOSTTY: &[u8] = b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22;52c\x1b[6;41;17t\x1b[0n";
        const GHOSTTY_AT_1X: &[u8] = b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22;52c\x1b[6;16;8t\x1b[0n";
        const VSCODE: &[u8] = b"\x1b_Gi=31;OK\x1b\\\x1b[?62;4;9;22c\x1b[6;18;9t\x1b[0n";
        const FOOT: &[u8] = b"\x1b[?62;4;22;28;52c\x1b[6;41;17t\x1b[0n";
        const RIO: &[u8] = b"\x1b_Gi=31;OK\x1b\\\x1b[?62;4;6;22;52c\x1b[6;34;17t\x1b[0n";
        let iterm2 = || env("xterm-256color", "iTerm.app");
        let ghostty = || env("xterm-ghostty", "ghostty");
        let vscode = || env("xterm-256color", "vscode");
        let tmux = || env("tmux-256color", "tmux");
        let density = pixtuoid_scene::pack::load_bundled_pack()
            .expect("the bundled pack loads")
            .max_density_variant();
        /// A window, and the cell a frame in it is cut for: `None` where only the
        /// probe read it.
        type Seen = (WindowSize, Option<(u16, u16)>);
        let runs: [(&str, TermEnv, &[u8], &[Seen]); 19] = [
            (
                "iTerm2 answers in points, then moves to a 1x screen",
                iterm2(),
                ITERM2,
                &[
                    (window((120, 36), (1680, 1224)), Some((14, 34))),
                    (window((120, 36), (840, 612)), Some((7, 17))),
                ],
            ),
            (
                "iTerm2 moves to a 1x screen before the first frame",
                iterm2(),
                ITERM2,
                &[
                    (window((120, 36), (1680, 1224)), None),
                    (window((120, 36), (840, 612)), Some((7, 17))),
                ],
            ),
            (
                "Ghostty zooms in before the first frame",
                ghostty(),
                GHOSTTY,
                &[
                    (window((100, 30), (1700, 1230)), None),
                    (window((80, 24), (1680, 1200)), Some((21, 50))),
                ],
            ),
            (
                "Ghostty counts 35 px below its last row",
                ghostty(),
                GHOSTTY,
                &[(window((100, 30), (1709, 1265)), Some((17, 41)))],
            ),
            (
                "Ghostty is resized by less than a row",
                ghostty(),
                GHOSTTY,
                &[
                    (window((100, 30), (1700, 1230)), Some((17, 41))),
                    (window((100, 30), (1700, 1265)), Some((17, 41))),
                    (window((100, 30), (1709, 1260)), Some((17, 41))),
                ],
            ),
            (
                "Ghostty zooms in and back",
                ghostty(),
                GHOSTTY,
                &[
                    (window((100, 30), (1700, 1230)), Some((17, 41))),
                    (window((94, 28), (1700, 1265)), Some((18, 45))),
                    (window((100, 30), (1700, 1265)), Some((17, 41))),
                ],
            ),
            (
                "Ghostty's font grows a pixel taller and no wider",
                ghostty(),
                GHOSTTY,
                &[
                    (window((100, 30), (1700, 1230)), Some((17, 41))),
                    (window((100, 29), (1700, 1230)), Some((17, 42))),
                ],
            ),
            (
                "Ghostty's font grows a pixel wider and no taller",
                ghostty(),
                GHOSTTY,
                &[
                    (window((100, 30), (1700, 1230)), Some((17, 41))),
                    (window((94, 30), (1700, 1230)), Some((18, 41))),
                ],
            ),
            (
                "Ghostty's font shrinks a pixel shorter and no narrower",
                ghostty(),
                GHOSTTY,
                &[
                    (window((100, 30), (1700, 1230)), Some((17, 41))),
                    (window((100, 29), (1700, 1205)), Some((17, 41))),
                    (window((100, 30), (1700, 1205)), Some((17, 40))),
                ],
            ),
            (
                "Ghostty's font shrinks a pixel narrower and no shorter",
                ghostty(),
                GHOSTTY,
                &[
                    (window((100, 30), (1700, 1230)), Some((17, 41))),
                    (window((106, 30), (1700, 1230)), Some((16, 41))),
                ],
            ),
            (
                "foot's font grows a pixel taller and no wider, its window whole cells",
                env("foot", "foot"),
                FOOT,
                // The kernel gets whole cells
                // (<https://codeberg.org/dnkl/foot/src/tag/1.29.0/render.c#L4366-L4370>).
                &[
                    (window((100, 30), (1700, 1230)), Some((17, 41))),
                    (window((100, 29), (1700, 1218)), Some((17, 42))),
                ],
            ),
            (
                "rio's new tab beside a split counts 42 px of margin too many",
                env("xterm-rio", "rio"),
                RIO,
                // At 2x: the window is less its margin in logical pixels
                // (<https://github.com/raphamorim/rio/blob/v0.5.32/frontends/rioterm/src/renderer/utils.rs#L46-L48>),
                // the rows less it in physical ones
                // (<https://github.com/raphamorim/rio/blob/v0.5.32/frontends/rioterm/src/layout/mod.rs#L64-L66>).
                &[(window((100, 36), (1700, 1266)), Some((17, 34)))],
            ),
            (
                "VS Code rounds a cell of 8.5x17.5 CSS px",
                vscode(),
                VSCODE,
                // The answer is rounded: `GET_CELL_SIZE_PIXELS` in
                // <https://unpkg.com/@xterm/xterm@6.1.0-beta.337/src/browser/CoreBrowserTerminal.ts>.
                &[(window((100, 30), (850, 525)), Some((9, 18)))],
            ),
            (
                "VS Code sets its window's pixels late, then zooms in",
                vscode(),
                VSCODE,
                &[
                    (window((100, 30), (0, 0)), Some((9, 18))),
                    (window((100, 30), (850, 525)), Some((9, 18))),
                    (window((85, 25), (850, 525)), Some((10, 21))),
                ],
            ),
            (
                "tmux never learns its pixels",
                tmux(),
                GHOSTTY,
                &[
                    (window((100, 30), (1600, 960)), Some((17, 41))),
                    (window((90, 30), (1440, 960)), Some((17, 41))),
                ],
            ),
            (
                "tmux learns its pixels later, Ghostty's leftover shared out",
                tmux(),
                GHOSTTY,
                // tmux asks its terminal where the kernel has none
                // (<https://github.com/tmux/tmux/blob/3.8a/tty.c#L146-L153>).
                &[
                    (window((100, 30), (1600, 960)), Some((17, 41))),
                    (window((100, 29), (1700, 1218)), Some((17, 41))),
                ],
            ),
            (
                "tmux's terminal, Ghostty, loses a row to a resize of less than one",
                tmux(),
                GHOSTTY,
                &[
                    (window((100, 30), (1700, 1230)), Some((17, 41))),
                    (window((100, 29), (1700, 1218)), Some((17, 41))),
                ],
            ),
            (
                "tmux never learns its pixels, over a terminal at 1x",
                tmux(),
                GHOSTTY_AT_1X,
                &[(window((100, 30), (1600, 960)), Some((8, 16)))],
            ),
            (
                "tmux's terminal zooms in",
                tmux(),
                GHOSTTY,
                &[
                    (window((100, 30), (1700, 1230)), Some((17, 41))),
                    (window((80, 24), (1680, 1200)), Some((21, 50))),
                ],
            ),
        ];
        for (run, env, reply, windows) in runs {
            let mut reader = Reader::new(KITTY_QUERY_ID);
            assert!(reader.feed(reply), "{run}");
            let boot = windows.first().map(|(window, _)| *window);
            let d = detected(reader.answer(), &env, boot);
            let scene = ratatui::layout::Rect::new(0, 0, 80, 24);
            let kitty = Some(ImageProtocol::Kitty);
            let plan =
                crate::graphics::resolve(kitty, Probe::Answered(d), density, scene.as_size());
            let plan = plan.cutaway().expect("a cutaway");
            let mut cutaway =
                crate::tui::cutaway::TileCutaway::new(plan, Box::new(std::io::sink()));
            for (n, (window, cell)) in windows.iter().enumerate() {
                let Some((w, h)) = *cell else { continue };
                let fitted = cutaway.fit_to(scene, Some(*window)).expect("fits");
                assert_eq!(fitted.cell, CellSize { w, h }, "{run}, window {n}");
            }
        }
    }

    /// A cell-size reply in any form but xterm's leaves the cell to the
    /// window, as no reply does.
    #[test]
    fn a_cell_size_reply_led_by_another_number_leaves_the_window_s_cell() {
        let mut reader = Reader::new(KITTY_QUERY_ID);
        assert!(reader.feed(b"\x1b[?62;4c\x1b[4;800;1200t\x1b[0n"));
        let d = detected(reader.answer(), &TermEnv::default(), window_9x18());
        let cell = Some(CellSize { w: 9, h: 18 });
        assert_eq!((d.protocol, d.cell), (Some(ImageProtocol::Sixel), cell));
    }

    #[test]
    fn a_terminal_that_answers_without_a_cell_size_falls_back_to_the_window() {
        let (sixel, env) = (answer("", SIXEL), TermEnv::default());
        let d = detected(&sixel, &env, window_9x18());
        assert_eq!(d.protocol, Some(ImageProtocol::Sixel));
        assert_eq!(d.cell, Some(CellSize { w: 9, h: 18 }));
        assert_eq!(detected(&sixel, &env, None).cell, None);
    }

    /// An answer nobody asked for never comes, and reads as a "no".
    #[test]
    fn every_terminal_is_asked_for_its_name_its_protocols_and_its_cell() {
        let query = query(&TermEnv::default());
        for question in ["\x1b[>q", "\x1b_Ga=q,", "\x1b[c", "\x1b[16t"] {
            assert!(query.contains(question), "{question:?} in {query:?}");
        }
    }

    /// What each terminal draws through by its own name and answers, and
    /// whether the name alone says so; the same whatever the environment names
    /// ([`Terminal::of`]).
    #[test]
    fn each_terminal_draws_through_what_its_own_name_says() {
        use ImageProtocol::{Iterm2, Kitty, Sixel};
        let rows = [
            // Its SIXEL alone keeps up with a 16x frame ([`Terminal::animates`]).
            ("iTerm2 3.7.10", BOTH, Some(Sixel), false),
            ("iTerm2 3.7.10", KITTY, Some(Kitty), false),
            ("iTerm2 3.7.10", NOTHING, Some(Iterm2), true),
            // These answer kitty's query, and its placeholders fail in them
            // ([`Terminal::animates`]).
            ("Warp(v0.2026.09.30)", KITTY, None, false),
            ("WezTerm 20240203-110809-5046fc22", BOTH, Some(Iterm2), true),
            ("Konsole 26.12.0", BOTH, None, false),
            ("xterm.js(6.1.0-beta.337)", BOTH, Some(Iterm2), false),
            // Its image addon isn't loaded, or is, with SIXEL off ([`Iterm2Sign::Sixel`]).
            ("xterm.js(6.1.0-beta.337)", NOTHING, None, false),
            ("xterm.js(6.1.0-beta.337)", KITTY, None, false),
            ("mintty 3.8.4", NOTHING, Some(Iterm2), true),
            ("Rio 0.5.32", BOTH, Some(Kitty), false),
            ("Rio 0.5.32", NOTHING, Some(Iterm2), true),
            ("Bobcat 0.9.9", SIXEL, Some(Sixel), false),
            ("Bobcat 0.9.9", NOTHING, Some(Iterm2), true),
            ("XTerm(415)", SIXEL, None, false),
            ("ghostty 1.4.0", KITTY, Some(Kitty), false),
            ("contour 0.8.0.9335", SIXEL, Some(Sixel), false),
            ("Zellij(4602)", NOTHING, None, false),
        ];
        let tmux_client = TermEnv {
            tmux_client: true,
            ..env("tmux-256color", "tmux")
        };
        for (name, answers, protocol, named) in rows {
            for env in [
                TermEnv::default(),
                env("xterm-256color", "Tabby"),
                tmux_client.clone(),
            ] {
                let d = detected(&answer(name, answers), &env, None);
                assert_eq!(
                    (d.protocol, d.named),
                    (protocol, named),
                    "{name} in {env:?}"
                );
            }
        }
    }

    /// Of the terminals that give no name, Tabby and Hyper have the environment's
    /// ([`Terminal::of`]), and draw iTerm2's images once they list SIXEL
    /// ([`Iterm2Sign::Sixel`]); any other draws what it answers, kitty's before
    /// SIXEL, whatever the environment names.
    #[test]
    fn without_a_name_only_tabby_and_hyper_are_named_by_the_environment() {
        use ImageProtocol::{Iterm2, Kitty, Sixel};
        for (program, answers, want) in [
            ("Tabby", SIXEL, Some(Iterm2)),
            ("Hyper", SIXEL, Some(Iterm2)),
            ("Tabby", NOTHING, None),
            ("foot", SIXEL, Some(Sixel)),
            ("", BOTH, Some(Kitty)),
            // Each draws something else, or nothing, were the environment trusted
            // to name it.
            ("iTerm.app", BOTH, Some(Kitty)),
            ("WarpTerminal", KITTY, Some(Kitty)),
            ("WezTerm", BOTH, Some(Kitty)),
            ("vscode", SIXEL, Some(Sixel)),
            ("mintty", NOTHING, None),
            ("rio", NOTHING, None),
            ("Bobcat", NOTHING, None),
        ] {
            let d = detected(&answer("", answers), &env("xterm-256color", program), None);
            assert_eq!(d.protocol, want, "{program}");
        }
    }

    /// A terminal the cutaway can't animate in is told from one without a
    /// protocol, its cell kept for a `--protocol` that forces one.
    #[test]
    fn a_terminal_without_a_protocol_that_animates_says_so_and_keeps_its_cell() {
        let cell = Some(CellSize { w: 9, h: 18 });
        for (name, unanimated) in [("Warp(v0.2026.09.30)", true), ("Zellij(4602)", false)] {
            let d = detected(&answer(name, NOTHING), &TermEnv::default(), window_9x18());
            assert_eq!((d.protocol, d.cell, d.unanimated), (None, cell, unanimated));
        }
    }

    /// `$TMUX` alone puts this process inside tmux: the image is wrapped, and
    /// the link is tmux's.
    #[test]
    fn a_tmux_client_is_inside_tmux_whatever_its_term() {
        let pane = TermEnv {
            tmux_client: true,
            ..env("xterm-256color", "")
        };
        assert!(detected(&answer("", KITTY), &pane, None).tmux);
        assert!(pane.link().tmux);
        assert!(query(&pane).starts_with("\x1bPtmux;"), "{:?}", query(&pane));
    }

    #[test]
    fn passthrough_is_read_only_for_a_tmux_clients_own_pane() {
        let carried = env("tmux-256color", "");
        assert!(!passthrough_off(&carried, || panic!("read for no client")));
        let own = TermEnv {
            tmux_client: true,
            ..carried
        };
        for (passes, off) in [(Some(false), true), (Some(true), false), (None, false)] {
            assert_eq!(passthrough_off(&own, || passes), off, "{passes:?}");
        }
    }

    #[test]
    fn tmux_is_named_by_term_or_term_program() {
        assert!(env("tmux-256color", "").tmux());
        assert!(env("xterm-ghostty", "tmux").tmux());
        assert!(!env("screen-256color", "ghostty").tmux());
        assert!(!TermEnv::default().tmux());
    }
}
