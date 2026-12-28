//! The graphics probe's bytes both ways: the questions it writes, the reader
//! for the terminal's answer, and what kitty's images share with them: how an
//! image is loaded, and tmux's passthrough.

use miniz_oxide::deflate::{CompressionLevel, compress_to_vec_zlib};

/// How an escape reaches the terminal: as written, or inside tmux's
/// passthrough (<https://man.openbsd.org/OpenBSD-8.0/tmux.1#allow-passthrough>), which takes the
/// escape's own ESCs doubled (<https://github.com/tmux/tmux/blob/3.8/input.c#L683-L699>).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Passthrough {
    pub(crate) open: &'static str,
    pub(crate) esc: &'static str,
    pub(crate) close: &'static str,
}

impl Passthrough {
    /// tmux's when `tmux`, else none.
    pub(crate) const fn new(tmux: bool) -> Self {
        if tmux {
            Self {
                open: "\x1bPtmux;",
                esc: "\x1b\x1b",
                close: "\x1b\\",
            }
        } else {
            Self {
                open: "",
                esc: "\x1b",
                close: "",
            }
        }
    }
}

/// The keys and payload that carry one image by a [`Medium`](super::Medium).
pub(crate) struct Load {
    transport_keys: String,
    /// What the escapes carry.
    pub(crate) payload: String,
}

impl Load {
    /// `rgb` in the escapes, compressed
    /// (<https://sw.kovidgoyal.net/kitty/graphics-protocol/#compression>).
    pub(crate) fn zlib(rgb: &[u8]) -> Self {
        let zlib = tracing::trace_span!("tile.zlib")
            .in_scope(|| compress_to_vec_zlib(rgb, CompressionLevel::BestSpeed as u8));
        Self {
            transport_keys: "o=z".to_owned(),
            payload: tracing::trace_span!("tile.base64")
                .in_scope(|| base64_simd::STANDARD.encode_to_string(zlib)),
        }
    }

    /// The shared-memory object `name`, which holds the RGB's `len` bytes; its own
    /// size may be more, as macOS rounds it up to a page
    /// (<https://github.com/apple-oss-distributions/xnu/blob/f6217f891ac0bb64f3d375211650a4c1ff8ca1ea/bsd/kern/posix_shm.c#L607-L643>),
    /// so `S` says how much to read
    /// (<https://sw.kovidgoyal.net/kitty/graphics-protocol/#local-client>).
    #[cfg(unix)]
    pub(crate) fn shm(name: &str, len: usize) -> Self {
        Self {
            transport_keys: format!("t=s,S={len}"),
            payload: base64_simd::STANDARD.encode_to_string(name),
        }
    }

    /// The keys that load it as image `id`, `width` by `height` pixels, to
    /// show through Unicode placeholders: a tile's transmit (`a=T`) and the
    /// probe's query (`a=q`) both.
    pub(crate) fn keys(&self, action: char, id: u32, (width, height): (u32, u32)) -> String {
        let transport = &self.transport_keys;
        format!("a={action},U=1,i={id},f=24,{transport},s={width},v={height}")
    }
}

/// The 1x1 RGB image a [`Question::Kitty`] loads.
#[cfg(unix)]
pub(crate) const PIXEL: [u8; 3] = [0; 3];

/// One question the probe asks, each answered by a reply of its own.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Question<'a> {
    /// The terminal's name and version (`CSI > q`, XTVERSION,
    /// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Functions-using-CSI-_-ordered-by-the-final-character_s_>).
    Name,
    /// kitty's query action: load [`PIXEL`] as image `id` without storing it,
    /// from the escape, or with `shm` from this host's shared-memory object of
    /// that name
    /// (<https://sw.kovidgoyal.net/kitty/graphics-protocol/#querying-support-and-available-transmission-mediums>).
    /// It asks with a tile's [own keys](Load::keys): Contour takes a plain image
    /// and refuses a compressed one
    /// (<https://github.com/contour-terminal/contour/blob/v0.8.0.9335/src/vtbackend/screen/Screen.cpp#L5670-L5673>),
    /// and Zellij refuses the placeholders
    /// (<https://github.com/zellij-org/zellij/blob/v0.46.2/zellij-server/src/panes/kitty_graphics/parser.rs#L495-L502>).
    Kitty { id: u32, shm: Option<&'a str> },
    /// The primary device attributes, which list SIXEL as `4` (`CSI Ps c`,
    /// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Functions-using-CSI-_-ordered-by-the-final-character_s_>).
    Attributes,
    /// The cell's size in pixels (`CSI 16 t`,
    /// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Functions-using-CSI-_-ordered-by-the-final-character_s_>).
    CellSize,
}

/// The bytes asking `questions` inside `passthrough`, then the device-status
/// request (`CSI 5 n`,
/// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Functions-using-CSI-_-ordered-by-the-final-character_s_>)
/// every terminal answers
/// (<https://github.com/ratatui/ratatui-image/blob/v11.1.0/src/picker/cap_parser.rs#L157-L159>),
/// whose reply ends the answer.
#[cfg(unix)]
pub(crate) fn ask(questions: &[Question<'_>], passthrough: Passthrough) -> String {
    use std::fmt::Write as _;
    let Passthrough { open, esc, close } = passthrough;
    let mut out = String::from(open);
    for question in questions {
        let _ = match *question {
            Question::Name => write!(out, "{esc}[>q"),
            Question::Kitty { id, shm } => {
                let load = match shm {
                    None => Load::zlib(&PIXEL),
                    Some(name) => Load::shm(name, PIXEL.len()),
                };
                let (keys, payload) = (load.keys('q', id, (1, 1)), load.payload);
                write!(out, "{esc}_G{keys};{payload}{esc}\\")
            }
            Question::Attributes => write!(out, "{esc}[c"),
            Question::CellSize => write!(out, "{esc}[16t"),
        };
    }
    let _ = write!(out, "{esc}[5n{close}");
    out
}

/// What the terminal answered, as far as the [`Question`]s go.
#[cfg(unix)]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Answer {
    /// The name the terminal gives itself, its version after it.
    pub(crate) name: Option<String>,
    /// The kitty query answered `OK`.
    pub(crate) kitty: bool,
    /// The device attributes list SIXEL.
    pub(crate) sixel: bool,
    /// The first well-formed cell size reported.
    pub(crate) cell: Option<ReportedCell>,
}

/// A cell's size as the terminal reports it: some iTerm2s do in points, so only
/// `probe::detected`, which names them, makes a [`CellSize`](super::CellSize) of
/// one.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReportedCell {
    pub(crate) w: u16,
    pub(crate) h: u16,
}

/// Where the [`Reader`] is in an escape sequence: the DEC parser's states
/// (<https://vt100.net/emu/dec_ansi_parser>), except that an APC is kept as a
/// DCS is, since kitty answers in one: here, a string is either.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    Csi,
    /// A string, its introducer first in [`Reader::seq`].
    String,
    /// An ESC inside one: the ST's first byte, or a new escape.
    StringEscape,
}

#[cfg(unix)]
const ESC: u8 = 0x1b;

/// Reads the terminal's answer a chunk at a time, keeping what it says about
/// the [`Question`]s and skipping the rest: replies to nothing asked, and
/// whatever the user types meanwhile.
#[cfg(unix)]
pub(crate) struct Reader {
    kitty_id: u32,
    state: State,
    /// The current sequence's bytes: a CSI's after its introducer.
    seq: Vec<u8>,
    answer: Answer,
    ended: bool,
}

#[cfg(unix)]
impl Reader {
    /// A reader whose kitty answer is image `kitty_id`'s.
    pub(crate) fn new(kitty_id: u32) -> Self {
        Self {
            kitty_id,
            state: State::Ground,
            seq: Vec::new(),
            answer: Answer::default(),
            ended: false,
        }
    }

    /// Read one chunk; `true` once the device-status reply that ends the
    /// answer has arrived, after which nothing more is read.
    pub(crate) fn feed(&mut self, chunk: &[u8]) -> bool {
        for &byte in chunk {
            if self.ended {
                break;
            }
            self.step(byte);
        }
        self.ended
    }

    pub(crate) fn answer(&self) -> &Answer {
        &self.answer
    }

    fn step(&mut self, byte: u8) {
        if self.state == State::StringEscape {
            if byte == b'\\' {
                self.string();
                self.state = State::Ground;
                return;
            }
            self.state = State::Escape;
        }
        self.state = match (self.state, byte) {
            (State::String, ESC) => State::StringEscape,
            (State::String, _) => {
                self.seq.push(byte);
                State::String
            }
            (_, ESC) => State::Escape,
            (State::Escape, b'[') => {
                self.seq.clear();
                State::Csi
            }
            (State::Escape, b'P' | b'_') => {
                self.seq.clear();
                self.seq.push(byte);
                State::String
            }
            // Parameter and intermediate bytes.
            (State::Csi, 0x20..=0x3f) => {
                self.seq.push(byte);
                State::Csi
            }
            (State::Csi, 0x40..=0x7e) => {
                self.csi(byte);
                State::Ground
            }
            _ => State::Ground,
        };
    }

    fn csi(&mut self, final_byte: u8) {
        match final_byte {
            b'c' => {
                if let Some(attributes) = self.seq.strip_prefix(b"?") {
                    self.answer.sixel |= params(attributes).any(|p| p == b"4");
                }
            }
            // `CSI 6 ; height ; width t`, xterm's reply to `CSI 16 t`.
            b't' => {
                let mut p = params(&self.seq);
                if let (Some(b"6"), Some(h), Some(w), None) =
                    (p.next(), p.next(), p.next(), p.next())
                {
                    let cell = number(h)
                        .zip(number(w))
                        .filter(|&(h, w)| h > 0 && w > 0)
                        .map(|(h, w)| ReportedCell { w, h });
                    self.answer.cell = self.answer.cell.or(cell);
                }
            }
            b'n' => self.ended |= self.seq == b"0",
            _ => {}
        }
    }

    /// The reply to [`Question::Name`], `DCS > | name ST`, or to
    /// [`Question::Kitty`], APC `G` then its keys, `;` and `OK` or an error.
    fn string(&mut self) {
        if let Some(name) = self.seq.strip_prefix(b"P>|") {
            self.answer.name = String::from_utf8(name.to_vec()).ok();
        }
        let Some(body) = self.seq.strip_prefix(b"_G") else {
            return;
        };
        let mut parts = body.splitn(2, |&b| b == b';');
        let (Some(keys), Some(message)) = (parts.next(), parts.next()) else {
            return;
        };
        let ours = keys
            .split(|&b| b == b',')
            .any(|key| key.strip_prefix(b"i=").and_then(number) == Some(self.kitty_id));
        self.answer.kitty |= ours && message == b"OK";
    }
}

#[cfg(unix)]
fn params(seq: &[u8]) -> impl Iterator<Item = &[u8]> {
    seq.split(|&b| b == b';')
}

#[cfg(unix)]
fn number<T: std::str::FromStr>(digits: &[u8]) -> Option<T> {
    std::str::from_utf8(digits).ok()?.parse().ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn read(id: u32, reply: &[u8]) -> (Answer, bool) {
        let mut reader = Reader::new(id);
        let ended = reader.feed(reply);
        (reader.answer().clone(), ended)
    }

    const QUESTIONS: [Question<'static>; 4] = [
        Question::Name,
        Question::Kitty {
            id: 7,
            shm: Some("/pxt1-0"),
        },
        Question::Attributes,
        Question::CellSize,
    ];

    #[test]
    fn a_query_asks_each_question_then_for_the_status() {
        assert_eq!(
            ask(&QUESTIONS, Passthrough::new(false)),
            "\x1b[>q\x1b_Ga=q,U=1,i=7,f=24,t=s,S=3,s=1,v=1;L3B4dDEtMA==\x1b\\\
             \x1b[c\x1b[16t\x1b[5n"
        );
    }

    /// Inside tmux the whole query rides one passthrough, its ESCs doubled.
    #[test]
    fn inside_tmux_the_query_rides_one_passthrough() {
        assert_eq!(
            ask(&QUESTIONS, Passthrough::new(true)),
            "\x1bPtmux;\x1b\x1b[>q\
             \x1b\x1b_Ga=q,U=1,i=7,f=24,t=s,S=3,s=1,v=1;L3B4dDEtMA==\x1b\x1b\\\
             \x1b\x1b[c\x1b\x1b[16t\x1b\x1b[5n\x1b\\"
        );
    }

    /// The query is a 1x1 tile's own transmit but for its action, its
    /// placement and its silence, so an `OK` covers what a tile needs.
    #[test]
    fn the_kitty_query_asks_for_a_tiles_own_transmit() {
        let tile = crate::graphics::tiles::Tile {
            index: 0,
            col: 0,
            row: 0,
            cols: 1,
            rows: 1,
        };
        let image = crate::graphics::tiles::TileImage {
            tile,
            width: 1,
            height: 1,
            rgb: PIXEL.to_vec(),
        };
        let sent =
            crate::graphics::kitty::transmit(31, &image, false, crate::graphics::Medium::Direct);
        let sent = String::from_utf8(sent).expect("ascii");
        let asked = ask(
            &[Question::Kitty { id: 31, shm: None }],
            Passthrough::new(false),
        );
        assert_eq!(
            asked,
            sent.replace("a=T", "a=q").replace(",c=1,r=1,q=2,m=0", "") + "\x1b[5n"
        );
    }

    /// Ghostty's name, and a kitty-and-SIXEL terminal's other replies: the
    /// kitty acknowledgement, a DA1 with SIXEL, the cell size, and the status
    /// reply that ends it.
    const FULL_REPLY: &[u8] =
        b"\x1bP>|ghostty 1.4.0\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[?62;4;22c\x1b[6;41;17t\x1b[0n";

    #[test]
    fn a_full_reply_ends_at_the_status_reply_and_keeps_what_came_before() {
        assert_eq!(
            read(31, FULL_REPLY),
            (
                Answer {
                    name: Some("ghostty 1.4.0".into()),
                    kitty: true,
                    sixel: true,
                    cell: Some(ReportedCell { w: 17, h: 41 }),
                },
                true
            )
        );
    }

    #[test]
    fn a_reply_split_across_reads_ends_on_its_last_chunk() {
        for at in 1..FULL_REPLY.len() {
            let (head, tail) = FULL_REPLY.split_at(at);
            let mut reader = Reader::new(31);
            assert!(!reader.feed(head), "split at {at}");
            assert!(reader.feed(tail), "split at {at}");
            assert_eq!(*reader.answer(), read(31, FULL_REPLY).0, "split at {at}");
        }
    }

    /// A string cut short gives way to the next escape, so the status reply
    /// still ends the answer.
    #[test]
    fn an_unterminated_string_gives_way_to_the_status_reply() {
        for cut in [&b"\x1b_Gi=31;OK\x1b[0n"[..], b"\x1bP>|kitty(0.51.1)\x1b[0n"] {
            assert_eq!(read(31, cut), (Answer::default(), true), "{cut:?}");
        }
    }

    /// Only an XTVERSION reply is a name: not another DCS, nor an APC of the
    /// same text.
    #[test]
    fn only_the_name_reply_form_is_a_name() {
        for other in [&b"\x1bP1$r0m\x1b\\"[..], b"\x1b_>|kitty(0.51.1)\x1b\\"] {
            assert_eq!(read(31, other).0.name, None, "{other:?}");
        }
    }

    /// Nothing after the status reply is read: it answers another query.
    #[test]
    fn nothing_after_the_status_reply_is_read() {
        let mut reader = Reader::new(31);
        assert!(reader.feed(b"\x1b[0n\x1b[?62;4c"));
        assert!(reader.feed(b"\x1b_Gi=31;OK\x1b\\"));
        assert_eq!(*reader.answer(), Answer::default());
    }

    /// Only the reader's own image answering `OK` counts: an error, or
    /// another image's `OK`, does not.
    #[test]
    fn only_the_reader_s_own_image_answering_ok_counts() {
        assert!(read(7, b"\x1b_Gi=7;OK\x1b\\\x1b[0n").0.kitty);
        assert!(
            !read(7, b"\x1b_Gi=7;EBADF:Failed to read image\x1b\\\x1b[0n")
                .0
                .kitty
        );
        assert!(!read(7, b"\x1b_Gi=31;OK\x1b\\\x1b[0n").0.kitty);
        assert!(!read(7, b"\x1b[0n").0.kitty);
    }

    /// Typing and stray escapes around the replies are skipped (ratatui-image
    /// 11.1.0's garbage cases, `cap_parser.rs:329-348`).
    #[test]
    fn garbage_around_the_replies_is_skipped() {
        assert_eq!(
            read(31, b"\x1bhonkey\x1btonkey\x1b[42\x1b\\"),
            (Answer::default(), false)
        );
        assert_eq!(
            read(31, b"\x1bgarbage...\x1b[?64;5c\x1b[0n"),
            (Answer::default(), true)
        );
        assert_eq!(
            read(31, b"\x1b[6;7;14t\x1bgarbage...\x1b[?64;5c\x1b[0n"),
            (
                Answer {
                    cell: Some(ReportedCell { w: 14, h: 7 }),
                    ..Answer::default()
                },
                true
            )
        );
        assert!(read(31, b"typed\x1b_Gi=31;OK\x1b\\").0.kitty);
    }

    /// Only xterm's cell-size reply form is a cell size: a `t` reply led by
    /// any other number (`CSI 4 ; height ; width t` is the window's pixels)
    /// is not, and neither is a zero side, so the window's size stands in.
    #[test]
    fn only_the_cell_size_reply_form_is_a_cell_size() {
        assert_eq!(read(31, b"\x1b[4;800;1200t\x1b[0n").0.cell, None);
        assert_eq!(read(31, b"\x1b[9;41;17t\x1b[0n").0.cell, None);
        assert_eq!(read(31, b"\x1b[6;0;17t\x1b[0n").0.cell, None);
        assert_eq!(read(31, b"\x1b[6;41;0t\x1b[0n").0.cell, None);
        assert_eq!(read(31, b"\x1b[6;41t\x1b[0n").0.cell, None);
    }

    /// A DA1 without the `?` of a primary reply lists nothing, and a status
    /// other than `0` ends nothing.
    #[test]
    fn only_a_primary_attributes_reply_lists_sixel_and_only_status_ok_ends() {
        assert!(!read(31, b"\x1b[>1;4;0c\x1b[0n").0.sixel);
        assert!(!read(31, b"\x1b[3n").1);
    }

    /// Every byte, after every prefix that leaves the reader mid-sequence,
    /// is read without a panic, and only a status reply ends the answer.
    #[test]
    fn every_byte_in_every_state_is_read() {
        let prefixes: [&[u8]; 9] = [
            b"",
            b"\x1b",
            b"\x1b[",
            b"\x1b[6;41;",
            b"\x1b_G",
            b"\x1b_Gi=31;OK",
            b"\x1b_Gi=31;OK\x1b",
            b"\x1bP>|kitty",
            b"\x1bP>|kitty\x1b",
        ];
        for prefix in prefixes {
            for byte in 0..=u8::MAX {
                let mut reader = Reader::new(31);
                assert!(!reader.feed(prefix));
                assert!(!reader.feed(&[byte, byte]), "{prefix:?} {byte}");
            }
        }
    }
}
