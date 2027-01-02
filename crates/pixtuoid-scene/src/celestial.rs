//! The sun, the moon, the stars and a fireworks night's bursts behind the
//! windows: where the disc stands, and what a window's glass shows at a point,
//! as a few tones resolved once a frame and picked per pixel by ordered
//! dither.

use crate::sprite::Rgb;
use crate::sprite::format::Density;
use std::ops::Range;

use crate::composite::blend_rgb;
use crate::dither::FALLOFF_TONES;
use crate::layout::{WindowBay, glass_rows};
use crate::outside::WindowView;
use crate::sky::fireworks::{Burst, Hue, LANES};
use crate::sky::{BodyKind, HORIZON_FADE, Sky};
use crate::theme::Theme;

/// One frame's disc (sun by day, moon by night), arcing across the window
/// wall. `cx` is an ABSOLUTE x in layout units, not a per-window offset: one disc
/// across all the windows, shown by the one it stands over ([`Disc::hosted_by`]).
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Disc {
    pub(crate) cx: f32,
    pub(crate) cy: f32,
    pub(crate) r: f32,
    vis: f32,
    /// Illuminated fraction (0 new..1 full) — `1.0` for the sun; for the moon it
    /// drives the elliptical terminator.
    lit_frac: f32,
    /// The lit limb is on the right, as a northern-hemisphere sky shows a waxing
    /// moon; `false` puts it on the left ([`Sky::moon_waxing`]).
    lit_right: bool,
    body: BodyKind,
}

/// What of the disc lands at a point of glass.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DiscPart {
    Lit,
    /// The moon's dark limb, past the terminator.
    Dark,
    /// Its halo, `1` at the rim fading to `0` at [`GLOW_PX`] past it.
    Halo(f32),
}

const DISC_RADIUS_PX: f32 = 5.0;
const GLOW_PX: f32 = 3.0;
const GLOW_ALPHA: f32 = 0.55;
/// The moon's dark (un-illuminated) limb, near the night sky's own base colour
/// so the shadowed side recedes into the backdrop instead of reading as a
/// hard-edged bite out of the disc.
pub(crate) const MOON_SHADOW: Rgb = Rgb {
    r: 30,
    g: 34,
    b: 52,
};
// "Real low window": the horizon sits low in the band and the apex climbs off
// the glass entirely rather than tracking the full window height.
const HORIZON_FRAC: f32 = 0.55;
const ARC_RISE_FRAC: f32 = 0.80;
/// Below this visibility (cloud transmission, the moon's nightfall and the
/// horizon fade combined), the disc is not drawn at all.
const MIN_DISC_VIS: f32 = 0.08;

/// The column a body `along` its arc stands at over the windows' columns `bays`,
/// 0 their west end .. 1 their east.
pub(crate) fn across(bays: &Range<u16>, along: f32) -> f32 {
    // Sweep across [first window, last window] inset by the radius. NOT the
    // windows' CENTERS (their mullions, so the sweep bisected the disc at its
    // most visible low-altitude moment and froze it there on a one-window
    // wall) and NOT a linear `buf_w - WINDOW_W` bound (that only
    // coincidentally lands inside a window).
    let left = f32::from(bays.start) + DISC_RADIUS_PX;
    let right = (f32::from(bays.end) - DISC_RADIUS_PX).max(left);
    left + along * (right - left)
}

impl Disc {
    /// This frame's disc over a wall band `top_wall_h` tall whose windows span the
    /// columns `bays`, or `None` while its body is below the horizon or its
    /// visibility (cloud, nightfall, horizon fade) is under [`MIN_DISC_VIS`].
    pub(crate) fn of(sky: &Sky, bays: Range<u16>, top_wall_h: u16) -> Option<Self> {
        let e = sky.body();
        if e.altitude <= 0.0 {
            return None;
        }
        let night_gate = match e.kind {
            // A sun is only ever up by day, so the night has nothing to take.
            BodyKind::Sun => 1.0,
            BodyKind::Moon => sky.nightfall(),
        };
        let vis = sky.transmission().disc * night_gate * (e.altitude / HORIZON_FADE).min(1.0);
        if vis < MIN_DISC_VIS {
            return None;
        }
        let cx = across(&bays, e.azimuth);
        let horizon_y = f32::from(top_wall_h) * HORIZON_FRAC;
        let cy = horizon_y - e.altitude * (f32::from(top_wall_h) * ARC_RISE_FRAC);
        let (lit_frac, lit_right) = match e.kind {
            BodyKind::Sun => (1.0, true),
            BodyKind::Moon => (sky.moon_phase(), sky.moon_waxing()),
        };
        Some(Self {
            cx,
            cy,
            r: DISC_RADIUS_PX,
            vis,
            lit_frac,
            lit_right,
            body: e.kind,
        })
    }

    /// Whether the window over columns `x..x + w` shows the disc: only the one
    /// its centre sits over. A disc near the post between two windows is wide
    /// enough to reach the glass of both, and would render twice across it.
    pub(crate) fn hosted_by(&self, x: u16, w: u16) -> bool {
        self.cx >= f32::from(x) && self.cx < f32::from(x + w)
    }

    fn at(&self, x: f32, y: f32) -> Option<DiscPart> {
        let (dx, dy) = (x - self.cx, y - self.cy);
        let dist = (dx * dx + dy * dy).sqrt();
        if dist <= self.r {
            if self.lit_frac >= 1.0 {
                return Some(DiscPart::Lit);
            }
            let terminator_x =
                (1.0 - 2.0 * self.lit_frac) * (self.r * self.r - dy * dy).max(0.0).sqrt();
            let toward_lit_limb = if self.lit_right { dx } else { -dx };
            Some(if toward_lit_limb >= terminator_x {
                DiscPart::Lit
            } else {
                DiscPart::Dark
            })
        } else if dist <= self.r + GLOW_PX {
            Some(DiscPart::Halo(1.0 - (dist - self.r) / GLOW_PX))
        } else {
            None
        }
    }

    /// Its halo's strength at the rim. Scaling by `lit_frac` keeps a new moon's
    /// near-dark face from casting a full-bright halo.
    fn halo_peak(&self) -> f32 {
        self.vis * GLOW_ALPHA * self.lit_frac
    }
}

/// Roughly 1-in-`STAR_SPARSITY` sky pixels host a star — prime so the
/// hash-modulo grid can't line up into a visible lattice.
const STAR_SPARSITY: u64 = 47;
/// The colour sparks of `hue` burn in.
const fn hue_rgb(hue: Hue) -> Rgb {
    match hue {
        Hue::Gold => Rgb {
            r: 255,
            g: 214,
            b: 102,
        },
        Hue::Red => Rgb {
            r: 255,
            g: 96,
            b: 96,
        },
        Hue::Green => Rgb {
            r: 112,
            g: 232,
            b: 136,
        },
        Hue::Blue => Rgb {
            r: 112,
            g: 176,
            b: 255,
        },
        Hue::Violet => Rgb {
            r: 214,
            g: 144,
            b: 255,
        },
    }
}

/// The ways a burst's sparks fly from its heart: every twelfth of a turn.
const SPARK_DIRECTIONS: [(f32, f32); 12] = {
    /// `sqrt(3) / 2`, the cosine of a twelfth of a turn.
    const S: f32 = 0.866_025_4;
    const H: f32 = 0.5;
    [
        (1.0, 0.0),
        (S, H),
        (H, S),
        (0.0, 1.0),
        (-H, S),
        (-S, H),
        (-1.0, 0.0),
        (-S, -H),
        (-H, -S),
        (0.0, -1.0),
        (H, -S),
        (S, -H),
    ]
};

const STAR_COLOR: Rgb = Rgb {
    r: 255,
    g: 255,
    b: 255,
};
/// Cap on the star blend alpha — a faint glimmer, not a bright dot.
const STAR_ALPHA_MAX: f32 = 0.55;
/// Per-star twinkle cycle length range, in whole Full beats so a star turns on
/// one, hashed per position so the field doesn't blink in unison.
const STAR_TWINKLE_CYCLE_BASE_BEATS: u64 = 16;
const STAR_TWINKLE_CYCLE_SPAN_BEATS: u64 = 24;

/// Deterministic sparse star field, hashed on the ABSOLUTE buffer `(px, py)`
/// so it reads as one continuous sky rather than a per-window reseed.
fn star_exists(px: u16, py: u16) -> bool {
    let mut h = u64::from(px).wrapping_mul(crate::GOLDEN_GAMMA);
    h ^= u64::from(py).wrapping_mul(crate::MURMUR64A_M);
    h = (h ^ (h >> 17)).wrapping_mul(pixtuoid_core::id::SPLITMIX64_M2);
    h.is_multiple_of(STAR_SPARSITY)
}

/// The star at `(px, py)`'s own seed, which picks its cycle and its turns.
fn star_seed(px: u16, py: u16) -> u64 {
    u64::from(px).wrapping_mul(131) ^ u64::from(py).wrapping_mul(521)
}

/// How long a star seeded `seed` holds each turn.
fn star_twinkle_cycle_ms(seed: u64) -> u64 {
    (STAR_TWINKLE_CYCLE_BASE_BEATS + seed % STAR_TWINKLE_CYCLE_SPAN_BEATS)
        * crate::anim::FULL_TICK_MS
}

/// Per-star twinkle: a hashed per-star cycle length, rerolled on/off each cycle.
fn star_twinkle(px: u16, py: u16, beat: crate::anim::Beat) -> bool {
    let now_ms = beat.ms();
    let seed = star_seed(px, py);
    let cycle_ms = star_twinkle_cycle_ms(seed);
    let phase = now_ms / cycle_ms;
    let hash = seed.wrapping_add(phase).wrapping_mul(crate::GOLDEN_GAMMA);
    (hash % 10) < 7
}

/// The flat bands the window sky steps through from zenith to horizon.
const SKY_BANDS: usize = 4;

/// A colour for each band of the sky, zenith first.
type Bands = [Rgb; SKY_BANDS];

/// The window sky one frame shows: its disc, stars and bursts, and every tone
/// they paint in, resolved once so a pixel only picks among them.
#[derive(PartialEq)]
pub(crate) struct SkyView {
    disc: Option<Disc>,
    bursts: [Option<Burst>; LANES],
    /// The columns, in units, the wall's bays span, which a burst's heart is
    /// a share of: a burst opens where a window shows it.
    bays: std::ops::Range<u16>,
    stars: bool,
    beat: crate::anim::Beat,
    sky: Bands,
    star: Bands,
    lit: Bands,
    dark: Bands,
    halo: [[Rgb; FALLOFF_TONES as usize]; SKY_BANDS],
}

impl SkyView {
    /// `outlook`'s sky behind `wall`, in `theme`.
    pub(crate) fn of(
        outlook: &crate::atmosphere::Outlook,
        wall: &crate::outside::Wall,
        theme: &Theme,
    ) -> Self {
        let look = outlook.look();
        let sky: Bands = std::array::from_fn(|k| {
            look.glass_zenith
                .mix(look.glass_horizon, k as f32 / (SKY_BANDS - 1) as f32)
        });
        let bays = wall.bays_span();
        let disc = Disc::of(outlook.sky(), bays.clone(), wall.band_h);
        let core = match disc.map_or(BodyKind::Sun, |d| d.body) {
            BodyKind::Sun => theme.lighting.sun_core,
            BodyKind::Moon => theme.lighting.moon_core,
        };
        let (vis, peak) = disc.map_or((0.0, 0.0), |d| (d.vis, d.halo_peak()));
        let over = |c: Rgb, alpha: f32| sky.map(|s| blend_rgb(s, c, alpha));
        let tone = |k: usize| peak * (k + 1) as f32 / f32::from(FALLOFF_TONES);
        Self {
            disc,
            bursts: outlook.sky().bursts(),
            bays,
            stars: look.star_strength > 0.0,
            beat: outlook.beat(),
            sky,
            star: over(STAR_COLOR, look.star_strength * STAR_ALPHA_MAX),
            lit: over(core, vis),
            dark: over(MOON_SHADOW, vis),
            halo: sky.map(|s| std::array::from_fn(|k| blend_rgb(s, core, tone(k)))),
        }
    }

    /// `bay`'s window over `rows`, on a grid of `d` cells to the unit, its
    /// glass showing this sky wherever `front` stands nothing before it. A cell
    /// `front` fills never resolves the sky.
    pub(crate) fn window(
        &self,
        bay: WindowBay,
        rows: std::ops::Range<u16>,
        d: Density,
        front: impl Fn(crate::outside::Cell) -> Option<Rgb>,
    ) -> WindowView {
        let bay_sky = self.bay_sky(
            bay.x,
            bay.w,
            glass_rows(rows.end.saturating_sub(rows.start)),
            d,
        );
        WindowView::new(bay, rows, d, |cell| {
            front(cell).unwrap_or_else(|| bay_sky.colour(cell.at, cell.glass_offset.1))
        })
    }

    /// The colour and strength of the burst whose spark, trail or heart
    /// stands at `x` units across the wall and `glass_dy` units down the
    /// glass, if one does: each fills the unit square it lands in, the
    /// burst's heart a share of the bays' span and of the `clear_rows` of
    /// open sky.
    fn spark_at(&self, x: f32, glass_dy: f32, clear_rows: u16) -> Option<(Rgb, f32)> {
        const HALF_UNIT: f32 = 0.5;
        /// Where a spark's trail stands, as a share of the spark's distance
        /// from the heart.
        const TRAIL: f32 = 0.6;
        /// How much of its spark's strength a trail lays.
        const TRAIL_STRENGTH: f32 = 0.5;
        let lands = |(px, py): (f32, f32)| {
            (x - px.round()).abs() < HALF_UNIT && (glass_dy - py.round()).abs() < HALF_UNIT
        };
        let bays_x = f32::from(self.bays.start);
        let bays_w = f32::from(self.bays.end - self.bays.start);
        self.bursts.iter().flatten().find_map(|b| {
            let heart = (bays_x + b.x * bays_w, b.y * f32::from(clear_rows));
            let (r, sag, strength) = (b.phase.radius(), b.phase.sag(), b.phase.strength());
            let at = |reach: f32, (dx, dy): (f32, f32)| {
                (heart.0 + reach * dx, heart.1 + reach * dy + sag)
            };
            if SPARK_DIRECTIONS.iter().any(|&dir| lands(at(r, dir)))
                || (b.phase.heart_lit() && lands(heart))
            {
                Some((hue_rgb(b.hue), strength))
            } else if SPARK_DIRECTIONS
                .iter()
                .any(|&dir| lands(at(r * TRAIL, dir)))
            {
                Some((hue_rgb(b.hue), strength * TRAIL_STRENGTH))
            } else {
                None
            }
        })
    }

    /// The sky of the window over columns `x..x + w`, its glass `glass_h` rows
    /// tall, on a grid of `d` cells to the unit.
    fn bay_sky(&self, x: u16, w: u16, glass_h: u16, d: Density) -> BaySky<'_> {
        BaySky {
            view: self,
            hosts_disc: self.disc.is_some_and(|d| d.hosted_by(x, w)),
            glass_h,
            clear_rows: crate::skyline::clear_sky_rows(glass_h),
            d,
        }
    }
}

/// One bay's share of a [`SkyView`]: whether it shows the disc, and how far
/// down its glass the open sky runs, where a star may shine.
struct BaySky<'a> {
    view: &'a SkyView,
    hosts_disc: bool,
    glass_h: u16,
    clear_rows: u16,
    d: Density,
}

impl BaySky<'_> {
    /// The colour of grid cell `g`, `glass_dy` cells down this window's glass.
    /// A cell is sampled at its centre
    /// ([`layout_point`](crate::display::pen::layout_point)). A star is the one
    /// cell at its unit's centre.
    fn colour(&self, g: (u16, u16), glass_dy: u16) -> Rgb {
        let v = self.view;
        let d = self.d;
        let unit = |c: u16| crate::display::pen::layout_point(crate::display::pen::ArtPx(c), d);
        let (p, glass_dy) = ((unit(g.0), unit(g.1)), unit(glass_dy));
        let share = crate::atmosphere::sky_share(glass_dy, self.glass_h);
        let band = crate::dither::nearest(share * (SKY_BANDS - 1) as f32, g.0, g.1);
        let i = usize::from(band);
        if let Some((hue, strength)) = v.spark_at(p.0, glass_dy, self.clear_rows) {
            return blend_rgb(v.sky[i], hue, strength);
        }
        match v
            .disc
            .filter(|_| self.hosts_disc)
            .and_then(|d| d.at(p.0, p.1))
        {
            Some(DiscPart::Lit) => return v.lit[i],
            Some(DiscPart::Dark) => return v.dark[i],
            Some(DiscPart::Halo(f)) => {
                // Flat, not seamed: at a pixel a ring, a seam's specks would
                // be all the ring there is.
                let k = (f * f32::from(FALLOFF_TONES)).round() as u8;
                if k > 0 {
                    return v.halo[i][usize::from(k) - 1];
                }
            }
            None => {}
        }
        let d = d.get();
        let (sx, sy) = (g.0 / d, g.1 / d);
        if v.stars
            && (g.0 % d, g.1 % d) == (d / 2, d / 2)
            && glass_dy < f32::from(self.clear_rows)
            && star_exists(sx, sy)
            && star_twinkle(sx, sy, v.beat)
        {
            return v.star[i];
        }
        v.sky[i]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atmosphere::Moment;
    use crate::display::pen::test_density;
    use crate::sky::sun::test_hours;

    /// `colour` indexes its bands by the dithered stop count, which the horizon
    /// (the deepest share) must not carry past the last band at any phase.
    #[test]
    fn the_horizon_dithers_no_deeper_than_the_last_band() {
        for y in 0..crate::dither::PERIOD {
            for x in 0..crate::dither::PERIOD {
                let band = crate::dither::nearest((SKY_BANDS - 1) as f32, x, y);
                assert!(usize::from(band) < SKY_BANDS, "({x}, {y}) -> {band}");
            }
        }
    }

    /// A star turns only on a Full beat, and the field's cycles span every
    /// beat count from the base to the base plus the span.
    #[test]
    fn a_star_twinkles_only_on_beats_across_its_cycle_range() {
        use crate::anim::{Beat, FULL_TICK_MS};
        let mut cycles = std::collections::BTreeSet::new();
        for (px, py) in (0..48u16).flat_map(|x| (0..8u16).map(move |y| (x, y))) {
            let cycle_ms = star_twinkle_cycle_ms(star_seed(px, py));
            cycles.insert(cycle_ms / FULL_TICK_MS);
            let mut was = star_twinkle(px, py, Beat::at_ms(0));
            for ms in 1..3 * cycle_ms {
                let on = star_twinkle(px, py, Beat::at_ms(ms));
                assert!(
                    on == was || ms % FULL_TICK_MS == 0,
                    "({px},{py}) turned at {ms} ms, off the beat"
                );
                was = on;
            }
        }
        let range = STAR_TWINKLE_CYCLE_BASE_BEATS
            ..STAR_TWINKLE_CYCLE_BASE_BEATS + STAR_TWINKLE_CYCLE_SPAN_BEATS;
        assert_eq!(cycles, range.collect(), "the cycles in beats");
    }

    /// Either body's disc fades in as it rises and out as it sets, never
    /// popping a whole step between two minutes, in any weather.
    #[test]
    fn a_discs_visibility_never_pops_minute_by_minute() {
        use crate::sky::Weather;
        const MAX_STEP: f32 = 0.25;
        for weather in [Weather::Clear, Weather::Windy] {
            for day in 0..30u32 {
                let start = crate::localclock::on_day(day, 0);
                let vis = |m: u64| {
                    let s = crate::sky::Sky::at_with(
                        start + std::time::Duration::from_secs(m * 60),
                        weather,
                    );
                    Disc::of(&s, 0..96, 40).map_or(0.0, |d| d.vis)
                };
                let mut prev = vis(0);
                for m in 1..24 * 60 {
                    let next = vis(m);
                    assert!(
                        (next - prev).abs() <= MAX_STEP,
                        "{weather:?} day {day} {:02}:{:02}: {prev} -> {next}",
                        m / 60,
                        m % 60
                    );
                    prev = next;
                }
            }
        }
    }

    /// A sun disc grows with its altitude through the morning and shrinks back
    /// through the evening, and is absent at the horizon itself.
    #[test]
    fn a_suns_disc_fades_monotonically_toward_the_horizon() {
        use crate::sky::Weather;
        let (rise, set) = test_hours();
        let vis = |h, m: u64| {
            let t = crate::localclock::at_hours(h) + std::time::Duration::from_secs(m * 60);
            let s = crate::sky::Sky::at_with(t, Weather::Clear);
            Disc::of(&s, 0..96, 40).map_or(0.0, |d| d.vis)
        };
        assert_eq!(vis(rise, 0), 0.0);
        assert_eq!(vis(set, 0), 0.0);
        let rising = vis(rise, 10);
        assert!(
            rising > 0.0 && rising < 1.0,
            "ten minutes after sunrise the disc is partly faded: {rising}"
        );
        let morning: Vec<f32> = (0..=180).map(|m| vis(rise, m)).collect();
        assert!(morning.is_sorted(), "{morning:?}");
        let evening: Vec<f32> = (0..=180).map(|m| vis(set - 3.0, m)).collect();
        assert!(evening.iter().rev().is_sorted(), "{evening:?}");
    }

    /// A moon below the horizon shows no disc, and one up fades in with the
    /// night rather than switching on at dusk.
    #[test]
    fn a_moon_shows_only_when_up_and_fades_in_after_dusk() {
        use crate::sky::Weather;
        let sky = |d, h| crate::sky::Sky::at_with(crate::localclock::on_day(d, h), Weather::Clear);
        let disc = |s: &crate::sky::Sky| Disc::of(s, 0..96, 40);
        let new_moon = (1..=31u32)
            .find(|&d| sky(d, 23).moon_phase() < 0.05)
            .expect("a new moon in the helpers' days 1 to 31");
        assert!(
            disc(&sky(new_moon, 23)).is_none(),
            "a new moon is down at 23:00"
        );
        let full = (1..=31u32)
            .find(|&d| sky(d, 23).moon_phase() > 0.95)
            .expect("a full moon in the helpers' days 1 to 31");
        let dusk = crate::sky::Sky::at_with(
            crate::localclock::on_day(full, 18) + std::time::Duration::from_secs(20 * 60),
            Weather::Clear,
        );
        let (dusk, late) = (
            disc(&dusk).expect("a full moon is up just after dusk"),
            disc(&sky(full, 23)).expect("and late in the night"),
        );
        assert!(
            dusk.vis < late.vis,
            "{} at dusk vs {} at 23:00",
            dusk.vis,
            late.vis
        );
    }
    use crate::sky::Weather;
    use std::time::{Duration, SystemTime};

    fn view(hour: u32) -> SkyView {
        view_in(hour, Weather::Clear)
    }

    fn view_in(hour: u32, weather: Weather) -> SkyView {
        view_over(&wall(160), crate::localclock::at_hour(hour), weather)
    }

    /// A wall `w` wide, windows all along it.
    fn wall(w: u16) -> crate::outside::Wall {
        crate::outside::Wall {
            span: 0..w,
            band_h: 40,
            bays: crate::layout::window_slots(0..w).collect(),
        }
    }

    fn view_over(wall: &crate::outside::Wall, now: SystemTime, weather: Weather) -> SkyView {
        let theme = crate::theme::theme_by_name("normal").expect("theme");
        let timing = crate::anim::Motion::Full.timing(now);
        let moment = Moment::resolve(Sky::at_with(now, weather), theme, 0.0, timing);
        SkyView::of(&moment.outlook(theme), wall, theme)
    }

    /// `wall`'s clear sky through a day, ten minutes apart.
    fn clear_day(wall: &crate::outside::Wall) -> impl Iterator<Item = SkyView> {
        let midnight = crate::localclock::on_day(0, 0);
        (0..24 * 60)
            .step_by(10)
            .map(move |m| midnight + Duration::from_secs(60 * m))
            .map(|now| view_over(wall, now, Weather::Clear))
    }

    /// How many of `wall`'s glass cells show `view`'s disc, less its halo and a
    /// moon's dark limb. A render can't tell: a cloud lit at dusk or by the moon
    /// has the disc's colours.
    fn disc_cells(view: &SkyView, wall: &crate::outside::Wall) -> usize {
        if view.disc.is_none() {
            // `lit` is then the sky itself.
            return 0;
        }
        let shown_in = |&bay| {
            let window = view.window(bay, 0..wall.band_h, test_density(1), |_| None);
            window.cells().filter(|(_, c)| view.lit.contains(c)).count()
        };
        wall.bays.iter().map(shown_in).sum()
    }

    /// At the apex the disc clips above the glass, and thick cloud hides it.
    #[test]
    fn a_low_sun_shows_its_disc_in_a_clear_sky() {
        let wall = wall(96);
        let shown = |hour, weather| {
            let now = crate::localclock::at_hours(hour);
            disc_cells(&view_over(&wall, now, weather), &wall)
        };
        let (rise, set) = test_hours();
        let (low, apex) = (rise + 2.0, f32::midpoint(rise, set));
        assert!(shown(low, Weather::Clear) > 0, "a low sun");
        assert_eq!(shown(apex, Weather::Clear), 0, "a sun at its apex");
        for weather in [Weather::Overcast, Weather::Rain, Weather::Storm] {
            assert_eq!(shown(low, weather), 0, "a low sun behind {weather:?}");
        }
    }

    /// A sweep from the first window's centre to the last's would hold the disc on
    /// a lone window's mullion.
    #[test]
    fn the_disc_crosses_a_lone_window() {
        let wall = wall(48);
        let [window] = wall.bays[..] else {
            panic!("one window: {:?}", wall.bays);
        };
        let cx = |hour| {
            let view = view_over(&wall, crate::localclock::at_hours(hour), Weather::Clear);
            view.disc.expect("the sun shows").cx
        };
        let (rise, set) = test_hours();
        let (morning, evening) = (cx(rise + 2.0), cx(set - 2.0));
        let mullion = f32::from(window.center_x());
        assert!(
            morning < mullion && mullion < evening,
            "at {morning} in the morning and {evening} in the evening, the mullion at {mullion}"
        );
    }

    /// The door's slot past the last window shows no glass, so a disc that went
    /// on across it would be gone hours before it sets.
    #[test]
    fn the_disc_never_passes_the_last_window() {
        for w in [80, 120, 160, 240] {
            let viewport = crate::layout::Viewport::full(w, 96);
            let layout = crate::layout::SceneLayout::compute(viewport, None, 0).expect("lays out");
            let wall = crate::outside::Wall::of(&layout);
            let last = wall.bays.last().expect("a window").span();
            let views: Vec<SkyView> = clear_day(&wall).collect();
            assert!(
                views.iter().any(|v| disc_cells(v, &wall) > 0),
                "{w}x96: the disc shows"
            );
            for disc in views.iter().filter_map(|v| v.disc) {
                let cx = disc.cx;
                assert!(cx < f32::from(last.end), "{w}x96: {cx} past {last:?}");
            }
        }
    }

    /// The disc and its halo reach the glass on both sides of the post between two
    /// windows, and show on one: on both, it would shine through the post.
    #[test]
    fn disc_never_bleeds_across_a_window_post() {
        let wall = wall(280);
        let mut over_a_post = 0;
        for mut view in clear_day(&wall) {
            let Some(disc) = view.disc else { continue };
            let reach = disc.r + GLOW_PX;
            let reaches = |bay: &&WindowBay| {
                disc.cx + reach > f32::from(bay.x) && disc.cx - reach < f32::from(bay.x + bay.w)
            };
            over_a_post += usize::from(wall.bays.iter().filter(reaches).count() > 1);
            let glass = |v: &SkyView| -> Vec<Vec<_>> {
                let window = |&bay| v.window(bay, 0..wall.band_h, test_density(1), |_| None);
                let windows = wall.bays.iter().map(window);
                windows.map(|w| w.cells().collect()).collect()
            };
            let with = glass(&view);
            view.disc = None;
            let without = glass(&view);
            let shown_on = with.iter().zip(&without).filter(|(a, b)| a != b).count();
            assert!(
                shown_on <= 1,
                "the disc at {} shows on {shown_on} windows",
                disc.cx
            );
        }
        assert!(over_a_post > 0, "a disc that reaches two windows");
    }

    /// A moon under half as lit as the full one casts a halo under half as strong.
    #[test]
    fn a_moon_s_halo_dims_with_its_phase() {
        let wall = wall(96);
        // How far the halo stands from the sky where it is strongest, at the rim.
        let halo = |view: &SkyView| -> u32 {
            let rims = view.halo.iter().map(|tones| tones[tones.len() - 1]);
            rims.zip(view.sky)
                .flat_map(|(rim, sky)| [(rim.r, sky.r), (rim.g, sky.g), (rim.b, sky.b)])
                .map(|(rim, sky)| u32::from(rim.abs_diff(sky)))
                .sum()
        };
        let mut moons: Vec<(f32, u32)> = (0..30 * 24)
            .map(|h| crate::localclock::on_day(0, 0) + Duration::from_secs(3600 * h))
            .map(|now| view_over(&wall, now, Weather::Clear))
            .filter_map(|view| {
                let wholly_visible_moon = |d: &Disc| d.body == BodyKind::Moon && d.vis >= 1.0;
                Some((view.disc.filter(wholly_visible_moon)?.lit_frac, halo(&view)))
            })
            .collect();
        moons.sort_by(|a, b| a.0.total_cmp(&b.0));
        let [(thin, thin_halo), .., (full, full_halo)] = moons[..] else {
            panic!("a month's moons: {moons:?}");
        };
        assert!(2.0 * thin < full, "from {thin} lit to {full}");
        assert!(
            2 * thin_halo < full_halo,
            "a halo {thin_halo} strong on a moon {thin} lit, {full_halo} on one {full} lit"
        );
    }

    /// A burst lays its sparks in its hue over the open sky, within its
    /// reach of its heart, fallen by its sag, across and down, at every
    /// density; its heart burns as it kindles; a fading burst lays less than
    /// its full hue; and nothing shows where the city stands before the sky.
    #[test]
    fn a_burst_sparks_in_its_hue_only_where_the_sky_shows() {
        use crate::display::pen::{ArtPx, layout_point};
        use crate::sky::fireworks::{Burst, BurstPhase, LANES};
        const WALL_W: u16 = 160;
        const ROWS: std::ops::Range<u16> = 1..33;
        let hue = Hue::Violet;
        let bay = WindowBay {
            x: WALL_W / 2,
            w: crate::layout::WINDOW_W,
            idx: 1,
        };
        let pane = bay.panes()[0].clone();
        let heart = (
            f32::from(pane.start + pane.end) / 2.0,
            0.5 * f32::from(crate::skyline::clear_sky_rows(glass_rows(
                ROWS.end - ROWS.start,
            ))),
        );
        // Bays from off the wall's west end, so the heart's offset is read.
        let wall = crate::outside::Wall {
            span: 0..WALL_W,
            band_h: 40,
            bays: vec![
                WindowBay {
                    x: bay.x / 2,
                    ..bay
                },
                bay,
            ],
        };
        let bays = wall.bays_span();
        let share = (heart.0 - f32::from(bays.start)) / f32::from(bays.end - bays.start);
        let now = crate::localclock::at_hour(2);
        let theme = crate::theme::theme_by_name("normal").expect("theme");
        let view = |phase: Option<BurstPhase>| {
            let mut bursts = [None; LANES];
            bursts[0] = phase.map(|phase| Burst {
                x: share,
                y: 0.5,
                phase,
                hue,
            });
            let sky = Sky::at_with(now, Weather::Clear).with_bursts(bursts);
            let moment = Moment::resolve(sky, theme, 0.0, crate::anim::Motion::Full.timing(now));
            SkyView::of(&moment.outlook(theme), &wall, theme)
        };
        let bare = view(None);
        for phase in [BurstPhase::Kindle, BurstPhase::Bloom, BurstPhase::Ember] {
            let lit = view(Some(phase));
            let reach = phase.radius() + 1.0;
            for d in [1, 4] {
                let grid = test_density(d);
                let sky: std::collections::HashMap<_, _> =
                    bare.window(bay, ROWS, grid, |_| None).cells().collect();
                let (mut full, mut changed, mut heart_lit) = (0, 0, false);
                for (at, c) in lit.window(bay, ROWS, grid, |_| None).cells() {
                    if c == sky[&at] {
                        continue;
                    }
                    let x = layout_point(ArtPx(at.0), grid);
                    let dy = layout_point(ArtPx(at.1), grid) - f32::from(ROWS.start) - 1.0;
                    let from = (x - heart.0, dy - heart.1 - phase.sag());
                    assert!(
                        from.0.abs() <= reach && from.1.abs() <= reach,
                        "{phase:?} {d}: {at:?}"
                    );
                    changed += 1;
                    full += usize::from(c == hue_rgb(hue));
                    heart_lit |=
                        (x - heart.0.round()).abs() < 0.5 && (dy - heart.1.round()).abs() < 0.5;
                }
                assert!(changed > 0, "{phase:?} {d}: the burst shows");
                assert_eq!(heart_lit, phase.heart_lit(), "{phase:?} {d}: its heart");
                assert_eq!(
                    full > 0,
                    phase.strength() == 1.0,
                    "{phase:?} {d}: its full hue"
                );
                let hidden = lit.window(bay, ROWS, grid, |_| Some(Rgb { r: 0, g: 0, b: 0 }));
                assert!(
                    hidden.cells().all(|(_, c)| c == Rgb { r: 0, g: 0, b: 0 }),
                    "{phase:?} {d}"
                );
            }
        }
    }

    /// The window sky lights its stars on a clear night and none under
    /// overcast: the decision itself, since a render's clouds would hide a
    /// star wrongly lit behind them.
    #[test]
    fn the_window_sky_lights_stars_only_when_the_night_is_clear() {
        assert!(view_in(2, Weather::Clear).stars, "a clear night");
        assert!(!view_in(2, Weather::Overcast).stars, "an overcast night");
        assert!(!view_in(12, Weather::Clear).stars, "a clear noon");
    }

    /// A window's glass is its [`BaySky`], read from the glass's top, at every
    /// density.
    #[test]
    fn a_window_shows_its_sky() {
        let v = view(19);
        let bay = WindowBay {
            x: 30,
            w: crate::layout::WINDOW_W,
            idx: 1,
        };
        let rows = 1..33;
        for d in [1, 4] {
            let bay_sky = v.bay_sky(
                bay.x,
                bay.w,
                glass_rows(rows.end - rows.start),
                test_density(d),
            );
            let window = v.window(bay, rows.clone(), test_density(d), |_| None);
            let mut cells = 0;
            for (at, c) in window.cells() {
                let ay = at.1 - rows.start * d;
                assert_eq!(c, bay_sky.colour(at, ay - d), "{d}: {at:?}");
                cells += 1;
            }
            assert!(cells > 0, "{d}: the window has glass");
        }
    }

    #[test]
    fn the_window_sky_paints_only_its_resolved_tones() {
        for hour in [7, 12, 17, 22] {
            let v = view(hour);
            let palette: Vec<Rgb> = [v.sky, v.star, v.lit, v.dark]
                .into_iter()
                .flatten()
                .chain(v.halo.into_iter().flatten())
                .collect();
            let bay_sky = v.bay_sky(0, 160, 30, test_density(1));
            for y in 0..30u16 {
                for x in 0..160u16 {
                    let c = bay_sky.colour((x, y), y);
                    assert!(palette.contains(&c), "{hour}h ({x},{y}): {c:?}");
                }
            }
        }
    }

    /// A star is one cell at its unit's centre at any density: the same stars
    /// as at one cell to the unit, never a block.
    #[test]
    fn a_star_is_one_cell_at_any_density() {
        let v = view(2);
        let glass_h = 30;
        let star = |c: Rgb| v.star.contains(&c);
        let one = v.bay_sky(0, 0, glass_h, test_density(1));
        let mut stars = 0;
        for d in [2, 4] {
            let dense = v.bay_sky(0, 0, glass_h, test_density(d));
            for y in 0..glass_h {
                for x in 0..160u16 {
                    let cells = (0..d)
                        .flat_map(|j| (0..d).map(move |i| (x * d + i, y * d + j)))
                        .filter(|&(ax, ay)| star(dense.colour((ax, ay), ay)))
                        .count();
                    let shines = star(one.colour((x, y), y));
                    stars += usize::from(shines);
                    assert_eq!(cells, usize::from(shines), "{d}: ({x}, {y})");
                }
            }
        }
        assert!(stars > 0, "a clear night shows stars");
    }

    #[test]
    fn the_sky_is_flat_at_its_ends() {
        let v = view(12);
        let glass_h = 30;
        let bay_sky = v.bay_sky(0, 0, glass_h, test_density(1));
        let tile = |glass_dy: u16| -> Vec<Rgb> {
            (0..crate::dither::PERIOD)
                .flat_map(|y| (0..crate::dither::PERIOD).map(move |x| (x, y)))
                .map(|(x, y)| bay_sky.colour((x, y), glass_dy))
                .collect()
        };
        assert!(tile(0).iter().all(|&c| c == v.sky[0]), "zenith");
        assert!(
            tile(glass_h - 1).iter().all(|&c| c == v.sky[SKY_BANDS - 1]),
            "horizon"
        );
    }
}
