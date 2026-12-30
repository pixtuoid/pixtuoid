//! The cutaway as terminal images: a frame's changed tiles are encoded in the
//! plan's protocol, kitty's written before ratatui's flush and SIXEL's and
//! iTerm2's after it, once the frame's text cells are known.
//!
//! - kitty shows every tile through Unicode placeholders, which are ordinary
//!   text, so a modal or tooltip drawn after them takes their cells as any
//!   text would (<https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders>).
//! - SIXEL draws pixels at the cursor
//!   (<https://vt100.net/docs/vt3xx-gp/chapter14.html#S14.4.1>), and iTerm2 too
//!   (opinion). Their cells are left out of
//!   ratatui's diff, and a tile under text is sent without its text cells:
//!   text and image never share a cell.

use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use pixtuoid_scene::layout::Size;
use pixtuoid_scene::look::Dirty;
use pixtuoid_scene::look::Picture;
use pixtuoid_scene::screen::Admit;
use pixtuoid_scene::sprite::format::Density;
use pixtuoid_scene::sprite::{Rgb, RgbBuffer};
use ratatui::backend::WindowSize;
use ratatui::buffer::{Buffer, Cell, CellDiffOption};
use ratatui::layout::{Position, Rect};

use crate::graphics::tiles::{Carve, Changed, Tiles};
use crate::graphics::{CellSize, ImageProtocol, cutaway_fit, iterm2, kitty, sixel};
use crate::jank::FrameSend;
use crate::tui::geometry::SceneGeometry;
use pixtuoid_scene::render_scale::PixelFit;

/// Where the transmits go: the terminal ratatui's backend also writes to.
pub(crate) type Sink = Box<dyn Write + Send>;

/// What an image cell no kitty placeholder names holds before the frame's
/// text is drawn: a symbol no text sets, which ratatui's diff skips, so the
/// flush never blanks the pixels.
static SENTINEL: Cell = {
    let mut cell = Cell::new("\u{F8FF}");
    cell.set_diff_option(CellDiffOption::Skip);
    cell
};

/// The SIXEL and iTerm2 pictures sent before every tile is owed again. iTerm2
/// numbers each picture from one counter of its app's
/// (<https://github.com/gnachman/iTerm2/blob/v3.7.10/sources/ScreenChar/ScreenChar.m#L190>),
/// which starts over at 0xf000
/// (<https://github.com/gnachman/iTerm2/blob/v3.7.10/sources/ExternalSessionState/ComplexCharRegistry.swift#L29>)
/// and gives out the number of a tile still on screen
/// (<https://github.com/gnachman/iTerm2/blob/v3.7.10/sources/ExternalSessionState/ComplexCharRegistry.swift#L242-L258>),
/// which then shows the newer picture. Half a round leaves the rest to what
/// else counts on it.
pub(crate) const PICTURES_BEFORE_WHOLE: usize = 0xf000 / 2;

/// What a frame's tiles are cut for: the scene's cells, each `cell` big, and
/// the office fitted over them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Fitted {
    pub(crate) scene: Rect,
    pub(crate) cell: CellSize,
    pub(crate) fit: PixelFit,
}

impl Fitted {
    /// The look the office renders in: the cutaway, its world text left to
    /// the terminal, which sets it in its own font.
    pub(crate) fn look(self) -> pixtuoid_scene::look::Look {
        self.fit.look(
            pixtuoid_scene::look::LookKind::Cutaway,
            pixtuoid_scene::look::WorldText::Host(self.geometry().map()),
        )
    }

    /// The image's cells, its top-left on the scene's.
    pub(crate) fn geometry(self) -> SceneGeometry {
        SceneGeometry::Cutaway {
            origin: self.scene.as_position(),
            cell: self.cell,
            scale: self.fit.scale(),
        }
    }
}

/// The cutaway's tiles, and what of them the terminal holds.
pub(crate) struct TileCutaway {
    /// The plan's cell.
    planned: CellSize,
    /// The window's cell as the probe read it, else as the first window that
    /// reports pixels gives it.
    first_window_cell: Option<CellSize>,
    density: Density,
    route: crate::graphics::Route,
    /// [`kitty::process_base`].
    base: u32,
    /// `None` while classic paints.
    fitted: Option<Fitted>,
    /// The office its last fit laid out, the boot fit's before any: what a
    /// floor's seats are held to while it has no fit.
    seats: Size,
    tiles: Tiles,
    /// What the tiles are cut from when sent: the last frame, or a slide's
    /// two composed.
    image: RgbBuffer,
    /// The last frame or slide the screen held back: [`Self::image`] lags
    /// it whatever the next frame's damage.
    image_behind: bool,
    /// What the last image showed: a floor's raster diffs against its own
    /// last frame, so any other image before it — a slide, another floor —
    /// leaves the tiles differing anywhere.
    shown: Option<Shown>,
    /// The image's top-left cell.
    origin: Position,
    out: Sink,
    /// This frame's write, once queued; its tiles carved around the frame's
    /// text once that is drawn.
    pending: Option<Pending>,
    /// Set once SIXEL or iTerm2 pixels are written, for the unwind
    /// ([`crate::graphics::grid_unwind`]).
    in_grid: &'static AtomicBool,
    /// The SIXEL and iTerm2 pictures sent toward [`PICTURES_BEFORE_WHOLE`].
    pictures: usize,
    /// The [`Pending::at`] of the last transmits written, for the protocol's
    /// cadence.
    sent_at: Option<Duration>,
    /// What the last frame's transmits did, for its jank report.
    last: FrameSend,
    /// The cores a frame's encode splits across: [`pixtuoid_scene::par::cores`],
    /// or a test's (`split_across`).
    cores: usize,
}

/// A queued write: the tiles it sends.
struct Pending {
    tiles: Vec<Changed>,
    /// Whether the protocol's cadence lets it send now.
    due: bool,
    /// When its frame began, on the screen's clock.
    at: Duration,
}

impl std::fmt::Debug for TileCutaway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TileCutaway")
            .field("planned", &self.planned)
            .field("density", &self.density)
            .field("route", &self.route)
            .field("origin", &self.origin)
            .field("pending", &self.pending.as_ref().map(|p| p.tiles.len()))
            .finish_non_exhaustive()
    }
}

/// What a [`TileCutaway`]'s image last showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    Floor(usize),
    Slide,
}

impl TileCutaway {
    /// `plan`'s tiles, transmitting into `out`.
    pub(crate) fn new(plan: crate::graphics::CutawayPlan, out: Sink) -> Self {
        let crate::graphics::CutawayPlan {
            fit,
            route,
            cell,
            window_cell,
            chosen: _,
        } = plan;
        Self {
            planned: cell,
            first_window_cell: window_cell,
            density: fit.density(),
            route,
            base: kitty::process_base(),
            fitted: None,
            seats: fit.logical(),
            tiles: Tiles::new(route.protocol(), cell, fit),
            image: RgbBuffer::filled(0, 0, Rgb { r: 0, g: 0, b: 0 }),
            image_behind: false,
            shown: None,
            origin: Position::ORIGIN,
            out,
            pending: None,
            in_grid: &crate::graphics::IN_GRID,
            pictures: 0,
            sent_at: None,
            last: FrameSend::default(),
            cores: pixtuoid_scene::par::cores(),
        }
    }

    /// Fit the office over `scene`'s cells in a `window`; `None` while its cell
    /// has no [`cutaway_fit`], when classic paints. Called on every frame, one
    /// refused as too small included, so a resize there and back re-sends.
    pub(crate) fn fit_to(&mut self, scene: Rect, window: Option<WindowSize>) -> Option<Fitted> {
        let cell = self.cell_under(window);
        let Some(fit) = cutaway_fit(cell, scene.as_size(), self.density) else {
            self.fitted = None;
            // The classic paints this frame: it transmits nothing.
            self.last = FrameSend {
                dirty: crate::jank::Painted::Classic,
                ..FrameSend::default()
            };
            return None;
        };
        let fitted = Fitted { scene, cell, fit };
        // Any change re-sends every tile: a resize clears the screen ratatui
        // redraws, a new cell cuts a new grid, and classic paints over the image.
        if self.fitted != Some(fitted) {
            self.tiles = Tiles::new(self.route.protocol(), cell, fit);
        }
        self.fitted = Some(fitted);
        Some(fitted)
    }

    /// `window`'s cell, kept as [`Self::first_window_cell`] if it is the first.
    pub(crate) fn saw_window(&mut self, window: Option<WindowSize>) -> Option<CellSize> {
        let read = window.and_then(CellSize::of_window);
        // VS Code's pty has no pixels before its first resize, which can come
        // after the probe
        // (<https://unpkg.com/node-pty@1.2.0-beta.19/src/unix/pty.cc>,
        // <https://github.com/microsoft/vscode/blob/1.151.1/src/vs/workbench/contrib/terminal/browser/terminalInstance.ts#L2095-L2151>).
        self.first_window_cell = self.first_window_cell.or(read);
        read
    }

    /// The plan's cell, as [`crate::graphics::probe`] reads it, until a font
    /// zoom moves the window's from [`Self::first_window_cell`].
    fn cell_under(&mut self, window: Option<WindowSize>) -> CellSize {
        let read = self.saw_window(window);
        match read {
            Some(cell)
                if read != self.first_window_cell
                    && !window.is_some_and(|w| self.only_resized(w)) =>
            {
                cell
            }
            _ => self.planned,
        }
    }

    /// Whether a `window` that divides into another cell still has the plan's,
    /// as Ghostty's may after a resize that adds no row
    /// ([`CellSize::of_window`]): it holds its cells at that size and not one more.
    fn only_resized(&self, window: WindowSize) -> bool {
        let (cells, px) = (window.columns_rows, window.pixels);
        let holds = |cell: u16, cells: u16, px: u16| {
            let [cell, cells, px] = [cell, cells, px].map(u32::from);
            (cell * cells..cell * (cells + 1)).contains(&px)
        };
        // After a zoom of a pixel it can hold them too, but a window of whole
        // cells then divides evenly.
        let evenly = px.width.is_multiple_of(cells.width) && px.height.is_multiple_of(cells.height);
        holds(self.planned.w, cells.width, px.width)
            && holds(self.planned.h, cells.height, px.height)
            // tmux's is always even
            // (<https://github.com/tmux/tmux/blob/3.8a/window.c#L610-L611>), which
            // says nothing.
            && (self.route.tmux() || !evenly)
    }

    /// The office it lays out over `scene` in a `window`, or, where its cell
    /// has no fit, the last office it fit.
    pub(crate) fn seat_office(&mut self, scene: Rect, window: Option<WindowSize>) -> Size {
        let cell = self.cell_under(window);
        if let Some(fit) = cutaway_fit(cell, scene.as_size(), self.density) {
            self.seats = fit.logical();
        }
        self.seats
    }

    /// What draws its frames, on the terminal `half_blocks` names: its
    /// protocol at the scale it last fit; `None` while classic paints.
    pub(crate) fn painter(
        &self,
        half_blocks: &crate::jank::Painter,
    ) -> Option<crate::jank::Painter> {
        let fitted = self.fitted?;
        Some(crate::jank::Painter {
            look: self.route.protocol().name(),
            scale: fitted.fit.scale().get(),
            tmux: self.route.tmux(),
            ..half_blocks.clone()
        })
    }

    /// The office's logical extent as last fitted; `None` while classic
    /// paints.
    pub(crate) fn office(&self) -> Option<Size> {
        self.fitted.map(|f| f.fit.logical())
    }

    /// Show `picture` as `fitted`, as the terminal's screen `admit`ted it:
    /// queue the tiles it changed once the protocol's cadence allows, at once
    /// for a changed flash phase; until then they stay owed. A held picture
    /// is not sent, so the terminal keeps the last. Its frame began `at` on
    /// the screen's clock.
    pub(crate) fn paint(
        &mut self,
        fitted: Fitted,
        picture: &Picture<'_>,
        admit: Admit,
        at: Duration,
    ) {
        let image = match picture {
            Picture::Floor(floor) => Shown::Floor(floor.floor),
            Picture::Slide(_) => Shown::Slide,
        };
        // A slide's composed image is new every frame.
        let fresh = image == Shown::Slide || self.shown != Some(image);
        self.shown = Some(image);
        let dirty = if fresh {
            Dirty::All
        } else {
            picture.dirty().clone()
        };
        if admit == Admit::Held {
            self.tiles.owe(&dirty);
            self.image_behind = true;
            self.pending = None;
            return;
        }
        if dirty != Dirty::Unchanged || self.image_behind {
            self.image.clone_from(picture.pixels());
            self.image_behind = false;
        }
        let changed = admit == Admit::Changed;
        self.queue(&dirty, fresh, changed, at, fitted.scene.as_position());
    }

    /// Queue the tiles of [`Self::image`] that differ from what was sent,
    /// among those `dirty` reaches, once the cadence allows: at once for a
    /// `new_phase`, so it shows as long as it lasts. `fresh` is reported as
    /// [`FrameSend::fresh`].
    fn queue(
        &mut self,
        dirty: &Dirty,
        fresh: bool,
        new_phase: bool,
        at: Duration,
        origin: Position,
    ) {
        self.origin = origin;
        let changed =
            tracing::trace_span!("tiles.diff").in_scope(|| self.tiles.changed(&self.image, dirty));
        self.last = FrameSend {
            dirty: dirty.into(),
            fresh,
            changed: changed.len(),
            ..FrameSend::default()
        };
        tracing::trace!(
            dirty = ?self.last.dirty,
            rects = match dirty {
                Dirty::Rects(r) => r.as_slice().len(),
                _ => 0,
            },
            rect_px = match dirty {
                Dirty::Rects(r) => r
                    .as_slice()
                    .iter()
                    .map(|b| u64::from(b.width) * u64::from(b.height))
                    .sum::<u64>(),
                _ => 0,
            },
            changed = changed.len(),
            "tiles.stage"
        );
        let due = new_phase
            || self.sent_at.is_none_or(|sent_at| {
                at.checked_sub(sent_at)
                    .is_none_or(|since| since >= self.route.protocol().cadence())
            });
        self.pending = Some(Pending {
            tiles: if due { changed } else { Vec::new() },
            due,
            at,
        });
    }

    /// Send kitty's tiles before ratatui's flush, so the placeholders it
    /// writes find their images there.
    pub(crate) fn before_flush(&mut self) -> std::io::Result<()> {
        if self.route.protocol() == ImageProtocol::Kitty {
            self.send()?;
        }
        Ok(())
    }

    /// Send SIXEL's or iTerm2's tiles after ratatui's flush, each carved
    /// around the text cells `carves` marks: only then are they known. A tile
    /// whose text moved is sent again, to give the cells text left back to
    /// the image: now, or once the cadence allows.
    pub(crate) fn after_flush(&mut self, carves: &[Carve]) -> std::io::Result<()> {
        if self.route.protocol() == ImageProtocol::Kitty {
            return Ok(());
        }
        if let Some(pending) = self.pending.as_mut().filter(|p| p.due) {
            pending.tiles = self.tiles.carved(&pending.tiles, carves);
        }
        self.send()?;
        self.tiles.owe_recarved(carves);
        Ok(())
    }

    /// Encode and write the queued tiles, to land with the frame, counting them
    /// as shown: a frame that fails to land ends the run.
    fn send(&mut self) -> std::io::Result<()> {
        let Some(Pending {
            tiles: send, at, ..
        }) = self.pending.take()
        else {
            return Ok(());
        };
        if send.is_empty() {
            return Ok(());
        }
        match self.route.protocol() {
            ImageProtocol::Kitty => {
                if let Some(last) = send
                    .iter()
                    .filter_map(|c| kitty::image_id(self.base, c.tile))
                    .max()
                {
                    kitty::on_screen(self.route.tmux(), last);
                }
            }
            ImageProtocol::Sixel | ImageProtocol::Iterm2 => {
                self.in_grid.store(true, Ordering::Relaxed);
                self.pictures += (send.iter())
                    .map(|c| c.tile.pieces(c.carve).len())
                    .sum::<usize>();
            }
        }
        let begun = Instant::now();
        let encoded =
            tracing::trace_span!("tiles.encode").in_scope(|| self.encoder().encode_all(&send));
        self.last.encode = begun.elapsed();
        let mut sent = Vec::with_capacity(send.len());
        for (c, bytes) in send.into_iter().zip(encoded) {
            if let Some(bytes) = bytes {
                tracing::trace_span!("tile.write").in_scope(|| self.out.write_all(&bytes))?;
                self.last.bytes += bytes.len() as u64;
                sent.push(c);
            }
        }
        self.out.flush()?;
        self.last.sent = sent.len();
        self.sent_at = Some(at);
        self.tiles.sent(&sent);
        if self.pictures >= PICTURES_BEFORE_WHOLE {
            self.pictures = 0;
            self.forget();
        }
        Ok(())
    }

    /// What encodes this frame's tiles, apart from the sink no thread shares.
    fn encoder(&self) -> Encoder<'_> {
        Encoder {
            tiles: &self.tiles,
            image: &self.image,
            route: self.route,
            base: self.base,
            origin: self.origin,
            cores: self.cores,
        }
    }

    /// A new frame, which has transmitted nothing until it paints.
    pub(crate) fn begin_frame(&mut self) {
        self.last = FrameSend::default();
    }

    /// Set `in_grid` where the unwind would read the process's own.
    #[cfg(test)]
    pub(crate) fn arming(mut self, in_grid: &'static AtomicBool) -> Self {
        self.in_grid = in_grid;
        self
    }

    /// Count `pictures` as sent.
    #[cfg(test)]
    pub(crate) fn having_sent(&mut self, pictures: usize) {
        self.pictures = pictures;
    }

    /// Split a frame's encode across `cores` whatever the machine has.
    #[cfg(test)]
    pub(crate) fn split_across(&mut self, cores: usize) {
        self.cores = cores;
    }

    /// The tile the grid sends in now, its image budget applied.
    #[cfg(test)]
    pub(crate) fn tile_shape(&self) -> crate::graphics::TileShape {
        self.tiles.shape()
    }

    /// Show every tile in `scene`'s cells of `buf`, before the frame's text
    /// is drawn: each cell [placed](place_image_cell) as kitty's placeholder,
    /// or for SIXEL and iTerm2 as the [`SENTINEL`].
    pub(crate) fn place(&self, buf: &mut Buffer, scene: Rect) {
        if self.route.protocol() == ImageProtocol::Kitty {
            for (at, placeholder) in self.placeholders() {
                place_image_cell(buf, scene, at, &placeholder);
            }
            return;
        }
        for tile in self.tiles.all() {
            for at in Rect::new(tile.col, tile.row, tile.cols, tile.rows).positions() {
                place_image_cell(buf, scene, at, &SENTINEL);
            }
        }
    }

    /// Per tile, the cells text took since [`Self::place`], every cell
    /// [carved](carve_image_cell). Kitty's text needs no room made, so it
    /// reports none.
    pub(crate) fn carve(&self, buf: &mut Buffer, scene: Rect) -> Vec<Carve> {
        if self.route.protocol() == ImageProtocol::Kitty {
            for (at, placeholder) in self.placeholders() {
                carve_image_cell(buf, scene, at, &placeholder);
            }
            return Vec::new();
        }
        self.tiles
            .all()
            .map(|tile| {
                let mut carve = 0;
                for at in Rect::new(tile.col, tile.row, tile.cols, tile.rows).positions() {
                    if carve_image_cell(buf, scene, at, &SENTINEL) {
                        carve |= tile.bit(at.x - tile.col, at.y - tile.row);
                    }
                }
                carve
            })
            .collect()
    }

    /// Every tile's kitty placeholders, each with the image cell it shows.
    fn placeholders(&self) -> impl Iterator<Item = (Position, Cell)> {
        self.tiles
            .all()
            .filter_map(|tile| kitty::placeholders(kitty::image_id(self.base, tile)?, tile))
            .flatten()
            .map(|p| {
                let mut cell = Cell::default();
                cell.set_symbol(&p.symbol).set_fg(p.fg);
                (Position { x: p.col, y: p.row }, cell)
            })
    }

    /// What the last frame's transmits did.
    pub(crate) fn last_send(&self) -> FrameSend {
        self.last
    }

    /// Owe every tile again, sending none this frame queued: the terminal may
    /// have dropped them.
    pub(crate) fn forget(&mut self) {
        self.pending = None;
        self.tiles.forget();
    }

    /// Leave the screen to the half-blocks: delete the images kitty holds,
    /// which their cells no longer name, owe every tile, and fit nothing
    /// until the next [`Self::fit_to`].
    pub(crate) fn stand_aside(&mut self) -> std::io::Result<()> {
        self.fitted = None;
        self.shown = None;
        self.forget();
        if self.route.protocol() == ImageProtocol::Kitty {
            let delete = kitty::delete_sent();
            if !delete.is_empty() {
                self.out.write_all(&delete)?;
                self.out.flush()?;
            }
        }
        Ok(())
    }
}

/// A thread's least share of a frame's tiles: below it, its spawn outweighs
/// their encode, which a frame after the TUI's sleep runs on cooled cores
/// ([`pixtuoid_scene::par`]).
pub(crate) const TILES_PER_THREAD: usize = 2;

/// The threads a frame of `tiles` splits across on `cores`: one a
/// [`TILES_PER_THREAD`] share, never more than the cores.
fn threads_for(tiles: usize, cores: usize) -> usize {
    cores.min(tiles / TILES_PER_THREAD).max(1)
}

/// A frame's tiles to escapes, each independent of the others.
#[derive(Clone, Copy)]
struct Encoder<'a> {
    tiles: &'a Tiles,
    image: &'a RgbBuffer,
    route: crate::graphics::Route,
    base: u32,
    origin: Position,
    cores: usize,
}

impl Encoder<'_> {
    /// Each of `send`'s escapes, in its order, split across as many threads
    /// as it has [`TILES_PER_THREAD`] shares, up to the cores.
    fn encode_all(self, send: &[Changed]) -> Vec<Option<Vec<u8>>> {
        pixtuoid_scene::par::map(send, threads_for(send.len(), self.cores), |&c| {
            self.encode(c)
        })
    }

    /// `c`'s tile in the protocol's escape, carved: one image a
    /// [piece](crate::graphics::tiles::Tile::pieces); `None` where it has none.
    fn encode(self, c: Changed) -> Option<Vec<u8>> {
        let _encode = tracing::trace_span!("tile.encode").entered();
        let cut =
            |tile| tracing::trace_span!("tile.cut").in_scope(|| self.tiles.image(self.image, tile));
        match self.route.protocol() {
            ImageProtocol::Kitty => kitty::image_id(self.base, c.tile).map(|id| {
                kitty::transmit(id, &cut(c.tile), self.route.tmux(), self.route.medium())
            }),
            ImageProtocol::Sixel => Some(
                c.tile
                    .pieces(c.carve)
                    .into_iter()
                    .flat_map(|piece| sixel::transmit(&cut(piece), self.origin))
                    .collect(),
            ),
            ImageProtocol::Iterm2 => c
                .tile
                .pieces(c.carve)
                .into_iter()
                .map(|piece| iterm2::transmit(&cut(piece), self.origin))
                .collect::<Result<Vec<_>, _>>()
                .map(|pieces| pieces.concat())
                .inspect_err(|e| tracing::warn!(error = %e, "iterm2 encode failed"))
                .ok(),
        }
    }
}

/// Show image cell `at` of `scene` in `buf` as `image`, the cell the image
/// puts there, before the frame's text is drawn.
pub(crate) fn place_image_cell(buf: &mut Buffer, scene: Rect, at: Position, image: &Cell) {
    if let Some(cell) = image_cell(buf, scene, at) {
        cell.clone_from(image);
    }
}

/// Whether the frame's text took image cell `at` since [`place_image_cell`]
/// put `image` there: text replaced its symbol, and the cell is handed back
/// to ratatui's diff. One whose symbol stayed is `image` again, whatever style
/// was drawn over it: a drop shadow's dim would rename the image a kitty
/// placeholder names in its foreground colour
/// (<https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders>).
pub(crate) fn carve_image_cell(buf: &mut Buffer, scene: Rect, at: Position, image: &Cell) -> bool {
    let Some(cell) = image_cell(buf, scene, at) else {
        return false;
    };
    if cell.symbol() == image.symbol() {
        cell.clone_from(image);
        return false;
    }
    cell.set_diff_option(CellDiffOption::None);
    true
}

/// Which cells of a frame's scene show the image once the frame's text is
/// drawn over it, and how dim its backdrop leaves the image: what
/// [`place_image_cell`] and [`carve_image_cell`] leave of every scene cell.
#[doc(hidden)]
#[derive(Debug, Clone)]
pub struct ImageCells {
    scene: Rect,
    /// Row by row from `scene`'s top-left, whether each cell shows the image.
    image: Vec<bool>,
    dim: pixtuoid_scene::look::Dim,
}

impl ImageCells {
    /// Every cell of `scene` in `buf` [placed](place_image_cell) as the
    /// [`SENTINEL`], before the frame's text is drawn.
    pub(crate) fn place(buf: &mut Buffer, scene: Rect) {
        for at in Self::cells(scene) {
            place_image_cell(buf, scene, at, &SENTINEL);
        }
    }

    /// What of [`Self::place`]'s cells stays image once the frame's text is
    /// drawn, each [carved](carve_image_cell), under a backdrop of `dim`.
    pub(crate) fn carve(buf: &mut Buffer, scene: Rect, dim: pixtuoid_scene::look::Dim) -> Self {
        let image = Self::cells(scene)
            .map(|at| !carve_image_cell(buf, scene, at, &SENTINEL))
            .collect();
        Self { scene, image, dim }
    }

    /// A frame with no image cell: one too small for the office.
    pub(crate) fn none() -> Self {
        Self {
            scene: Rect::default(),
            image: Vec::new(),
            dim: pixtuoid_scene::look::Dim::NONE,
        }
    }

    /// `scene`'s cells, row by row, from its top-left.
    fn cells(scene: Rect) -> ratatui::layout::Positions {
        Rect::new(0, 0, scene.width, scene.height).positions()
    }

    /// Whether frame cell `(col, row)` shows the image.
    pub fn shows(&self, col: u16, row: u16) -> bool {
        let at = Position { x: col, y: row };
        self.scene.contains(at)
            && self.image[usize::from(row - self.scene.y) * usize::from(self.scene.width)
                + usize::from(col - self.scene.x)]
    }

    /// How dim the frame's backdrop leaves the image.
    pub fn dim(&self) -> pixtuoid_scene::look::Dim {
        self.dim
    }
}

/// The cell of `buf` showing image cell `at`, inside `scene`.
fn image_cell(buf: &mut Buffer, scene: Rect, at: Position) -> Option<&mut Cell> {
    let at = Position {
        x: scene.x.saturating_add(at.x),
        y: scene.y.saturating_add(at.y),
    };
    scene.contains(at).then(|| buf.cell_mut(at)).flatten()
}

#[cfg(test)]
mod tests {
    use super::{TILES_PER_THREAD, threads_for};

    /// A frame of two shares splits across two cores, one share short of
    /// that stays on one thread, and one core never splits: a serial
    /// regression fails here, where an instruction count can't see it.
    #[test]
    fn a_frame_of_two_shares_splits_across_the_cores() {
        assert_eq!(threads_for(2 * TILES_PER_THREAD, 8), 2);
        assert_eq!(threads_for(2 * TILES_PER_THREAD - 1, 8), 1);
        assert_eq!(threads_for(100 * TILES_PER_THREAD, 8), 8);
        assert_eq!(threads_for(100 * TILES_PER_THREAD, 1), 1);
    }
}
