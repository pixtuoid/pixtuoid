//! How a floor is drawn: a [`Look`], the per-floor [`Raster`] that keeps each
//! look's state across frames, and [`render`], the one frame entry every
//! painter calls.

use std::collections::HashSet;
use std::sync::Arc;

use crate::pack::OfficeArt;
use crate::sprite::{Rgb, RgbBuffer};
use pixtuoid_core::state::DaemonState;

use crate::cutaway::canvas::{CanvasFrame, CutawayCanvas};
use crate::display::Hovers;
use crate::floor::{FloorInputs, OfficeStores, PerFloor, step_floor};
use crate::layout::{Bounds, SceneLayout, Viewport};
use crate::pixel_painter::{ClassicCaches, Drawn, PaintCtx, paint_frame, strike_lit};
use crate::render_scale::RenderScale;
use crate::theme::Theme;

/// Where a [`Rendered`] frame's pixels may differ from the frame before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dirty {
    /// Anywhere.
    All,
    /// Only inside these, in buffer pixels on whole layout cells.
    Rects(Rects),
    /// Nowhere: its pixels are the frame before's.
    Unchanged,
}

/// The rects a frame may differ inside: never none, which is
/// [`Dirty::Unchanged`], so a consumer that skips on it skips every unchanged
/// frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rects(Vec<Bounds>);

impl Rects {
    /// Each rect, in buffer pixels on whole layout cells.
    pub fn as_slice(&self) -> &[Bounds] {
        &self.0
    }
}

impl Dirty {
    /// Only inside `rects`: [`Self::Unchanged`] when there are none.
    pub fn within(rects: Vec<Bounds>) -> Self {
        if rects.is_empty() {
            Self::Unchanged
        } else {
            Self::Rects(Rects(rects))
        }
    }
}

/// How a floor is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// The office in its pack's base art, `scale` buffer pixels per layout
    /// unit.
    Classic {
        /// Buffer pixels per layout unit.
        scale: RenderScale,
        /// Who sets its world text.
        text: WorldText,
    },
    /// The cutaway, `scale` buffer pixels per layout unit.
    Cutaway {
        /// Buffer pixels per layout unit.
        scale: RenderScale,
        /// Who sets its world text.
        text: WorldText,
    },
}

impl Look {
    /// The terminal's classic: a buffer pixel a layout unit, two to a cell,
    /// its world text set by its host.
    #[doc(hidden)]
    pub const HALF_BLOCKS: Self = Self::Classic {
        scale: RenderScale::ONE,
        text: WorldText::HALF_BLOCKS,
    };

    /// It as a slide draws it, which no host sets text on: the text its host
    /// would set baked, but the half-blocks', whose slide shows none.
    pub(crate) fn on_slide(self) -> Self {
        match self {
            Self::Classic { scale, text } if text.left_to_host() && self != Self::HALF_BLOCKS => {
                Self::Classic {
                    scale,
                    text: WorldText::Baked,
                }
            }
            Self::Cutaway { scale, text } if text.left_to_host() => Self::Cutaway {
                scale,
                text: WorldText::Baked,
            },
            unchanged @ (Self::Classic { .. } | Self::Cutaway { .. }) => unchanged,
        }
    }

    /// Its [`LookKind`]: this look apart from any scale and text.
    pub const fn kind(self) -> LookKind {
        match self {
            Self::Classic { .. } => LookKind::Classic,
            Self::Cutaway { .. } => LookKind::Cutaway,
        }
    }
}

/// A look as a person picks it, apart from the scale and text a painter draws
/// it at: what a command line, a config and [`PixelFit::look`] name it by.
///
/// [`PixelFit::look`]: crate::render_scale::PixelFit::look
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray, strum::IntoStaticStr, enum_map::Enum,
)]
#[strum(serialize_all = "snake_case")]
pub enum LookKind {
    /// [`Look::Cutaway`], at any scale and text.
    Cutaway,
    /// [`Look::Classic`], at any scale and text.
    Classic,
}

impl LookKind {
    /// Every look, in its declaration's order.
    pub const ALL: &'static [Self] = <Self as strum::VariantArray>::VARIANTS;

    /// Its id: the value a command line and a config take.
    pub fn name(self) -> &'static str {
        self.into()
    }

    /// Its name as a picker shows it, as a theme's `display_name` is.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Cutaway => "Cutaway",
            Self::Classic => "Classic",
        }
    }
}

/// Who sets a look's world text: the badges, bubbles, wall board and floor
/// indicator. Not [`non_exhaustive`], since a match on it outside this crate
/// would then need a wildcard arm, which a new variant passes unnoticed.
///
/// [`non_exhaustive`]: https://doc.rust-lang.org/1.100.0/reference/attributes/type_system.html#the-non_exhaustive-attribute
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldText {
    /// The image, in the scene's pixel font.
    Baked,
    /// The host, in its own font over the image (`FloorPicture::text`), on
    /// this grid.
    #[doc(hidden)]
    Host(crate::display::cells::CellMap),
    /// No one: the frame shows none, a slide's included, nor what exists only
    /// to carry it, so the wall board's place shows the room behind it.
    Hidden,
}

// Exhaustive, so a new variant decides each.
impl WorldText {
    /// Whether the image carries it.
    pub(crate) const fn in_image(self) -> bool {
        match self {
            Self::Baked => true,
            Self::Host(_) | Self::Hidden => false,
        }
    }

    /// Whether its host sets it, from `FloorPicture::text`.
    pub(crate) const fn left_to_host(self) -> bool {
        match self {
            Self::Host(_) => true,
            Self::Baked | Self::Hidden => false,
        }
    }

    /// The grid it is written on: the pixel font is cut to the half-block's.
    pub(crate) const fn grid(self) -> crate::display::cells::CellMap {
        match self {
            Self::Host(map) => map,
            Self::Baked | Self::Hidden => crate::display::cells::CellMap::HALF_BLOCK,
        }
    }

    /// Whether a frame draws `kind` and its light: what exists only to carry
    /// world text hangs only where the frame shows some, in the image or by its
    /// host, so a frame with none shows the room as if it never hung there.
    pub(crate) const fn hangs(self, kind: crate::layout::FixtureKind) -> bool {
        match self {
            Self::Baked | Self::Host(_) => true,
            Self::Hidden => !kind.carries_only_world_text(),
        }
    }

    /// The host's, on the half-block's grid.
    #[doc(hidden)]
    pub const HALF_BLOCKS: Self = Self::Host(crate::display::cells::CellMap::HALF_BLOCK);
}

/// One floor's frame, beyond its stores. `S` is its world's scene, as
/// [`FloorInputs`] reads one.
#[derive(Debug)]
pub struct RenderInputs<'a, S = crate::floor::FloorScene> {
    /// The floor it shows.
    pub world: FloorInputs<'a, S>,
    /// The active color theme.
    pub theme: &'static Theme,
    /// The logical extent a painter draws the office on, and the insets its
    /// chrome covers; a look's scale maps it to buffer pixels.
    pub viewport: Viewport,
    /// The office's gateway chip on the wall board, which only the office
    /// knows: [`office_gateway`](crate::tally::office_gateway).
    pub gateway: Option<DaemonState>,
    /// The classic's walkable/approach/route debug layer (the walkable toggle).
    pub debug_walkable: bool,
    /// The brightness the host's modal leaves the frame.
    pub dim: Dim,
}

// By hand: a derive would bound `S: Copy`, and no scene is.
impl<S> Clone for RenderInputs<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for RenderInputs<'_, S> {}

impl<'a> RenderInputs<'a, pixtuoid_core::state::SceneState> {
    /// These inputs drawing `floor_scene`, a projection of their world's scene.
    #[must_use]
    pub(crate) fn on(self, floor_scene: &'a crate::floor::FloorScene) -> RenderInputs<'a> {
        RenderInputs {
            world: self.world.on(floor_scene),
            theme: self.theme,
            viewport: self.viewport,
            gateway: self.gateway,
            debug_walkable: self.debug_walkable,
            dim: self.dim,
        }
    }
}

/// A brightness multiplier, from black to unchanged, each pixel takes: a
/// host modal's backdrop over the office, an offline office's frame, a card's
/// drop shadow.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dim(f32);

impl Default for Dim {
    fn default() -> Self {
        Self::NONE
    }
}

impl Dim {
    /// Unchanged.
    pub const NONE: Self = Self(1.0);

    /// At `brightness` of its own, clamped to black..=unchanged; a NaN leaves
    /// it unchanged.
    pub fn from_brightness(brightness: f32) -> Self {
        if brightness.is_nan() {
            Self::NONE
        } else {
            Self(brightness.clamp(0.0, 1.0))
        }
    }

    /// The brightness it leaves.
    pub fn brightness(self) -> f32 {
        self.0
    }

    /// Darken every pixel of `buf` a frame may write: within its clip, where
    /// it has one.
    pub(crate) fn apply(self, buf: &mut RgbBuffer) {
        if self == Self::NONE {
            return;
        }
        for (_, _, row) in buf.writable_rows_mut() {
            for px in row {
                *px = self.of(*px);
            }
        }
    }

    /// `rgb` under this dim.
    pub fn of(self, rgb: Rgb) -> Rgb {
        let channel = |c: u8| (f32::from(c) * self.0) as u8;
        Rgb {
            r: channel(rgb.r),
            g: channel(rgb.g),
            b: channel(rgb.b),
        }
    }
}

/// One frame from [`render`].
#[derive(Debug)]
pub struct Rendered {
    /// Where it may differ from the last frame this raster showed.
    pub(crate) dirty: Dirty,
    /// What it answers a pointer with, the layout it was drawn on among it.
    pub(crate) hits: Hits,
    /// Waypoints with an occupant: the appliance audio cues' feed.
    pub(crate) occupied_waypoints: HashSet<usize>,
    /// What of the frame flashes.
    pub(crate) flash: crate::screen::FlashPhase,
}

impl Rendered {
    /// This frame's picture as `raster` drew it, a one-floor office's: for a
    /// painter driving [`render`] itself.
    pub fn picture<'a>(&'a self, raster: &'a Raster) -> Option<FloorPicture<'a>> {
        raster.floor_picture(0, &self.hits, self.flash, &self.dirty)
    }

    /// The layout the sim stepped on and the frame was drawn on.
    pub fn layout(&self) -> &Arc<SceneLayout> {
        self.hits.layout()
    }
}

/// The frame entry's `tracing` span names, for a profiler's subscriber.
#[doc(hidden)]
pub mod spans {
    /// Stepping the floor's model.
    pub const COMPOSE: &str = "frame.compose";
    /// Drawing the stepped floor in its look.
    pub const RASTERIZE: &str = "frame.rasterize";
}

/// What the last frame of a [`Raster`] was drawn under, for a painter's
/// jank report.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameNote {
    /// Why the cutaway painted it whole, when it did; `None` for the classic,
    /// whose whole repaints carry no reason.
    pub repaint: Option<crate::cutaway::canvas::Repaint>,
    /// The weather it shows: the slot's, the next slot's, and the next one's
    /// share of the clouds.
    pub weather: (crate::sky::Weather, crate::sky::Weather, f32),
    /// Whether a strike lit it.
    pub strike: bool,
}

/// The office's raster state, shared by every floor and both looks: the
/// cutaway's art, and the outside's clouds and last views.
#[derive(Debug, Default)]
pub struct OfficeRaster {
    pub(crate) cutaway: crate::cutaway::paint::CutawayCache,
    pub(crate) outside: crate::outside::OutsideCache,
    /// The pack and the theme every cache holds art of, by identity: the
    /// `Arc` keeps the pack's address its own while it is held.
    serving: Option<(Arc<OfficeArt>, &'static Theme)>,
}

impl OfficeRaster {
    /// Have the next frame draw every cloud mass the coming second needs,
    /// not a few a frame: the boot frame, which no frame before it drew
    /// ahead for.
    #[doc(hidden)]
    pub fn warm(&mut self) {
        self.outside.clouds.warm();
    }

    /// Drop the art of agents no longer in `scene`.
    pub(crate) fn evict_missing(&mut self, scene: &pixtuoid_core::SceneState) {
        self.cutaway.evict_missing(scene);
    }

    /// Draw `pack` in `theme` from now on: every cache holds one pack's art
    /// in one theme's colours, so a frame of another empties them first.
    fn serve(&mut self, pack: &Arc<OfficeArt>, theme: &'static Theme) {
        match &self.serving {
            Some((p, t)) if Arc::ptr_eq(p, pack) && std::ptr::eq(*t, theme) => {}
            Some(_) => {
                *self = Self {
                    serving: Some((Arc::clone(pack), theme)),
                    ..Self::default()
                }
            }
            // A warm before the first frame is for this one.
            None => self.serving = Some((Arc::clone(pack), theme)),
        }
    }
}

/// One floor's raster state, for every look it has been drawn in: each look's
/// is built the first time it draws and kept, so a look that switches back and
/// forth never rebuilds it.
#[derive(Debug)]
pub struct Raster {
    /// The pack this floor is stepped and drawn with.
    pack: Arc<OfficeArt>,
    classic: Option<Classic>,
    cutaway: Option<CutawayCanvas>,
    /// The look of the last frame drawn; the first frame in another repaints whole.
    shown: Option<Look>,
    note: Option<FrameNote>,
}

#[derive(Debug)]
struct Classic {
    buf: RgbBuffer,
    caches: ClassicCaches,
    /// The last frame's badges and bubbles.
    badges: Arc<[crate::display::Badge]>,
    bubbles: Vec<crate::display::TextRun>,
    /// What the last frame answers a pointer with.
    hovers: Arc<Hovers>,
    /// The last frame's wall board lines and floor indicator.
    signs: Vec<crate::display::TextRun>,
    /// The dim the last frame was drawn under.
    dim: Dim,
    /// The classic blown up, for every classic look but the half-blocks;
    /// `None` until one draws.
    scaled: Option<classic::Scaled>,
}

impl Classic {
    fn host_text(&self) -> crate::display::HostText<'_> {
        crate::display::HostText {
            badges: &self.badges,
            bubbles: &self.bubbles,
            signs: &self.signs,
            dim: self.dim,
        }
    }

    /// Keep what `drawn` drew besides its pixels.
    fn drew(&mut self, drawn: Drawn) {
        let Drawn {
            badges,
            bubbles,
            hovers,
        } = drawn;
        self.badges = badges.into();
        self.bubbles = bubbles;
        self.hovers = Arc::new(hovers);
    }
}

/// What a frame shows: one floor, or the two a floor slide composes.
#[derive(Debug, Clone)]
pub enum Picture<'a> {
    /// One floor, laid out.
    Floor(FloorPicture<'a>),
    /// A slide: no one layout, so nothing a pointer finds and no host text.
    Slide(SlidePicture<'a>),
}

/// One floor's frame.
#[derive(Debug, Clone)]
pub struct FloorPicture<'a> {
    /// Which floor of the office it shows.
    pub floor: usize,
    /// The frame.
    pub pixels: &'a RgbBuffer,
    /// Where it may differ from the last frame its session RENDERED; what a
    /// screen holds is its painter's to track.
    pub(crate) dirty: &'a Dirty,
    /// What of it flashes.
    pub flashes: crate::screen::Flashes,
    /// The world text its host sets over it; `None` where its look left none.
    #[doc(hidden)]
    pub text: Option<crate::display::HostText<'a>>,
    /// What it answers a pointer with.
    pub hits: &'a Hits,
}

/// A floor slide's frame: its two floors composed.
#[derive(Debug, Clone, Copy)]
pub struct SlidePicture<'a> {
    /// The two floors composed.
    pub(crate) pixels: &'a RgbBuffer,
    /// What of both flashes.
    pub(crate) flashes: crate::screen::Flashes,
}

impl<'a> Picture<'a> {
    /// Its pixels.
    pub fn pixels(&self) -> &'a RgbBuffer {
        match self {
            Self::Floor(floor) => floor.pixels,
            Self::Slide(slide) => slide.pixels,
        }
    }

    /// What of it flashes.
    pub fn flashes(&self) -> crate::screen::Flashes {
        match self {
            Self::Floor(floor) => floor.flashes,
            Self::Slide(slide) => slide.flashes,
        }
    }

    /// Where it may differ from the last frame its session rendered: a
    /// slide's anywhere.
    pub fn dirty(&self) -> &'a Dirty {
        match self {
            Self::Floor(floor) => floor.dirty,
            Self::Slide(_) => &Dirty::All,
        }
    }

    /// What it answers a pointer with; `None` for a slide.
    pub fn hits(&self) -> Option<&'a Hits> {
        match self {
            Self::Floor(floor) => Some(floor.hits),
            Self::Slide(_) => None,
        }
    }
}

/// What a floor's frame answers a pointer with, kept for as long as a screen
/// shows it.
#[derive(Debug, Clone)]
pub struct Hits {
    hovers: Arc<Hovers>,
    layout: Arc<SceneLayout>,
    /// The star the look drew; a host's text places its own.
    star: Option<crate::layout::Bounds>,
    /// The holiday the frame's office keeps.
    occasion: crate::holiday::Occasion,
    /// Each drawn agent's badge ([`Self::badge`]).
    pub(crate) badges: Arc<[crate::display::Badge]>,
    /// The grid the frame's look draws a plate on.
    pub(crate) pen: crate::display::pen::Pen,
}

impl Hits {
    pub(crate) fn new(
        hovers: Arc<Hovers>,
        layout: Arc<SceneLayout>,
        star: Option<crate::layout::Bounds>,
        occasion: crate::holiday::Occasion,
        (badges, pen): (Arc<[crate::display::Badge]>, crate::display::pen::Pen),
    ) -> Self {
        Self {
            hovers,
            layout,
            star,
            occasion,
            badges,
            pen,
        }
    }

    /// What the frame shows a pointer over `area`, in layout units, its
    /// board's star at `host_star` where its host set the text.
    pub fn at(
        &self,
        area: crate::layout::Bounds,
        host_star: Option<crate::layout::Bounds>,
    ) -> Option<crate::hit::SceneHit<'_>> {
        crate::hit::scene_hit(
            self.hovers.at(area),
            self.star.or(host_star),
            &self.layout,
            area,
            self.occasion,
        )
    }

    /// Each figure the frame drew and its box, in layout units, back to front:
    /// the boxes [`Self::at`] finds them in.
    pub fn figures(
        &self,
    ) -> impl Iterator<Item = (&crate::hit::HoverTarget, crate::layout::Bounds)> {
        self.hovers.listed().iter().map(|h| (&h.target, h.at))
    }

    /// The layout the frame was drawn on.
    pub fn layout(&self) -> &Arc<SceneLayout> {
        &self.layout
    }
}

impl Raster {
    /// A floor drawn with `pack`, in no look yet.
    pub(crate) fn new(pack: Arc<OfficeArt>) -> Self {
        Self {
            pack,
            classic: None,
            cutaway: None,
            shown: None,
            note: None,
        }
    }

    fn classic(&mut self) -> &mut Classic {
        self.classic.get_or_insert_with(|| Classic {
            buf: RgbBuffer::filled(0, 0, crate::sprite::Rgb { r: 0, g: 0, b: 0 }),
            caches: ClassicCaches::new(),
            badges: Arc::default(),
            bubbles: Vec::new(),
            hovers: Arc::default(),
            signs: Vec::new(),
            dim: Dim::NONE,
            scaled: None,
        })
    }

    /// The last frame, as floor `floor` of its office, answering a pointer
    /// with `hits`, flashing `flash`, `dirty` where it may differ from the
    /// one before it; `None` before the first.
    pub(crate) fn floor_picture<'a>(
        &'a self,
        floor: usize,
        hits: &'a Hits,
        flash: crate::screen::FlashPhase,
        dirty: &'a Dirty,
    ) -> Option<FloorPicture<'a>> {
        Some(FloorPicture {
            floor,
            pixels: self.pixels()?,
            dirty,
            flashes: crate::screen::Flashes::of_floor(flash),
            text: self.host_text(),
            hits,
        })
    }

    /// The world text the last frame left to its host, in either look;
    /// `None` before the first and for a look that left none.
    pub(crate) fn host_text(&self) -> Option<crate::display::HostText<'_>> {
        match self.shown? {
            Look::Classic { text, .. } if text.left_to_host() => {
                self.classic.as_ref().map(Classic::host_text)
            }
            Look::Classic { .. } => None,
            Look::Cutaway { .. } => self.cutaway.as_ref()?.host_text(),
        }
    }

    /// What the last frame drawn answers a pointer with, in either look;
    /// `None` before the first.
    pub(crate) fn hovers(&self) -> Option<&Arc<Hovers>> {
        match self.shown? {
            Look::Classic { .. } => self.classic.as_ref().map(|c| &c.hovers),
            Look::Cutaway { .. } => self.cutaway.as_ref()?.hovers(),
        }
    }

    /// Each agent's badge the last frame drew, and the grid its look draws a
    /// plate on ([`Hits::badge`]); `None` before the first.
    pub(crate) fn badges(
        &self,
    ) -> Option<(Arc<[crate::display::Badge]>, crate::display::pen::Pen)> {
        let (badges, scale) = match self.shown? {
            Look::Classic { scale, .. } => (&self.classic.as_ref()?.badges, scale),
            Look::Cutaway { scale, .. } => (self.cutaway.as_ref()?.badges()?, scale),
        };
        Some((
            Arc::clone(badges),
            crate::display::pen::Pen::for_pack(scale, &self.pack),
        ))
    }

    /// The cells of the star the last frame baked, where a pointer opens the
    /// repo; `None` before the first, when it drew none, or where its host
    /// sets it ([`Self::host_text`]), which then places it.
    pub(crate) fn star(&self) -> Option<crate::layout::Bounds> {
        match self.shown? {
            Look::Classic { text, .. } if text.in_image() => {
                self.classic.as_ref()?.scaled.as_ref()?.star
            }
            Look::Classic { .. } => None,
            Look::Cutaway { .. } => self.cutaway.as_ref()?.star(),
        }
    }

    /// Drop the classic's recolored sprites of agents no longer in `scene`.
    pub(crate) fn evict_missing(&mut self, scene: &pixtuoid_core::SceneState) {
        if let Some(classic) = &mut self.classic {
            classic.caches.sprites.evict_missing(scene);
        }
    }

    /// Paint the next cutaway frame whole.
    #[doc(hidden)]
    pub fn forget_shown(&mut self) {
        if let Some(cutaway) = &mut self.cutaway {
            cutaway.forget();
        }
    }

    /// The look of the last frame drawn, `None` before the first.
    pub fn shown(&self) -> Option<Look> {
        self.shown
    }

    /// What the last frame drawn was drawn under, `None` before the first.
    pub(crate) fn note(&self) -> Option<FrameNote> {
        self.note
    }

    pub(crate) fn pack(&self) -> &OfficeArt {
        &self.pack
    }

    /// The pixels of the last frame drawn, `None` before the first.
    pub fn pixels(&self) -> Option<&RgbBuffer> {
        match self.shown? {
            look @ Look::Classic { .. } => {
                let classic = self.classic.as_ref()?;
                if look == Look::HALF_BLOCKS {
                    Some(&classic.buf)
                } else {
                    classic.scaled.as_ref().map(|scaled| &scaled.buf)
                }
            }
            Look::Cutaway { .. } => self.cutaway.as_ref().map(CutawayCanvas::buf),
        }
    }
}

/// Step `floor` one frame and draw it in `look` on its raster: the one frame
/// entry every painter calls. `None` when `inputs.viewport` can't lay out.
pub fn render(
    floor: &mut PerFloor,
    mut office: OfficeStores<'_>,
    look: Look,
    inputs: RenderInputs<'_>,
) -> Option<Rendered> {
    let RenderInputs {
        world,
        theme,
        viewport,
        gateway,
        debug_walkable,
        dim,
    } = inputs;
    let size = viewport.size;
    office.raster.serve(&floor.raster.pack, theme);
    let stepped = tracing::trace_span!(spans::COMPOSE)
        .in_scope(|| step_floor(floor, office.reborrow(), world, viewport));
    let dim = crate::floor::frame_dim(dim, office.offline_dim);
    let PerFloor { ctx, raster } = floor;
    let pack = Arc::clone(&raster.pack);
    let Some(stepped) = stepped else {
        if let Look::Classic { scale, text } = look {
            let classic = raster.classic();
            classic
                .buf
                .resize_fill(size.w, size.h, theme.surface.bg_fallback);
            classic.drew(Drawn::default());
            classic.signs.clear();
            if look != Look::HALF_BLOCKS {
                let Classic { buf, scaled, .. } = classic;
                let empty = crate::display::HostText {
                    badges: &[],
                    bubbles: &[],
                    signs: &[],
                    dim: Dim::NONE,
                };
                scaled.get_or_insert_with(classic::Scaled::new).frame(
                    buf,
                    empty,
                    (scale, text),
                    &pack,
                    true,
                );
            }
            raster.shown = Some(look);
        }
        return None;
    };
    let was = raster.shown.replace(look);
    let switched =
        was.is_none_or(|was| std::mem::discriminant(&was) != std::mem::discriminant(&look));
    let _rasterize = tracing::trace_span!(spans::RASTERIZE).entered();
    let (Look::Classic { text, .. } | Look::Cutaway { text, .. }) = look;
    let [columns, _] = text.grid().cells_inside(stepped.layout.board());
    let board = crate::neon_sign::wall_board(
        world.scene,
        gateway,
        columns.len(),
        world.conditions.setting_off(),
        world.now,
    );
    let sky = crate::sky::Sky::at(
        world.conditions.motion.timing(world.now),
        world.conditions.weather,
    );
    raster.note = Some(FrameNote {
        repaint: None,
        weather: {
            let mix = sky.weather();
            let [from, to] = mix.ends();
            (from, to, mix.incoming(crate::sky::Element::Cloud))
        },
        strike: sky.strike().is_some(),
    });
    let (dirty, flash) = match look {
        Look::Classic { scale, text } => {
            let classic = raster.classic();
            classic
                .buf
                .resize_fill(size.w, size.h, theme.surface.bg_fallback);
            let mut paint = PaintCtx::classic(
                (world, &pack),
                &stepped.layout,
                theme,
                (&mut classic.caches, &mut office.raster.outside),
                &mut classic.buf,
                &ctx.walks,
                (debug_walkable, text),
            );
            let flash = paint.flash(&stepped.frame);
            let drawn = paint_frame(&mut paint, &stepped.frame);
            classic.drew(drawn);
            classic.dim = dim;
            let sign = crate::floor::neon_look(stepped.frame.neon, theme).interior;
            classic.signs = crate::display::TextRun::signs(
                &board,
                (&stepped.layout, text.grid()),
                (stepped.frame.floor_place, strike_lit(sign, &sky)),
                theme,
            );
            if look == Look::HALF_BLOCKS {
                dim.apply(&mut classic.buf);
                (Dirty::All, flash)
            } else {
                let Classic {
                    buf,
                    badges,
                    bubbles,
                    signs,
                    dim,
                    scaled,
                    ..
                } = classic;
                let host_text = crate::display::HostText {
                    badges,
                    bubbles,
                    signs,
                    dim: *dim,
                };
                let dirty = scaled.get_or_insert_with(classic::Scaled::new).frame(
                    buf,
                    host_text,
                    (scale, text),
                    &pack,
                    was != Some(look),
                );
                (dirty, flash)
            }
        }
        Look::Cutaway { scale, text } => {
            let canvas = raster
                .cutaway
                .get_or_insert_with(|| CutawayCanvas::new(Arc::clone(&pack)));
            let CanvasFrame {
                dirty,
                flash,
                repaint,
            } = canvas.frame(
                &stepped,
                theme,
                scale,
                crate::display::Showing {
                    conditions: world.conditions,
                    now: world.now,
                    board: &board,
                    dim,
                    text,
                },
                (&mut office.raster.cutaway, &mut office.raster.outside),
            );
            if let Some(note) = &mut raster.note {
                note.repaint = repaint.or(switched.then(|| crate::cutaway::canvas::Repaint {
                    first: true,
                    ..Default::default()
                }));
            }
            (if switched { Dirty::All } else { dirty }, flash)
        }
    };
    Some(Rendered {
        dirty,
        hits: Hits::new(
            Arc::clone(raster.hovers()?),
            stepped.layout,
            raster.star(),
            stepped.frame.occasion,
            raster.badges()?,
        ),
        occupied_waypoints: stepped.frame.occupied_waypoints,
        flash,
    })
}

mod classic;
#[cfg(test)]
mod tests;
