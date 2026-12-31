//! Pure window/monitor geometry for the floating desktop window — the pieces of
//! `window.rs`'s `winit` handler that don't need a live `ActiveEventLoop` /
//! cursor, so they can be unit-tested.

use pixtuoid_core::state::MAX_FLOORS;
use pixtuoid_scene::cutaway::chrome_cell;
use pixtuoid_scene::layout::Size;
use pixtuoid_scene::render_scale::PixelFit;
use pixtuoid_scene::sprite::format::Density;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition, PhysicalSize, Position};

/// The unit the window's position is saved, checked and restored in: the
/// one the platform places windows by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesktopUnit {
    /// macOS's points: winit-0.30.13 scales a window's position by its screen's
    /// factor (`macos/window_delegate.rs:923-926`), a new window's by the main
    /// screen's (`:509-523`) and a monitor's by its own (`macos/monitor.rs:234-249`).
    Points,
    /// The one physical-pixel desktop, which winit-0.30.13 sets unscaled
    /// (`windows/dpi.rs:20-26`, `windows/window.rs:186-188`, `x11/window.rs:199-200`).
    Pixels,
}

/// The desktop unit of the platform this builds for.
pub(crate) const DESKTOP_UNIT: DesktopUnit = if cfg!(target_os = "macos") {
    DesktopUnit::Points
} else {
    DesktopUnit::Pixels
};

/// A window's position in a [`DesktopUnit`], the one it is saved, checked
/// and restored in: its own type, so a position in another unit can't pass
/// for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DesktopSpot {
    pub(crate) x: i32,
    pub(crate) y: i32,
}

/// A connected monitor, as winit reports it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Monitor {
    pub(crate) position: PhysicalPosition<i32>,
    pub(crate) size: PhysicalSize<u32>,
    pub(crate) scale: f64,
}

impl DesktopUnit {
    /// `p`, reported scaled by `scale`, in this unit.
    pub(crate) fn spot(self, p: PhysicalPosition<i32>, scale: f64) -> DesktopSpot {
        let (x, y) = match self {
            Self::Points => p.to_logical::<i32>(scale).into(),
            Self::Pixels => p.into(),
        };
        DesktopSpot { x, y }
    }

    /// `size`, reported scaled by `scale`, in this unit.
    fn extent(self, size: PhysicalSize<u32>, scale: f64) -> (u32, u32) {
        match self {
            Self::Points => size.to_logical::<u32>(scale).into(),
            Self::Pixels => size.into(),
        }
    }

    /// Where winit opens a window saved at `spot`: tagged in this unit, so
    /// no screen's factor converts it.
    pub(crate) fn place(self, DesktopSpot { x, y }: DesktopSpot) -> Position {
        match self {
            Self::Points => LogicalPosition::new(x, y).into(),
            Self::Pixels => PhysicalPosition::new(x, y).into(),
        }
    }

    /// Whether a `size` window saved at `spot` overlaps any of `monitors`,
    /// at the size it opens at on each.
    ///
    /// Guards against restoring onto a now-disconnected monitor: frameless +
    /// always-on-top + no taskbar means a fully off-screen window can never be dragged
    /// back. An edge-touching window with a zero-area intersection does NOT count, and an EMPTY
    /// monitor iterator returns `true` so we honor the saved position rather than
    /// second-guessing the OS.
    pub(crate) fn on_a_monitor(
        self,
        spot: DesktopSpot,
        size: LogicalSize<u32>,
        monitors: impl IntoIterator<Item = Monitor>,
    ) -> bool {
        let (win_l, win_t) = (i64::from(spot.x), i64::from(spot.y));
        let mut any_monitor = false;
        for m in monitors {
            any_monitor = true;
            let DesktopSpot { x: mx, y: my } = self.spot(m.position, m.scale);
            let (mw, mh) = self.extent(m.size, m.scale);
            let (ww, wh) = self.extent(size.to_physical(m.scale), m.scale);
            let (win_r, win_b) = (win_l + i64::from(ww), win_t + i64::from(wh));
            let (mon_l, mon_t) = (i64::from(mx), i64::from(my));
            let (mon_r, mon_b) = (mon_l + i64::from(mw), mon_t + i64::from(mh));
            if win_l < mon_r && win_r > mon_l && win_t < mon_b && win_b > mon_t {
                return true;
            }
        }
        !any_monitor
    }
}

/// Is the cursor `(cx, cy)` within `corner_px` of the bottom-right corner of a `(w, h)`
/// window? A left-press there resizes the frameless window (SouthEast); elsewhere it drags.
pub(crate) fn near_resize_corner(cursor: (f64, f64), size: (u32, u32), corner_px: f64) -> bool {
    let (cx, cy) = cursor;
    let (w, h) = size;
    cx >= f64::from(w) - corner_px && cy >= f64::from(h) - corner_px
}

/// A window's size and its screen's scale factor, read together: physical px
/// alone don't say how large anything in the window looks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaledWindow {
    pub physical: PhysicalSize<u32>,
    /// Physical px per logical one.
    pub(crate) scale_factor: f64,
}

impl ScaledWindow {
    pub fn on_screen(logical: LogicalSize<u32>, scale_factor: f64) -> Self {
        Self {
            physical: logical.to_physical(scale_factor),
            scale_factor,
        }
    }
}

/// `window`'s natural physical px per office unit, held to one size in logical
/// px on every screen.
fn natural_scale(window: ScaledWindow, density: Density) -> f64 {
    // Few enough units tall that the art stays chunky.
    const OFFICE_TARGET_H: f64 = 180.0;
    let by_height = f64::from(window.physical.height) / OFFICE_TARGET_H;
    // What the density takes on a 1x screen, where the text is legible.
    let legible = f64::from(density.get()) * window.scale_factor;
    by_height.max(legible)
}

/// How far the window is zoomed from its automatic scale, in steps of the
/// pack's density: the `[floating]` `zoom` the window's keys move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Zoom(i8);

/// What a zoom key asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ZoomKey {
    In,
    Out,
    Reset,
}

impl Zoom {
    pub fn new(steps: i8) -> Self {
        Self(steps)
    }

    pub(crate) fn steps(self) -> i8 {
        self.0
    }

    /// The zoom `key` leaves `window` at: one step from the zoom in effect, so
    /// a step back from past the largest that lays out always shows.
    #[must_use]
    pub(crate) fn stepped(self, key: ZoomKey, window: ScaledWindow, density: Density) -> Self {
        let step = match key {
            ZoomKey::In => 1,
            ZoomKey::Out => -1,
            ZoomKey::Reset => return Self::default(),
        };
        Self(self.in_effect(window, density).0.saturating_add(step)).in_effect(window, density)
    }

    /// The zoom `window` shows for this one: [`zoom_scale`]'s clamps read back
    /// as steps.
    fn in_effect(self, window: ScaledWindow, density: Density) -> Self {
        let d = i32::from(density.get());
        let moved =
            i32::from(zoom_scale(window, density, self)) - i32::from(auto_scale(window, density));
        Self(i8::try_from(moved / d).expect("a zoom reads back within its own i8 steps"))
    }
}

/// `size`'s two axes in the layout's pixels, a too-wide one held at the most
/// it counts.
fn px_size(size: PhysicalSize<u32>) -> Size {
    let px = |p: u32| u16::try_from(p).unwrap_or(u16::MAX);
    Size {
        w: px(size.width),
        h: px(size.height),
    }
}

/// The office at `scale` real px per unit over a `px` window, above its
/// `footer_band`.
fn fit_at(scale: u16, density: Density, px: Size) -> PixelFit {
    let fit = PixelFit::at_least_density(scale, density, px);
    // The band's cell is the fit's, and `over` keeps the fit's scale, so the
    // band measured here is the band painted.
    fit.over(Size {
        w: px.w,
        h: px.h.saturating_sub(footer_band(fit)),
    })
}

/// Whether the office at `scale` over a `size` window lays out.
fn lays_out(scale: u16, density: Density, size: PhysicalSize<u32>) -> bool {
    let min = pixtuoid_scene::layout::min_layout_size();
    let office = fit_at(scale, density, px_size(size)).logical();
    office.w >= min.w && office.h >= min.h
}

/// The scale `window` takes with no zoom: the multiple of the pack's `density`
/// nearest its [`natural_scale`], or the largest under that whose office lays
/// out, if any does.
fn auto_scale(window: ScaledWindow, density: Density) -> u16 {
    let size = window.physical;
    let natural =
        PixelFit::at_least_density(natural_scale(window, density), density, px_size(size))
            .scale()
            .get();
    let d = density.get();
    // The natural scale never reads the width, and the snap can go up, so a
    // narrow or a small window's may lay out no office.
    std::iter::successors(Some(natural), |&s| s.checked_sub(d).filter(|&s| s >= d))
        .find(|&s| lays_out(s, density, size))
        .unwrap_or(natural)
}

/// The scale `zoom` draws `window` at: the automatic scale moved that
/// many density steps, never below the density, and never so far in that the
/// office stops laying out, unless the automatic scale already doesn't.
fn zoom_scale(window: ScaledWindow, density: Density, zoom: Zoom) -> u16 {
    let d = density.get();
    let auto = auto_scale(window, density);
    let want = (i32::from(auto) + i32::from(zoom.0) * i32::from(d)).max(i32::from(d));
    let want = u16::try_from(want).unwrap_or(u16::MAX);
    if want <= auto {
        return want;
    }
    std::iter::successors(Some(want), |&s| s.checked_sub(d).filter(|&s| s > auto))
        .find(|&s| lays_out(s, density, window.physical))
        .unwrap_or(auto)
}

/// How `window` draws its office at `zoom`: the cutaway at the
/// pack's `density`, at [`Zoom`]'s scale, over the window above its
/// `footer_band`. The ONE place this geometry lives, so the desk capacity
/// derived from it can't drift from the office drawn.
///
/// Takes a [`ScaledWindow`] rather than two bare `u32`s so the UNIT is carried by
/// the type: the `[floating]` config size is LOGICAL, and handing it here is a compile
/// error instead of a silent HiDPI mis-seed (#803).
pub fn window_geometry(window: ScaledWindow, density: Density, zoom: Zoom) -> PixelFit {
    fit_at(
        zoom_scale(window, density, zoom),
        density,
        px_size(window.physical),
    )
}

/// The footer's own row at the window's foot, in physical px: one screen
/// cell of `fit`'s chrome and a margin over and under it, as the terminal
/// gives its footer a row of its own.
pub(crate) fn footer_band(fit: PixelFit) -> u16 {
    chrome_cell(fit).h + 2 * FOOTER_MARGIN_PX
}

/// The smallest window, in logical px, whose office lays out on every screen of
/// `scale_factors`: [`min_layout_size`](pixtuoid_scene::layout::min_layout_size)
/// at the pack's `density`, which [`window_geometry`] never draws below, and its
/// `footer_band`, at the smallest of those factors, or at 1x where none is under it.
pub(crate) fn min_window(
    density: Density,
    scale_factors: impl IntoIterator<Item = f64>,
) -> LogicalSize<u32> {
    let coarsest = scale_factors.into_iter().fold(1.0, f64::min);
    let min = pixtuoid_scene::layout::min_layout_size();
    let px = |units: u16| units.saturating_mul(density.get());
    let office = Size {
        w: px(min.w),
        h: px(min.h),
    };
    let band = footer_band(PixelFit::at_least_density(density.get(), density, office));
    let logical = |physical: u32| (f64::from(physical) / coarsest).ceil() as u32;
    LogicalSize::new(
        logical(u32::from(office.w)),
        logical(u32::from(office.h) + u32::from(band)),
    )
}

/// Per-floor desk capacities for an office buffer of `buf_w`×`buf_h`. THE one
/// derivation: the boot seed and every redraw's `sync_floor_caps` both call it, so
/// their agreement is structural rather than two loops that happen to agree.
pub fn floor_caps_for_buffer(buf_w: u16, buf_h: u16) -> [usize; MAX_FLOORS] {
    std::array::from_fn(|i| {
        pixtuoid_scene::floor::floor_capacity(
            pixtuoid_scene::layout::Viewport::full(buf_w, buf_h),
            pixtuoid_scene::floor::floor_seed(i),
        )
    })
}

/// Per-floor boot desk-capacities for the FLOATING window, from the REAL
/// window. Do NOT reuse the TUI's `runtime::boot_capacities_for` — it
/// subtracts a footer row AND ignores the window upscale, so it OVER-seeds: in the
/// sub-frame boot race before the first redraw, a `SessionStart` could take a desk
/// the smaller real layout lacks.
///
/// There is deliberately NO `cap == 0 → FALLBACK_DESKS` clause: `sync_floor_caps`
/// publishes the honest 0 for a window too small to lay out, and a fallback points the
/// WRONG way, seating `FALLBACK_DESKS` agents at desks that do not exist.
pub(crate) fn boot_capacities_for_window(
    window: ScaledWindow,
    density: Density,
    zoom: Zoom,
) -> [usize; MAX_FLOORS] {
    let office = window_geometry(window, density, zoom).logical();
    floor_caps_for_buffer(office.w, office.h)
}

/// Publish [`floor_caps_for_buffer`]'s answer as the reducer's per-floor capacities,
/// keeping the reducer's desks in lockstep with the office actually rendered at
/// `buf_w`×`buf_h`. Returns whether it recomputed — `false` means `last` already held
/// this buffer size and the publish was skipped.
///
/// The resize DETECTION rides along with the publish because `floor_capacity` runs a
/// full layout compute per floor, so this must not run per frame. Both live here rather
/// than at the `window::redraw` call site because `window.rs` is excluded from BOTH
/// codecov and cargo-mutants, so a guard there is measured by nothing.
pub(crate) fn sync_floor_caps(
    last: &mut Option<(u16, u16)>,
    floor_caps: &tokio::sync::watch::Sender<[usize; MAX_FLOORS]>,
    buf_w: u16,
    buf_h: u16,
) -> bool {
    if *last == Some((buf_w, buf_h)) {
        return false;
    }
    *last = Some((buf_w, buf_h));
    crate::runtime::pipeline::publish_floor_caps(floor_caps, floor_caps_for_buffer(buf_w, buf_h));
    true
}

/// Breathing room around the footer's text in its band — the band's height,
/// its paint and the [`footer_budget`](super::overlays::footer_budget) column math all read it, so they can't
/// drift.
pub(super) const FOOTER_MARGIN_PX: u16 = 6;

#[cfg(test)]
mod tests {
    use super::super::fixtures::{density, window_1x};
    use super::super::offscreen::unit_in;
    use super::*;

    /// A 1x monitor at `(x, y)`, `w`×`h`.
    fn at_1x(x: i32, y: i32, w: u32, h: u32) -> Monitor {
        Monitor {
            position: PhysicalPosition::new(x, y),
            size: PhysicalSize::new(w, h),
            scale: 1.0,
        }
    }

    const HD: (i32, i32, u32, u32) = (0, 0, 1920, 1080);

    /// Whether a `w`×`h` window at `(x, y)` shows on 1x `monitors`.
    fn on_1x_monitors(
        (x, y, w, h): (i32, i32, u32, u32),
        monitors: impl IntoIterator<Item = (i32, i32, u32, u32)>,
    ) -> bool {
        let monitors = monitors.into_iter().map(|(x, y, w, h)| at_1x(x, y, w, h));
        DesktopUnit::Pixels.on_a_monitor(DesktopSpot { x, y }, LogicalSize::new(w, h), monitors)
    }

    #[test]
    fn overlapping_window_is_visible() {
        assert!(on_1x_monitors((100, 100, 800, 600), [HD]));
    }

    #[test]
    fn fully_offscreen_after_a_monitor_disconnect_is_not_visible() {
        assert!(!on_1x_monitors((3000, 0, 800, 600), [HD]));
    }

    #[test]
    fn partial_overlap_counts_as_visible() {
        assert!(on_1x_monitors((1800, 100, 400, 300), [HD]));
    }

    #[test]
    fn edge_touching_is_not_overlap() {
        assert!(!on_1x_monitors((1920, 0, 100, 100), [HD]));
    }

    #[test]
    fn lands_on_a_negative_origin_second_monitor() {
        assert!(on_1x_monitors(
            (-1500, 100, 400, 300),
            [HD, (-1920, 0, 1920, 1080)],
        ));
    }

    #[test]
    fn empty_monitor_list_honors_the_saved_position() {
        assert!(on_1x_monitors((100, 100, 800, 600), []));
    }

    /// A macOS screen: its rect in points, and its scale.
    type Screen = ((i32, i32, u32, u32), f64);

    /// Screen pairs, main first: a 1x main screen beside a 2x one, and the
    /// other way round.
    const MIXED_SCALES: [[Screen; 2]; 2] = [
        [((0, 0, 1920, 1080), 1.0), ((1920, 0, 1728, 1117), 2.0)],
        [((0, 0, 1728, 1117), 2.0), ((1728, 0, 1920, 1080), 1.0)],
    ];

    /// `screens` as winit reports them, each at its own scale.
    fn reported(screens: [Screen; 2]) -> [Monitor; 2] {
        screens.map(|((x, y, w, h), scale)| Monitor {
            position: LogicalPosition::new(x, y).to_physical(scale),
            size: LogicalSize::new(w, h).to_physical(scale),
            scale,
        })
    }

    /// A spot saved on either of two screens of different scales passes the
    /// check and reopens exactly there, whichever screen's factor winit
    /// converts the restored position by: macOS's points over
    /// [`MIXED_SCALES`], and one physical desktop.
    #[test]
    fn a_saved_spot_round_trips_across_monitor_scales() {
        let size = LogicalSize::new(480, 320);
        for screens in MIXED_SCALES {
            let [main, other] = screens;
            let monitors = reported(screens);
            for ((x, y, _, _), scale) in screens {
                let at = LogicalPosition::new(x + 100, y + 100);
                // `outer_position` scales by the window's own screen's factor.
                let spot = DesktopUnit::Points.spot(at.to_physical(scale), scale);
                assert!(
                    DesktopUnit::Points.on_a_monitor(spot, size, monitors),
                    "{spot:?}"
                );
                let placed = DesktopUnit::Points.place(spot);
                for by in [main.1, other.1] {
                    assert_eq!(placed.to_logical::<i32>(by), at, "converted by {by}");
                }
            }
        }
        let monitors = [
            Monitor {
                scale: 2.0,
                ..at_1x(0, 0, 3840, 2160)
            },
            at_1x(3840, 0, 1920, 1080),
        ];
        for m in monitors {
            let at = PhysicalPosition::new(m.position.x + 100, m.position.y + 100);
            let spot = DesktopUnit::Pixels.spot(at, m.scale);
            assert!(
                DesktopUnit::Pixels.on_a_monitor(spot, size, monitors),
                "{spot:?}"
            );
            let placed = DesktopUnit::Pixels.place(spot);
            for by in monitors.map(|m| m.scale) {
                assert_eq!(placed.to_physical::<i32>(by), at, "converted by {by}");
            }
        }
    }

    /// Under points a 2x screen's edge refuses a spot as a 1x one's does: a
    /// window with one point on the screen shows, one touching its bottom
    /// edge does not, nor one a window's height below it.
    #[test]
    fn a_spot_past_a_mixed_scale_screens_edge_is_refused() {
        let size = LogicalSize::new(480, 320);
        for screens in MIXED_SCALES {
            let ((x, y, _, h), _) = screens
                .into_iter()
                .find(|&(_, scale)| scale > 1.0)
                .expect("a 2x screen");
            let bottom = y + h as i32;
            let shows = |dy: i32| {
                let spot = DesktopSpot {
                    x: x + 100,
                    y: bottom + dy,
                };
                DesktopUnit::Points.on_a_monitor(spot, size, reported(screens))
            };
            assert!(shows(-1), "one point on the 2x screen");
            assert!(!shows(0), "touching its edge");
            assert!(!shows(size.height as i32), "a window past its edge");
        }
    }

    #[test]
    fn near_resize_corner_only_in_the_bottom_right() {
        let size = (800, 600);
        assert!(near_resize_corner((795.0, 595.0), size, 18.0));
        assert!(!near_resize_corner((400.0, 300.0), size, 18.0));
        assert!(!near_resize_corner((795.0, 100.0), size, 18.0));
        assert!(!near_resize_corner((100.0, 595.0), size, 18.0));
    }

    #[test]
    fn the_natural_scale_is_the_heights_or_the_densitys() {
        let d = density();
        let natural =
            |h, factor| natural_scale(ScaledWindow::on_screen(LogicalSize::new(1, h), factor), d);
        assert_eq!(natural(1440, 1.0), 8.0);
        assert_eq!(natural(1440, 2.0), 16.0);
        for h in [0, 180, 360] {
            assert_eq!(natural(h, 1.0), f64::from(d.get()), "{h}");
            assert_eq!(natural(h, 2.0), f64::from(2 * d.get()), "{h}");
        }
    }

    /// The footer's band holds no office: the fit stops above it, a pointer
    /// in it finds no unit, and the capacity is the office's.
    #[test]
    fn the_footer_band_is_below_the_office_not_over_it() {
        for (w, h) in [(480u32, 320u32), (960, 640), (1280, 720)] {
            let at = window_geometry(window_1x(w, h), density(), Zoom::default());
            let band = u32::from(footer_band(at));
            let office_px = u32::from(at.logical().h) * u32::from(at.scale().get());
            assert!(office_px <= h - band, "{w}x{h}: office reaches the band");
            let in_band = (f64::from(w) / 2.0, f64::from(h - band / 2));
            assert_eq!(unit_in(in_band, at), None, "{w}x{h}: the band hits a unit");
            let above = (f64::from(w) / 2.0, f64::from(office_px - 1));
            assert!(
                unit_in(above, at).is_some(),
                "{w}x{h}: the office's last row"
            );
            let office = at.logical();
            assert_eq!(
                boot_capacities_for_window(window_1x(w, h), density(), Zoom::default()),
                floor_caps_for_buffer(office.w, office.h),
            );
        }
    }

    /// A saved size below the pack's minimum opens, and is placed, at the
    /// minimum: an office that seats every floor.
    #[test]
    fn a_saved_size_below_the_minimum_opens_where_every_floor_seats() {
        let min = min_window(density(), [1.0]);
        let cfg: crate::config::AppConfig =
            toml::from_str("[floating]\nwidth = 1\nheight = 1\n").expect("parses");
        let f = crate::config::resolve_floating(&cfg).at_least(min.width, min.height);
        assert_eq!((f.width, f.height), (min.width, min.height));
        let caps =
            boot_capacities_for_window(window_1x(f.width, f.height), density(), Zoom::default());
        assert!(caps.iter().all(|&c| c > 0), "{caps:?}");
    }

    fn scale_factors() -> impl Iterator<Item = f64> {
        // Every percent: at the default size, a scale rounded before its snap
        // breaks the √2 bound only from 1.38x to 1.41x.
        (100..=500).map(|percent| f64::from(percent) / 100.0)
    }

    const DEFAULT_SIZE: LogicalSize<u32> = LogicalSize::new(
        crate::config::FLOATING_DEFAULT_W,
        crate::config::FLOATING_DEFAULT_H,
    );

    fn default_window(factor: f64) -> ScaledWindow {
        ScaledWindow::on_screen(DEFAULT_SIZE, factor)
    }

    #[test]
    fn the_smallest_window_seats_every_floor_at_any_scale_factor() {
        // X11's `Xft.dpi: 72` gives 0.75 (winit-0.30.13 `x11/util/randr.rs:146`).
        let under_1x = (50..100).map(|percent| f64::from(percent) / 100.0);
        for factor in under_1x.chain(scale_factors()) {
            let window = ScaledWindow::on_screen(min_window(density(), [factor]), factor);
            let caps = boot_capacities_for_window(window, density(), Zoom::default());
            assert!(caps.iter().all(|&c| c > 0), "{factor}x: {caps:?}");
        }
    }

    #[test]
    fn boot_capacities_for_window_match_the_first_redraw_geometry_not_the_tui_overseed() {
        let (w, h) = (1280u32, 720u32);
        let office = window_geometry(window_1x(w, h), density(), Zoom::default()).logical();
        let boot = boot_capacities_for_window(window_1x(w, h), density(), Zoom::default());
        for (i, &got) in boot.iter().enumerate() {
            let want = pixtuoid_scene::floor::floor_capacity(
                pixtuoid_scene::layout::Viewport::from(office),
                pixtuoid_scene::floor::floor_seed(i),
            );
            assert_eq!(
                got, want,
                "floor {i} boot cap must match the rendered geometry"
            );
        }
        let overseed = crate::runtime::boot_capacities_for(
            crate::graphics::Plan::Classic {
                reason: crate::graphics::ClassicReason::NoAnswer,
            },
            ratatui::layout::Size::new(w as u16, (h / 2) as u16),
        );
        assert!(
            overseed[0] >= boot[0],
            "TUI helper over-seeds ({} vs {})",
            overseed[0],
            boot[0]
        );
    }

    /// The default window on each screen, through winit's own logical-to-physical
    /// conversion: the test above feeds the SAME numbers to both sides, so it can
    /// never see a UNITS mismatch (#803).
    #[test]
    fn the_boot_seed_tracks_the_physical_window_not_the_logical_config() {
        // MEASURED, the office above its footer band.
        let measured = [
            (1.00, 4, (180, 118), 20),
            (1.25, 4, (225, 149), 30),
            (1.50, 8, (135, 88), 9),
            (1.75, 8, (157, 103), 12),
            (2.00, 8, (180, 119), 20),
            (3.00, 12, (180, 120), 20),
        ];
        for (factor, scale, office, floor0) in measured {
            let window = default_window(factor);
            let at = window_geometry(window, density(), Zoom::default());
            assert_eq!(at.scale().get(), scale, "scale at {factor}x");
            let Size { w, h } = at.logical();
            assert_eq!((w, h), office, "office at {factor}x");
            assert_eq!(
                boot_capacities_for_window(window, density(), Zoom::default())[0],
                floor0,
                "floor-0 seed at {factor}x"
            );
        }
    }

    #[test]
    fn a_unit_is_as_large_on_every_screen_but_for_the_snap() {
        let coarser = Density::new(2).expect("2 is a density");
        for (density, logical, asked) in [
            (density(), DEFAULT_SIZE, 4.0),
            (density(), LogicalSize::new(1440, 900), 5.0),
            (density(), LogicalSize::new(2560, 1440), 8.0),
            (coarser, LogicalSize::new(480, 320), 2.0),
        ] {
            let d = f64::from(density.get());
            for factor in scale_factors() {
                let window = ScaledWindow::on_screen(logical, factor);
                let at = window_geometry(window, density, Zoom::default());
                let unit = f64::from(at.scale().get()) / factor;
                let off = (unit / asked).max(asked / unit);
                // The furthest a snap can miss: one and two densities turn there.
                assert!(
                    off <= std::f64::consts::SQRT_2,
                    "{logical:?} at {factor}x: {unit} logical px a unit, {asked} asked"
                );
                // A whole factor times the density is itself a multiple.
                assert!(
                    factor.fract() != 0.0 || unit >= d,
                    "{logical:?} at {factor}x: {unit} logical px a unit, under the density"
                );
            }
        }
    }

    #[test]
    fn an_unlayoutable_window_seeds_zero_not_a_fallback() {
        // DERIVED, not a pinned 64x48: the floor dropped below it and the premise
        // assert below went red. Derive so the next move can't reach it.
        let min = pixtuoid_scene::layout::min_layout_size();
        let tiny = window_1x(u32::from(min.w), u32::from(min.h - 1));
        let office = window_geometry(tiny, density(), Zoom::default()).logical();
        assert_eq!(
            pixtuoid_scene::floor::floor_capacity(
                pixtuoid_scene::layout::Viewport::from(office),
                pixtuoid_scene::floor::floor_seed(0)
            ),
            0,
            "fixture must actually be unlayoutable, else this asserts nothing"
        );
        assert_eq!(
            boot_capacities_for_window(tiny, density(), Zoom::default())[0],
            0,
            "the seed must agree with what the redraw stores, not invent desks"
        );
    }

    #[test]
    fn a_shrink_lowers_the_published_capacity() {
        let (caps, held) = tokio::sync::watch::channel([0; MAX_FLOORS]);
        let (big, small) = ((360u16, 240u16), (240u16, 160u16));
        let want_big = floor_caps_for_buffer(big.0, big.1);
        let want_small = floor_caps_for_buffer(small.0, small.1);
        assert!(
            want_small[0] < want_big[0] && want_small[0] > 0,
            "fixture must shrink floor 0 to a smaller NON-zero capacity: {} → {}",
            want_big[0],
            want_small[0]
        );

        let mut last = None;
        sync_floor_caps(&mut last, &caps, big.0, big.1);
        assert_eq!(
            *held.borrow(),
            want_big,
            "the layout's own capacity at {big:?}"
        );

        sync_floor_caps(&mut last, &caps, small.0, small.1);
        assert_eq!(*held.borrow(), want_small, "the smaller window's capacity");
    }

    /// One fixture per divergence class: the derived sub-floor window is the only one that
    /// can catch a re-introduced `cap == 0 → FALLBACK_DESKS` fallback (the other two have
    /// capacity on every floor), and 853×480 is the one whose capacity moves under a few
    /// px of one-sided buffer drift — the other two absorb it.
    #[test]
    fn the_first_redraws_publish_agrees_with_the_boot_seed() {
        // DERIVED as in the sibling above, which reds by name if this stops seeding zero.
        let min = pixtuoid_scene::layout::min_layout_size();
        let unlayoutable = window_1x(u32::from(min.w), u32::from(min.h - 1));
        let windows = [window_1x(1280, 720), window_1x(853, 480), unlayoutable];
        let zooms = [Zoom::default(), Zoom::new(1), Zoom::new(-1)];
        for (window, zoom) in windows.into_iter().flat_map(|w| zooms.map(|z| (w, z))) {
            let seed = boot_capacities_for_window(window, density(), zoom);
            let (caps, held) = tokio::sync::watch::channel([0; MAX_FLOORS]);
            let office = window_geometry(window, density(), zoom).logical();
            sync_floor_caps(&mut None, &caps, office.w, office.h);
            assert_eq!(
                *held.borrow(),
                seed,
                "the first redraw's publish must store what {window:?} at {zoom:?} seeded"
            );
        }
    }

    #[test]
    fn the_resize_memo_publishes_on_a_change_and_skips_a_repeat() {
        let (caps, held) = tokio::sync::watch::channel([0; MAX_FLOORS]);
        let mut last = None;
        assert!(
            sync_floor_caps(&mut last, &caps, 360, 240),
            "the FIRST call has no previous size, so it must publish"
        );
        assert_eq!(
            last,
            Some((360, 240)),
            "the memo must record what it published"
        );
        assert!(
            !sync_floor_caps(&mut last, &caps, 360, 240),
            "an unchanged buffer size must skip the per-floor layout compute"
        );
        assert!(
            sync_floor_caps(&mut last, &caps, 240, 160),
            "a resize must republish"
        );
        caps.send_modify(|caps| caps[0] = 999);
        assert!(!sync_floor_caps(&mut last, &caps, 240, 160));
        assert_eq!(
            held.borrow()[0],
            999,
            "a skipped publish must not touch the capacities"
        );
    }

    #[test]
    fn no_zoom_is_the_automatic_scale() {
        let d = density();
        for (w, h) in [(3840u32, 2160u32), (960, 640), (1280, 720)] {
            let window = window_1x(w, h);
            let auto = PixelFit::at_least_density(natural_scale(window, d), d, Size { w: 1, h: 1 });
            let at = window_geometry(window, d, Zoom::default());
            assert_eq!(at.scale(), auto.scale(), "{w}x{h}");
        }
    }

    /// A zoom step is one density step of scale, and zooming out stops at
    /// the density itself, the art's own pixels.
    #[test]
    fn a_zoom_step_is_one_density_step() {
        let d = density().get();
        for window in [window_1x(3840, 2160), default_window(2.0)] {
            let scale = |steps| {
                window_geometry(window, density(), Zoom::new(steps))
                    .scale()
                    .get()
            };
            let auto = scale(0);
            assert_eq!(scale(1), auto + d);
            assert_eq!(scale(-1), auto - d);
            assert_eq!(scale(i8::MIN), d, "never below the density");
            for steps in i8::MIN..=i8::MAX {
                let s = zoom_scale(window, density(), Zoom::new(steps));
                assert!(s >= d && s.is_multiple_of(d), "zoom {steps} draws {s}");
            }
        }
    }

    /// Zooming in stops at the largest scale whose office still lays out.
    #[test]
    fn zooming_in_never_drops_the_office_below_its_layout() {
        let min = pixtuoid_scene::layout::min_layout_size();
        let d = density().get();
        // Height-limited, then width-limited.
        for (w, h) in [(3840u16, 2160u16), (1000, 2160)] {
            let window = window_1x(u32::from(w), u32::from(h));
            let at = window_geometry(window, density(), Zoom::new(i8::MAX));
            assert!(
                at.logical().w >= min.w && at.logical().h >= min.h,
                "{w}x{h}: {:?}",
                at.logical()
            );
            let one_more =
                PixelFit::at_least_density(at.scale().get() + d, density(), Size { w, h });
            let one_more = one_more.over(Size {
                w,
                h: h - footer_band(one_more),
            });
            assert!(
                one_more.logical().w < min.w || one_more.logical().h < min.h,
                "{w}x{h}: a larger scale would still lay out: {:?}",
                one_more.logical()
            );
        }
    }

    #[test]
    fn a_window_nothing_lays_out_in_keeps_its_natural_scale() {
        let d = density();
        let window = window_1x(min_window(d, [1.0]).width - 1, 1200);
        let natural = PixelFit::at_least_density(natural_scale(window, d), d, Size { w: 1, h: 1 });
        assert!(natural.scale().get() > d.get(), "a step down was possible");
        assert_eq!(
            window_geometry(window, d, Zoom::default()).scale(),
            natural.scale()
        );
    }

    /// A window the office lays out in lays it out with no zoom, however
    /// tall: its natural scale never reads the width, so a narrow one takes
    /// the largest scale whose office still fits across.
    #[test]
    fn a_window_that_can_lay_out_does_with_no_zoom() {
        let min = pixtuoid_scene::layout::min_layout_size();
        let d = density();
        let smallest = min_window(d, [1.0]);
        let narrowest = smallest.width;
        for h in (smallest.height..4000).step_by(37) {
            let office = window_geometry(window_1x(narrowest, h), d, Zoom::default()).logical();
            assert!(
                office.w >= min.w && office.h >= min.h,
                "{narrowest}x{h}: {office:?}"
            );
        }
    }

    /// [`Zoom::stepped`] from past the largest zoom that lays out, and each
    /// key's one step or reset.
    #[test]
    fn a_step_starts_from_the_zoom_in_effect() {
        let window = window_1x(3840, 2160);
        let scale = |zoom: Zoom| window_geometry(window, density(), zoom).scale().get();
        let max = Zoom::new(i8::MAX);
        let out = max.stepped(ZoomKey::Out, window, density());
        assert_eq!(
            scale(out) + density().get(),
            scale(max),
            "one step under the largest"
        );
        assert_eq!(
            Zoom::default().stepped(ZoomKey::In, window, density()),
            Zoom::new(1)
        );
        assert_eq!(
            Zoom::new(3).stepped(ZoomKey::Reset, window, density()),
            Zoom::default()
        );
        let floor = Zoom::new(i8::MIN).stepped(ZoomKey::Out, window, density());
        assert_eq!(
            scale(floor),
            density().get(),
            "out from the floor stays there"
        );
    }
}
