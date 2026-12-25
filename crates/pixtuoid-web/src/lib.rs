//! `pixtuoid-web` — the WebAssembly canvas painter over the `pixtuoid-scene`
//! engine: an [`Office`] handle owns everything cross-frame so walks/poses stay
//! continuous, and `step(now_ms, w, h)` renders one frame into an RGBA staging
//! buffer JS reads zero-copy via [`Office::frame_ptr`]/[`Office::frame_len`].
//!
//! Time is a PARAMETER (`now_ms` from JS): the engine never calls
//! `SystemTime::now()` (it panics on wasm32-unknown-unknown). Only the flash
//! hold reads a clock of its own, the one its builder hands it (`page_clock` live), when a frame is written.

// AGENTS.md's org rules, as a lint: no `unwrap()` outside tests.
#![cfg_attr(not(test), warn(clippy::unwrap_used))]

mod audio;
mod script;

use std::time::{Duration, SystemTime};

use serde::Serialize;
use wasm_bindgen::prelude::*;

use pixtuoid_core::source::decoder::{SHIM_STAMPS, decode_hook_payload};
use pixtuoid_core::state::reducer::{EXIT_GRACE_WINDOW, Reducer};
use pixtuoid_core::state::{ActivityState, AgentSlot, FloorDesk, SceneState};
use pixtuoid_core::{AgentEvent, AgentId, Transport};

use pixtuoid_scene::anim::PHOTOSENSITIVE_PHASE_MIN_MS;
use pixtuoid_scene::audio::OneShotPool;
use pixtuoid_scene::audio::mixer::LoopStem;
use pixtuoid_scene::demo::{Cue, Playhead};
use pixtuoid_scene::floor::{Conditions, FloorInputs, FloorSession, PetInputs};
use pixtuoid_scene::layout::Size;
use pixtuoid_scene::look::{RenderInputs, WorldText};
use pixtuoid_scene::pack::PackError;
use pixtuoid_scene::pack::load_bundled_pack;
use pixtuoid_scene::render_scale::PixelFit;
use pixtuoid_scene::screen::{ManualClock, Screen, ScreenClock};
use pixtuoid_scene::sky::WeatherPolicy;
use pixtuoid_scene::theme::{NORMAL, Theme};

/// A visitor hire's one-shot cue, queued OUTSIDE the loop machinery so a
/// hire's lifecycle never replays on wrap.
#[derive(Debug)]
struct ScheduledCue {
    /// The hire instant.
    origin: SystemTime,
    cue: Cue,
}

impl ScheduledCue {
    fn due(&self) -> SystemTime {
        self.origin + self.cue.at()
    }

    fn starts(&self) -> Option<AgentId> {
        match &self.cue {
            Cue::Event {
                event: AgentEvent::SessionStart { agent_id, .. },
                ..
            } => Some(*agent_id),
            _ => None,
        }
    }
}

/// The visitor-hire lane — grouped so the cap invariant lives in ONE place
/// across the enqueue (`try_hire`) and drain (`drain_due`) sides.
#[derive(Debug, Default)]
struct VisitorHires {
    /// Kept sorted by time; drained from the front.
    pending: Vec<ScheduledCue>,
    ids: Vec<AgentId>,
    seq: u32,
}

impl VisitorHires {
    /// Cap on concurrently-alive hires: enough that repeat clicks visibly stack,
    /// few enough that click-spam can't crowd out the cast.
    const MAX_LIVE: usize = 3;

    /// Queue one more hire's lifecycle. Refused (`false`, a no-op) when the cap
    /// is reached or the canvas-synced office has no free desk to seat one.
    fn try_hire(&mut self, base: SystemTime, scene: &SceneState) -> bool {
        // Prune only ids that are neither LIVE (in the scene) nor still QUEUED
        // (SessionStart pending): pruning a queued id loses it permanently, and a
        // click one frame after a burst would overshoot the cap.
        self.ids.retain(|id| {
            scene.agents.contains_key(id) || self.pending.iter().any(|p| p.starts() == Some(*id))
        });
        if self.ids.len() >= Self::MAX_LIVE {
            return false;
        }
        // A hire the office can't SEAT would hold a MAX_LIVE slot unseen, so every
        // agent that claims a desk and each queued SessionStart count against its desks.
        let queued_starts = self.pending.iter().filter_map(ScheduledCue::starts).count();
        let claimed = scene.agents.values().filter(|a| a.claims_a_desk()).count();
        if claimed + queued_starts >= scene.total_capacity() {
            return false;
        }
        self.seq += 1;
        let (id, cues) = script::hire(self.seq);
        self.ids.push(id);
        self.pending.extend(
            cues.into_iter()
                .map(|cue| ScheduledCue { origin: base, cue }),
        );
        self.pending.sort_by_key(ScheduledCue::due);
        true
    }

    /// Land every queued hire cue due by `now`, each at its SCHEDULED time
    /// (not `now`) so the reducer's time-based semantics hold.
    fn drain_due(&mut self, now: SystemTime, reducer: &mut Reducer, scene: &mut SceneState) {
        while self.pending.first().is_some_and(|p| p.due() <= now) {
            let p = self.pending.remove(0);
            p.cue.land(p.origin, reducer, scene);
        }
    }
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = performance, js_name = now)]
    fn performance_now() -> f64;

    type Date;
    #[wasm_bindgen(constructor)]
    fn new(epoch_ms: f64) -> Date;
    #[wasm_bindgen(method, js_name = getTimezoneOffset)]
    fn get_timezone_offset(this: &Date) -> f64;
}

/// The page's monotonic clock, `performance.now()`, for the flash hold.
#[cfg(target_arch = "wasm32")]
fn page_clock() -> ScreenClock {
    std::sync::Arc::new(|| Duration::from_secs_f64(performance_now().max(0.0) / 1_000.0))
}

/// The host's monotonic clock, where the office runs natively.
#[cfg(not(target_arch = "wasm32"))]
fn page_clock() -> ScreenClock {
    pixtuoid_scene::screen::monotonic()
}

/// The browser's offset at `instant`, from its own zone data.
#[cfg(target_arch = "wasm32")]
fn page_offset(instant: jiff::Timestamp) -> jiff::tz::Offset {
    // `getTimezoneOffset` counts minutes WEST of UTC (https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Date/getTimezoneOffset#negative_values_and_positive_values).
    let west = Date::new(instant.as_millisecond() as f64).get_timezone_offset();
    jiff::tz::Offset::try_from(jiff::SignedDuration::from_mins(-(west as i64)))
        .unwrap_or(jiff::tz::Offset::UTC)
}

/// A live office rendered to a reusable RGBA buffer across frames. Keeping ONE
/// handle alive across `step` calls is what keeps walks/poses continuous.
#[wasm_bindgen]
#[derive(Debug)]
pub struct Office {
    scene: SceneState,
    session: FloorSession,
    /// RGBA staging (the render buffer is packed RGB) — its ptr/len back a JS
    /// view into wasm memory, so blitting is zero-copy on the JS side.
    rgba: Vec<u8>,
    theme: &'static Theme,
    /// The cutaway at the pack's densest art, which the browser upscales.
    fit: PixelFit,
    /// Who sets the office's words: its page, or no one. Never the frame: this
    /// wasm carries no pixel font, so its letters would draw as boxes.
    world_text: WorldText,
    reducer: Reducer,
    show: Show,
    /// Visitor hires — outside the loop machinery, so one never replays on wrap.
    hires: VisitorHires,
    /// The clock of the most recent `step` — `hire()` has no clock parameter, so
    /// it schedules relative to this.
    last_now: Option<SystemTime>,
    /// The units `floor_capacities` was last synced for — lets
    /// `sync_capacity` skip the layout recompute on every other frame.
    caps_units: Option<(u16, u16)>,
    weather: WeatherPolicy,
    /// What the page shows: the frame `step` leaves is the one it draws.
    screen: Screen<(u16, u16), ()>,
    /// The badges of the frame the page shows, which its labels sit over: a
    /// held frame keeps the last's.
    shown_badges: Vec<pixtuoid_scene::display::Badge>,
    /// The WebAudio engine — `None` until the site warms the ♩'s buffers.
    audio: Option<audio::WebAudioDriver>,
}

/// Which page's office this is, and so what plays in it on its own.
#[derive(Debug)]
enum Show {
    /// The hero's: its script, the loop anchored at the first `step`.
    Hero(Option<Playhead>),
    /// The How it works page's: nothing, only the hook lines
    /// [`Office::send_hook`] lands.
    Journey,
}

/// The lines [`Office::journey_lines`] hands the page: Claude Code reading one
/// file, recorded as its shim forwarded them.
const JOURNEY: &str = include_str!(
    "../../pixtuoid-core/tests/sources/claude_code/fixtures/tool-run-hermetic/hook-payloads.jsonl"
);

/// How many units tall [`Office::fit`] aims the site's office: a closer camera
/// than the app's, since its sprites are fixed-size.
pub const FRAMING_UNITS_H: u32 = 130;

/// The fewest whole device pixels [`Office::fit`] paints an art pixel as where
/// the office still lays out (owner-delegated, #2029).
const MIN_UPSCALE: u16 = 2;

#[wasm_bindgen]
impl Office {
    /// Build an office seeded with `seed` (drives the layout variant), its page
    /// laying the office's words from [`Office::overlay_json`] where `words`.
    ///
    /// # Errors
    ///
    /// If the bundled sprite pack fails to parse.
    #[wasm_bindgen(constructor)]
    pub fn new(seed: u32, words: bool) -> Result<Office, JsError> {
        let world_text = if words {
            WorldText::Host
        } else {
            WorldText::Hidden
        };
        Self::on_screen(seed, page_clock(), Show::Hero(None), world_text)
            .map_err(|e| JsError::new(&format!("{e:#}")))
    }

    /// Build an office seeded with `seed` that plays nothing on its own: the
    /// How it works page sends it [`Office::journey_lines`] one by one.
    ///
    /// # Errors
    ///
    /// If the bundled sprite pack fails to parse.
    pub fn journey(seed: u32) -> Result<Office, JsError> {
        Self::on_screen(seed, page_clock(), Show::Journey, WorldText::Hidden)
            .map_err(|e| JsError::new(&format!("{e:#}")))
    }

    /// The recorded hook lines the How it works page sends, in order.
    pub fn journey_lines() -> Vec<String> {
        JOURNEY.lines().map(str::to_owned).collect()
    }

    /// How far the page's clock jumps per line, to the still it draws: a
    /// millisecond past [`EXIT_GRACE_WINDOW`], which an ended session's sweep
    /// needs strictly elapsed.
    pub fn journey_jump_ms() -> f64 {
        (EXIT_GRACE_WINDOW + std::time::Duration::from_millis(1)).as_secs_f64() * 1000.0
    }

    /// Land one hook line, as the shim forwarded it, through the real decoder
    /// and reducer at `now_ms` (UNIX-epoch milliseconds, as `step` takes), and
    /// return what each stop made of it as JSON:
    /// `{"stamps":[key…],"events":[AgentEvent…],"agents":[SlotView…]}`,
    /// `stamps` being the line's keys the shim stamps.
    ///
    /// # Errors
    ///
    /// If the line is not JSON or [`decode_hook_payload`] rejects it; a line
    /// no CLI's stamp names decodes to no events.
    pub fn send_hook(&mut self, line: &str, now_ms: f64) -> Result<String, JsError> {
        self.land_hook(line, pixtuoid_scene::anim::from_epoch_ms(now_ms))
            .map_err(|e| JsError::new(&e.to_string()))
    }

    /// Advance to `now_ms` and render an office `w`×`h` layout units big into
    /// the RGBA staging buffer, [`Office::scale`] pixels per unit, and say
    /// whether it was written: while the flash hold keeps this frame back, the
    /// buffer keeps the last one.
    ///
    /// CONTRACT: `now_ms` must be UNIX-epoch milliseconds — `Date.now()`, NOT
    /// `performance.now()` and NOT a `requestAnimationFrame` timestamp: those are
    /// ms-since-page-load, which pins the day/night cycle and wall clock at 1970.
    pub fn step(&mut self, now_ms: f64, w: u32, h: u32) -> bool {
        let now = pixtuoid_scene::anim::from_epoch_ms(now_ms);
        self.last_now = Some(now);
        let (units_w, units_h) = self.units(w, h);
        let px = self.frame_size(w, h);
        // Capacity BEFORE the show advances: the SessionStarts due this
        // frame must allocate desks against the canvas this frame renders.
        self.sync_capacity(units_w, units_h, now);
        self.advance_show(now);
        // `render` evicts per-agent render state for the agents the sweep removed
        // — load-bearing: the looped script REUSES agent ids, and a returning cast
        // member with stale walk legs teleports in.
        self.render(now, units_w, units_h);
        let Some(picture) = self.session.picture() else {
            // Too small to lay out: the canvas still takes a frame its size,
            // in the background the engine fills a too-small classic with.
            self.screen.blank(px);
            self.shown_badges.clear();
            let bg = pixtuoid_scene::sprite::RgbBuffer::filled(
                px.0,
                px.1,
                self.theme.surface.bg_fallback,
            );
            expand_rgba(&mut self.rgba, &bg);
            self.screen.landed();
            return true;
        };
        let badges = picture
            .text
            .map_or_else(Vec::new, |text| text.badges.to_vec());
        let picture = pixtuoid_scene::look::Picture::Floor(picture);
        if !self.screen.admit(&picture, px, (), None).written() {
            return false;
        }
        expand_rgba(&mut self.rgba, picture.pixels());
        self.shown_badges = badges;
        // The page draws what `step` leaves in the same task, straight after.
        self.screen.landed();
        true
    }

    /// Pointer to the RGBA frame in wasm linear memory ([`Office::frame_len`]
    /// bytes).
    ///
    /// CONTRACT: re-read this (and rebuild any `Uint8ClampedArray` view) after
    /// EVERY `step` — a canvas resize reallocates the staging buffer, and any
    /// wasm `memory.grow` invalidates existing JS views into linear memory even
    /// when the pointer value is unchanged.
    pub fn frame_ptr(&self) -> *const u8 {
        self.rgba.as_ptr()
    }

    /// Byte length of the RGBA frame: `w`×`h` units × [`Office::scale`]² × 4.
    pub fn frame_len(&self) -> usize {
        self.rgba.len()
    }

    /// Frame pixels per layout unit `step` takes.
    pub fn scale(&self) -> u32 {
        u32::from(self.fit.scale().get())
    }

    /// The office for a `px_w`×`px_h` device-pixel surface, as
    /// `[units_w, units_h, px_per_unit, upscale]`: `px_per_unit` is `upscale` whole
    /// times [`Office::scale`], so the page's upscale of the frame lands every art
    /// pixel on whole device pixels, and the units cover the surface, cropping under one.
    ///
    /// The scale nearest `FRAMING_UNITS_H` tall, at least `MIN_UPSCALE` whole
    /// pixels, then stepped down while the office would not lay out and so paint
    /// nothing, as the floating window steps down.
    pub fn fit(&self, px_w: u32, px_h: u32) -> Vec<u32> {
        let density = self.fit.density();
        let d = density.get();
        let px = |n: u32| u16::try_from(n).unwrap_or(u16::MAX);
        let surface = Size {
            w: px(px_w),
            h: px(px_h),
        };
        let natural = (f64::from(px_h) / f64::from(FRAMING_UNITS_H))
            .max(f64::from(MIN_UPSCALE.saturating_mul(d)));
        let natural = PixelFit::at_least_density(natural, density, surface)
            .scale()
            .get();
        let units = |s: u16| (px_w.div_ceil(u32::from(s)), px_h.div_ceil(u32::from(s)));
        let min = pixtuoid_scene::layout::min_layout_size();
        let lays_out = |s: u16| {
            let (w, h) = units(s);
            w >= u32::from(min.w) && h >= u32::from(min.h)
        };
        let scale = std::iter::successors(Some(natural), |&s| s.checked_sub(d).filter(|&s| s >= d))
            .find(|&s| lays_out(s))
            .unwrap_or(d);
        let (w, h) = units(scale);
        vec![w, h, u32::from(scale), u32::from(scale / d)]
    }

    /// Hire one more agent: a new coworker walks into the background office,
    /// works a few spells, and heads out `script::HIRE_STAY` later. Refused
    /// (`false`) before the first `step` (no clock yet), while `MAX_LIVE` hires
    /// are already alive, and when the canvas-sized office has no free desk.
    /// Never throws.
    pub fn hire(&mut self) -> bool {
        let Some(base) = self.last_now else {
            return false;
        };
        self.hires.try_hire(base, &self.scene)
    }

    /// Force the weather [`WeatherPolicy::from_name`] names, or `None` (or an
    /// unrecognized name) to follow the clock-based cycle.
    pub fn set_weather(&mut self, name: Option<String>) {
        self.weather = WeatherPolicy::from_name(name.as_deref()).unwrap_or_default();
    }

    /// Recolor the whole office to one of the [`ALL_THEMES`](pixtuoid_scene::theme::ALL_THEMES) by name. Unknown
    /// name = no-op.
    pub fn set_theme(&mut self, name: &str) {
        if let Some(t) = pixtuoid_scene::theme::theme_by_name(name) {
            self.theme = t;
        }
    }

    /// Whether the office's sky shows the SUN at hour-of-day `hour` (0..24) — the
    /// site's sky-slider thumb reads this, so it delegates to the engine's ONE
    /// day/night boundary rather than restating it.
    pub fn is_day(&self, hour: f32) -> bool {
        pixtuoid_scene::sky::hour_is_day(hour)
    }

    /// Export the current frame's name-badge labels + neon wall-board TEXT as a
    /// small JSON string for the site's DOM overlay.
    ///
    /// The wasm office renders at a SMALL buffer that CSS upscales with
    /// `image-rendering: pixelated`, so anti-aliased text CANNOT be baked into the
    /// pixels — the site lays crisp DOM spans over the canvas from this model
    /// instead. Coordinates are the LAYOUT units `step` takes (a label's `x` is the sprite
    /// CENTER, `y` its head-top; the board `rect` is the neon-panel interior), and
    /// `badge_insets` is [`BADGE_INSETS`](pixtuoid_scene::display::BADGE_INSETS), in
    /// the face's pixels. Colors are RESOLVED against the CURRENT theme. Call
    /// right after `step` (it reads the step's clock); `board` is null before
    /// the first step and on a canvas too small to lay an office out.
    ///
    /// # Errors
    ///
    /// If the overlay fails to serialize; JS sees a thrown `Error`.
    pub fn overlay_json(&mut self) -> Result<String, JsError> {
        let pixtuoid_scene::display::PlateInsets { rim, ring_w, gap } =
            pixtuoid_scene::display::BADGE_INSETS;
        let rect = self.session.picture().map(|p| p.hits.layout().board());
        let board = self.last_now.zip(rect).map(|(now, rect)| {
            let theme = self.theme;
            let board = self
                .session
                .board(&self.scene, self.conditions().motion, now);
            Board {
                rect: Rect {
                    x: rect.x,
                    y: rect.y,
                    w: rect.width,
                    h: rect.height,
                },
                brand: Segment::joined(std::slice::from_ref(&board.brand), theme),
                star: Segment::joined(&board.star, theme),
                mood: board.mood.iter().map(|s| Segment::of(s, theme)).collect(),
                context: (board.context.iter())
                    .map(|s| Segment::of(s, theme))
                    .collect(),
            }
        });
        let labels = match board {
            Some(_) => self.shown_badges.iter().map(Label::of).collect(),
            None => Vec::new(),
        };
        let overlay = Overlay {
            badge_insets: Insets { rim, ring_w, gap },
            labels,
            board,
        };
        Ok(serde_json::to_string(&overlay)?)
    }

    // The site's office host drives the audio: audio_begin → pump
    // audio_warmup_step → copy the buffers out via the ptr/len getters →
    // audio_tick per frame once the ♩ plays them.

    /// Create the audio engine. Idempotent — a second call is ignored. Costs
    /// nothing until `audio_warmup_step`.
    pub fn audio_begin(&mut self) {
        if self.audio.is_some() {
            return;
        }
        self.audio = Some(audio::WebAudioDriver::new());
    }

    /// Build ONE synthesis piece; returns pieces REMAINING (0 = ready to upload
    /// buffers + tick). The host pumps one piece per task, so no frame waits on
    /// the whole synthesis.
    pub fn audio_warmup_step(&mut self) -> u32 {
        self.audio.as_mut().map_or(0, |a| a.warmup_step())
    }

    /// The engine's sample rate (Hz) — JS builds its `AudioBuffer`s at this rate
    /// (the browser resamples to the AudioContext rate).
    pub fn audio_sample_rate(&self) -> u32 {
        pixtuoid_scene::audio::SAMPLE_RATE
    }

    /// The bus ceiling (dBFS) JS's limiter holds: [`pixtuoid_scene::audio::CEILING_DBFS`].
    pub fn audio_ceiling_dbfs(&self) -> f32 {
        pixtuoid_scene::audio::CEILING_DBFS
    }

    /// JS's limiter attack, in seconds: [`pixtuoid_scene::audio::LIMITER_ATTACK`].
    pub fn audio_limiter_attack_s(&self) -> f32 {
        pixtuoid_scene::audio::LIMITER_ATTACK.as_secs_f32()
    }

    /// JS's limiter release, in seconds: [`pixtuoid_scene::audio::LIMITER_RELEASE`].
    pub fn audio_limiter_release_s(&self) -> f32 {
        pixtuoid_scene::audio::LIMITER_RELEASE.as_secs_f32()
    }

    /// How often JS ticks the sound while the page is hidden, in seconds:
    /// `HIDDEN_TICK`.
    pub fn audio_hidden_tick_s(&self) -> f32 {
        audio::HIDDEN_TICK.as_secs_f32()
    }

    /// How many loop stems a tick's `gains` carry:
    /// [`LoopStem::ALL`](pixtuoid_scene::audio::mixer::LoopStem::ALL)'s.
    pub fn audio_loop_count(&self) -> usize {
        LoopStem::ALL.len()
    }

    /// How far ahead the music worklet queues the worker's chunks, in seconds:
    /// [`pixtuoid_scene::audio::MUSIC_AHEAD`].
    pub fn audio_music_ahead_s(&self) -> f32 {
        pixtuoid_scene::audio::MUSIC_AHEAD.as_secs_f32()
    }

    /// The time constant JS's `setTargetAtTime` smooths each tick's gains
    /// over, in seconds: `GAIN_DEZIPPER`.
    pub fn audio_gain_dezipper_s(&self) -> f32 {
        GAIN_DEZIPPER.as_secs_f32()
    }

    /// Zero-copy pointer/length into the looping bed samples for stem `idx`, in
    /// [`LoopStem::ALL`](pixtuoid_scene::audio::mixer::LoopStem::ALL) order.
    /// RE-READ after warmup completes.
    pub fn audio_loop_ptr(&self, idx: usize) -> *const f32 {
        self.audio
            .as_ref()
            .map_or(std::ptr::null(), |a| a.loop_buffer(idx).as_ptr())
    }
    pub fn audio_loop_len(&self, idx: usize) -> usize {
        self.audio.as_ref().map_or(0, |a| a.loop_buffer(idx).len())
    }

    /// Zero-copy pointer/length into a one-shot buffer: `pool` is the wire index
    /// [`OneShotPool::from_wire`] reads, `idx` the pool slot.
    pub fn audio_oneshot_ptr(&self, pool: u8, idx: usize) -> *const f32 {
        self.audio.as_ref().map_or(std::ptr::null(), |a| {
            OneShotPool::from_wire(pool)
                .map_or(std::ptr::null(), |p| a.oneshot_buffer(p, idx).as_ptr())
        })
    }
    pub fn audio_oneshot_len(&self, pool: u8, idx: usize) -> usize {
        self.audio.as_ref().map_or(0, |a| {
            OneShotPool::from_wire(pool).map_or(0, |p| a.oneshot_buffer(p, idx).len())
        })
    }
    /// Every one-shot pool's wire: JS discovers a pool's slots, but not the pools.
    pub fn audio_oneshot_wires(&self) -> Vec<u8> {
        OneShotPool::ALL.map(OneShotPool::wire).to_vec()
    }

    /// Advance the audio one tick at `now_ms` (the site's pause-shifted clock,
    /// same as `step`) and return the JS glue commands as JSON:
    /// `{"gains":[g…],"plays":[[poolWire,idx,gain,afterS],…],"music":{"controls":[…],"gain":g}|null}`,
    /// one gain per [`LoopStem::ALL`](pixtuoid_scene::audio::mixer::LoopStem::ALL)
    /// stem — JS ramps each GainNode to its gain, starts each one-shot `afterS`
    /// seconds on, ramps
    /// the music's GainNode and hands its controls, unread, to the music
    /// worker (`null` until the first frame).
    ///
    /// # Errors
    ///
    /// If the commands fail to serialize; JS sees a thrown `Error`.
    pub fn audio_tick(&mut self, now_ms: f64) -> Result<String, JsError> {
        let silent = || Ok(audio::commands_json(&audio::Tick::default())?);
        let Some(now) = self.last_now else {
            return silent();
        };
        let conditions = self.conditions();
        let Some(audio) = self.audio.as_mut().filter(|a| a.is_ready()) else {
            return silent();
        };
        // The shared observer composes the whole AudioFrame, single-sourced with
        // the desktop painters. Single-floor hero → floor 0.
        let frame = self.session.audio_frame(&self.scene, conditions, now);
        Ok(audio::commands_json(&audio.tick(now_ms, frame))?)
    }
}

/// The `setTargetAtTime` time constant each GainNode approaches a tick's gain
/// with: it de-zippers the ticks' steps, well inside the mixer's own slew,
/// which already crossfades.
const GAIN_DEZIPPER: Duration = Duration::from_millis(30);

impl Office {
    /// An office playing `show`, its flash hold on `clock`.
    fn on_screen(
        seed: u32,
        clock: ScreenClock,
        show: Show,
        world_text: WorldText,
    ) -> Result<Office, PackError> {
        #[cfg(target_arch = "wasm32")]
        pixtuoid_scene::localclock::read_viewer_offset_with(page_offset);
        let pack = std::sync::Arc::new(load_bundled_pack()?);
        let density = pack.max_density_variant();
        // The browser upscales the frame, so it renders at the art's own
        // density; `step` takes the surface in units.
        let fit = PixelFit::at_least_density(density.get(), density, Size { w: 0, h: 0 });
        Ok(Office {
            // Capacity starts empty and is synced from the CANVAS's own layout
            // on every `step` before any cue lands, so the reducer seats agents
            // only at desks the rendered office has.
            scene: SceneState::default(),
            session: FloorSession::new(pack).with_floor_seed(u64::from(seed)),
            rgba: Vec::new(),
            theme: &NORMAL,
            fit,
            world_text,
            reducer: Reducer::new().counting(pixtuoid_scene::tally::local_day),
            show,
            hires: VisitorHires::default(),
            last_now: None,
            caps_units: None,
            weather: WeatherPolicy::Clock,
            screen: Screen::on(clock),
            shown_badges: Vec::new(),
            audio: None,
        })
    }

    /// `seed`'s office `advance_ms` after `t0_ms`, `w`×`h` units, as one still
    /// frame: the step at `t0_ms` anchors the script's loop, and the next lands
    /// its cues.
    ///
    /// # Errors
    ///
    /// If the bundled sprite pack fails to parse.
    pub fn still(
        seed: u32,
        weather: Option<String>,
        t0_ms: f64,
        advance_ms: f64,
        w: u32,
        h: u32,
    ) -> Result<Office, PackError> {
        let screen = ManualClock::default();
        let mut office =
            Self::on_screen(seed, screen.clock(), Show::Hero(None), WorldText::Hidden)?;
        office.set_weather(weather);
        office.step(t0_ms, w, h);
        // No one sees the anchor frame, so its flash hold lapses before the
        // still's frame is written.
        screen.advance(Duration::from_millis(PHOTOSENSITIVE_PHASE_MIN_MS));
        office.step(t0_ms + advance_ms, w, h);
        Ok(office)
    }

    /// The rendered RGBA frame ([`Office::frame_len`] bytes, opaque alpha) — the safe NATIVE accessor
    /// for rlib consumers; the wasm-JS boundary keeps the zero-copy
    /// [`Office::frame_ptr`]/[`Office::frame_len`] pair instead, because a
    /// `&[u8]` doesn't cross wasm-bindgen without copying.
    pub fn frame(&self) -> &[u8] {
        &self.rgba
    }

    /// The frame `step(_, w, h)` renders, in pixels: the units it lays out
    /// at [`Office::scale`].
    pub fn frame_size(&self, w: u32, h: u32) -> (u16, u16) {
        let scale = self.fit.scale();
        let (w, h) = self.units(w, h);
        (scale.to_buffer(w), scale.to_buffer(h))
    }

    /// The layout units `step(_, w, h)` lays out: at least one each, and few
    /// enough that the frame's pixels fit the buffer's u16.
    fn units(&self, w: u32, h: u32) -> (u16, u16) {
        let max = self.fit.scale().logical(u16::MAX);
        let units = |n: u32| u16::try_from(n).unwrap_or(u16::MAX).clamp(1, max);
        (units(w), units(h))
    }

    /// Keep the reducer's desk capacity in lockstep with the office actually
    /// rendered at these units. Capacity starts at zero, so without it no
    /// agent is ever seated and each paints NOWHERE (its anchors return
    /// `None`) while staying alive in the scene. A resize re-seats
    /// ([`SceneState::set_capacities`]), as the TUI's does.
    fn sync_capacity(&mut self, units_w: u16, units_h: u16, now: SystemTime) {
        if self.caps_units == Some((units_w, units_h)) {
            return;
        }
        let cap = self
            .session
            .capacity(pixtuoid_scene::layout::Viewport::full(units_w, units_h));
        self.scene
            .set_capacities(std::array::from_fn(|i| if i == 0 { cap } else { 0 }), now);
        self.caps_units = Some((units_w, units_h));
    }

    /// Land the hires' cues due by `now`, then advance the show: the hero's
    /// script lands its cues and sweeps, which covers the hires' too, and the
    /// journey only sweeps.
    fn advance_show(&mut self, now: SystemTime) {
        self.hires
            .drain_due(now, &mut self.reducer, &mut self.scene);
        match &mut self.show {
            Show::Hero(playhead) => playhead
                .get_or_insert_with(|| Playhead::new(script::hero(), now))
                .advance(now, &mut self.reducer, &mut self.scene),
            // The sweep a playhead's advance ends on, which walks an ended session out.
            Show::Journey => self.reducer.tick(&mut self.scene, now),
        }
    }

    /// [`Office::send_hook`], its error left to the caller.
    fn land_hook(
        &mut self,
        line: &str,
        now: SystemTime,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let payload: serde_json::Value = serde_json::from_str(line)?;
        let stamps = SHIM_STAMPS
            .into_iter()
            .filter(|key| payload.get(key).is_some())
            .collect();
        let events = decode_hook_payload(payload)?;
        for event in &events {
            self.reducer
                .apply(&mut self.scene, event.clone(), now, Transport::Hook);
        }
        Ok(serde_json::to_string(&Landed {
            stamps,
            events,
            agents: self.scene.agents.values().map(SlotView::of).collect(),
        })?)
    }

    /// This office's conditions: its own weather.
    fn conditions(&self) -> Conditions {
        Conditions {
            weather: self.weather,
            ..Conditions::default()
        }
    }

    fn render(&mut self, now: SystemTime, units_w: u16, units_h: u16) {
        // Too small to lay out: draws nothing, and `step` fills the frame; never panics.
        let conditions = self.conditions();
        self.session.render(
            self.fit
                .look(pixtuoid_scene::look::LookKind::Cutaway, self.world_text),
            RenderInputs {
                world: FloorInputs {
                    scene: &self.scene,
                    now,
                    conditions,
                    pets: PetInputs::default(),
                },
                theme: self.theme,
                viewport: pixtuoid_scene::layout::Viewport::full(units_w, units_h),
                gateway: None,
                debug_walkable: false,
                dim: pixtuoid_scene::look::Dim::NONE,
            },
        );
    }
}

/// `buf` into the RGBA staging vec `rgba`: `Rgb` is not `repr(C)`, so
/// per-pixel (opaque alpha) — don't cast.
fn expand_rgba(rgba: &mut Vec<u8>, buf: &pixtuoid_scene::sprite::RgbBuffer) {
    let px = buf.as_slice();
    rgba.clear();
    rgba.reserve(px.len() * 4);
    for c in px {
        rgba.extend_from_slice(&[c.r, c.g, c.b, 255]);
    }
}

/// What [`Office::send_hook`] reports of one line.
#[derive(Serialize)]
struct Landed<'a> {
    stamps: Vec<&'static str>,
    events: Vec<AgentEvent>,
    agents: Vec<SlotView<'a>>,
}

/// The fields of an agent's slot the How it works page shows, by the slot's
/// own names.
#[derive(Serialize)]
struct SlotView<'a> {
    label: String,
    desk: Option<FloorDesk>,
    state: &'a ActivityState,
    tool_call_count: u32,
    exiting_at: Option<SystemTime>,
}

impl<'a> SlotView<'a> {
    fn of(slot: &'a AgentSlot) -> Self {
        Self {
            label: slot.label.text().to_string(),
            desk: slot.desk,
            state: &slot.state,
            tool_call_count: slot.tool_call_count,
            exiting_at: slot.exiting_at,
        }
    }
}

/// One frame's DOM overlay as the site lays it out ([`Office::overlay_json`]).
#[derive(Serialize)]
struct Overlay<'a> {
    badge_insets: Insets,
    labels: Vec<Label<'a>>,
    board: Option<Board>,
}

#[derive(Serialize)]
struct Insets {
    rim: u16,
    ring_w: u16,
    gap: u16,
}

#[derive(Serialize)]
struct Label<'a> {
    x: u16,
    y: u16,
    text: &'a str,
    ring: String,
    ink: String,
    plate: String,
}

impl<'a> Label<'a> {
    fn of(badge: &'a pixtuoid_scene::display::Badge) -> Self {
        Self {
            x: badge.at.x,
            y: badge.at.y,
            text: badge.name.text(),
            ring: badge.marker.to_string(),
            ink: badge.name.ink.to_string(),
            plate: badge.plate.to_string(),
        }
    }
}

#[derive(Serialize)]
struct Board {
    rect: Rect,
    brand: Segment,
    star: Segment,
    mood: Vec<Segment>,
    context: Vec<Segment>,
}

#[derive(Serialize)]
struct Rect {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
}

#[derive(Serialize)]
struct Segment {
    text: String,
    /// A lamp's `text` is its terminal glyph, which the site draws as a lamp.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    lamp: bool,
    color: String,
}

impl Segment {
    fn of(seg: &pixtuoid_scene::neon_sign::BoardSegment, theme: &Theme) -> Self {
        Self {
            text: seg.text().to_owned(),
            lamp: matches!(&seg.content, pixtuoid_scene::display::Content::Icon(i) if i.is_lamp()),
            color: seg.tone.rgb(theme).to_string(),
        }
    }

    /// `segs` as one segment: their terminal text end to end, in the first
    /// one's tone, which a brand or a star holds throughout.
    fn joined(segs: &[pixtuoid_scene::neon_sign::BoardSegment], theme: &Theme) -> Self {
        let tone = segs
            .first()
            .map_or(pixtuoid_scene::neon_sign::BoardTone::Dim, |s| s.tone);
        Self {
            text: segs.iter().map(|s| s.text()).collect(),
            lamp: false,
            color: tone.rgb(theme).to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::{CAST_LEN, HIRE_STAY, LOOP, cast_id, hero_gateway};
    use pixtuoid_core::source::decoder::{FORWARDED_AT_STAMP, PID_STAMP, SOURCE_STAMP};
    use pixtuoid_scene::screen::Flashes;

    /// [`LOOP`] in the unit `step` takes.
    const LOOP_MS: u64 = LOOP.as_millis() as u64;

    /// The hero [`office`] draws.
    const SEED: u32 = 1;

    /// `Office::new`'s error arm constructs a `JsError`, so unwrap via match.
    fn opened(office: Result<Office, JsError>) -> Office {
        match office {
            Ok(o) => o,
            Err(_) => panic!("bundled pack must parse"),
        }
    }

    /// The hero's, whose page lays its words.
    fn office() -> Office {
        opened(Office::new(SEED, true))
    }

    /// The board and the plates hang only where a page sets their words, so no
    /// other office shows an empty one.
    #[test]
    fn an_office_whose_page_lays_no_words_hangs_nothing_for_them() {
        let first = |mut o: Office| {
            o.step(T0_MS, 160, 96);
            o.frame().to_vec()
        };
        let wordless: [fn() -> Result<Office, JsError>; 2] =
            [|| Office::new(SEED, false), || Office::journey(SEED)];
        for open in wordless {
            let set_by = |words| {
                let mut o = opened(open());
                o.world_text = words;
                first(o)
            };
            let shown = first(opened(open()));
            assert!(shown == set_by(WorldText::Hidden));
            assert!(shown != set_by(WorldText::Host), "premise: a board hangs");
        }
    }

    /// Anchor sim time well past 0 so `exiting_at`-style guards never see the
    /// UNIX_EPOCH sentinel; the value itself is arbitrary.
    const T0_MS: f64 = 1_000_000_000.0;

    fn hires_alive(o: &Office) -> usize {
        o.scene
            .agents
            .keys()
            .filter(|id| !(0..CAST_LEN).map(cast_id).any(|c| c == **id))
            .count()
    }

    /// Device pixel surfaces the site meets: laptops at DPR 1, a Retina laptop,
    /// 4K, a phone held both ways, and short or narrow DPR 1 windows.
    const SURFACES: &[(u32, u32)] = &[
        (1440, 900),
        (1366, 768),
        (1280, 800),
        (1920, 1080),
        (2560, 1440),
        (2880, 1800),
        (3024, 1964),
        (1170, 2532),
        (2532, 1170),
        (844, 390),
        (390, 844),
        (568, 320),
        (1366, 650),
    ];

    fn fit_of(o: &Office, (pw, ph): (u32, u32)) -> (u32, u32, u32) {
        match o.fit(pw, ph)[..] {
            [w, h, s, up] => {
                assert_eq!(
                    s,
                    up * o.scale(),
                    "px_per_unit is the upscale of the frame's"
                );
                (w, h, s)
            }
            ref other => panic!("fit is [units_w, units_h, px_per_unit, upscale], got {other:?}"),
        }
    }

    fn lays_out((uw, uh): (u32, u32)) -> bool {
        let min = pixtuoid_scene::layout::min_layout_size();
        uw >= u32::from(min.w) && uh >= u32::from(min.h)
    }

    #[test]
    fn every_art_pixel_lands_on_whole_device_pixels_and_the_office_lays_out() {
        let o = office();
        let d = u32::from(o.fit.density().get());
        let min = u32::from(MIN_UPSCALE) * d;
        for &(pw, ph) in SURFACES {
            let (uw, uh, s) = fit_of(&o, (pw, ph));
            assert_eq!(
                s % d,
                0,
                "{pw}x{ph}: {s} px per unit is no whole upscale of {d}x art"
            );
            assert!(
                uw * s >= pw && (uw - 1) * s < pw,
                "{pw}x{ph}: {uw} units across at {s}"
            );
            assert!(
                uh * s >= ph && (uh - 1) * s < ph,
                "{pw}x{ph}: {uh} units down at {s}"
            );
            assert!(lays_out((uw, uh)), "{pw}x{ph}: {uw}x{uh} lays nothing out");
            if s < min {
                let at_min = (pw.div_ceil(min), ph.div_ceil(min));
                assert!(
                    !lays_out(at_min),
                    "{pw}x{ph}: under {MIN_UPSCALE}x though it lays out there"
                );
            }
        }
    }

    #[test]
    fn a_laptop_frames_the_office_near_its_target_height() {
        assert_eq!(fit_of(&office(), (1440, 900)), (180, 113, 8));
    }

    #[test]
    fn every_height_takes_the_nearest_whole_upscale() {
        let o = office();
        let d = u32::from(o.fit.density().get());
        // Up to an 8K screen's height.
        for ph in 1..=4320u32 {
            // Wide enough that only the height can keep the office from laying out.
            let pw = 2 * ph;
            let exact = f64::from(ph) / f64::from(FRAMING_UNITS_H);
            let asked = exact.max(f64::from(u32::from(MIN_UPSCALE) * d));
            let off = |s: u32| (f64::from(s) / asked).max(asked / f64::from(s));
            let nearest = (1..=16)
                .map(|upscale| upscale * d)
                .min_by(|&a, &b| off(a).total_cmp(&off(b)))
                .expect("sixteen upscales");
            if lays_out((pw.div_ceil(nearest), ph.div_ceil(nearest))) {
                let (_, _, s) = fit_of(&o, (pw, ph));
                assert_eq!(s, nearest, "{pw}x{ph} asks for {asked} px a unit");
            }
        }
    }

    #[test]
    fn a_narrow_window_drops_below_two_whole_pixels_to_lay_out() {
        let o = office();
        let (uw, uh, s) = fit_of(&o, (390, 844));
        assert!(s < u32::from(MIN_UPSCALE) * u32::from(o.fit.density().get()));
        assert!(lays_out((uw, uh)));
    }

    /// On a canvas too small to lay an office out, the overlay's board is
    /// null, though the frame before it set one.
    #[test]
    fn overlay_json_on_a_canvas_too_small_sets_no_board() {
        let mut o = office();
        o.step(T0_MS, 320, 180);
        o.step(T0_MS + 10_000.0, 320, 180);
        let overlay = |o: &mut Office| -> serde_json::Value {
            serde_json::from_str(&o.overlay_json().expect("the overlay serializes"))
                .expect("overlay_json is valid JSON")
        };
        assert!(overlay(&mut o)["board"].is_object(), "premise: a board");
        o.step(T0_MS + 10_100.0, 8, 8);
        let v = overlay(&mut o);
        assert!(v["board"].is_null(), "{v}");
    }

    #[test]
    fn overlay_json_carries_the_cli_badge_hue_for_registered_sources() {
        let mut o = office();
        o.step(T0_MS, 320, 180);
        o.step(T0_MS + 10_000.0, 320, 180);
        let v: serde_json::Value =
            serde_json::from_str(&o.overlay_json().expect("the overlay serializes"))
                .expect("overlay_json is valid JSON");
        let labels = v["labels"].as_array().expect("labels");
        assert!(!labels.is_empty(), "the seated cast produced labels");
        let cc = NORMAL.source.claude_code.to_string();
        assert!(
            labels.iter().any(|l| l["ring"] == cc.as_str()),
            "the markers carry the cc badge hue: {v}"
        );
    }

    #[test]
    fn step_renders_a_frame_of_the_advertised_shape() {
        let mut o = office();
        let (w, h) = (160u32, 96u32);
        o.step(T0_MS, w, h);
        let s = o.scale();
        assert_eq!(
            o.frame_len(),
            (w * s * h * s * 4) as usize,
            "len is w*h*scale²*4"
        );
        let frame = &o.rgba;
        assert!(
            frame.iter().skip(3).step_by(4).all(|&a| a == 255),
            "alpha channel is fully opaque"
        );
        assert!(
            frame.chunks(4).any(|p| p[0] != 0 || p[1] != 0 || p[2] != 0),
            "the office actually painted (not an all-black frame)"
        );
    }

    /// A storm office whose flashes are held on a screen clock the test moves.
    fn storm_on_screen() -> (Office, ManualClock) {
        storm(office())
    }

    fn storm(mut o: Office) -> (Office, ManualClock) {
        o.set_weather(Some("storm".into()));
        let screen = ManualClock::default();
        o.screen = Screen::on(screen.clock());
        (o, screen)
    }

    /// A storm's first strike after [`T0_MS`]: when its phases change, in ms,
    /// the first its start, and when it ends.
    struct Strike {
        changes: Vec<u64>,
        end: u64,
    }

    /// The start is the sky's search; a probe office's own composed phase
    /// confirms it, then finds the changes and the end, forward in time only.
    fn storm_strike() -> Strike {
        use pixtuoid_scene::anim::FULL_TICK_MS;
        const MINUTE_MS: u64 = 60_000;
        let (mut probe, _) = storm_on_screen();
        let start = pixtuoid_scene::sky::first_strike_after(
            pixtuoid_scene::anim::from_epoch_ms(T0_MS),
            probe.conditions().motion,
        )
        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .and_then(|since| u64::try_from(since.as_millis()).ok())
        .expect("the page's sky strikes");
        let mut phase = |ms: u64| {
            probe.step(ms as f64, 160, 96);
            probe
                .session
                .picture()
                .map(|picture| picture.flashes)
                .unwrap_or_default()
        };
        let dark = phase(start - FULL_TICK_MS);
        let (mut was, mut changes) = (phase(start), vec![start]);
        assert!(
            dark == Flashes::default() && was != Flashes::default(),
            "the painted strike opens where the sky's search places it"
        );
        // The flash reads only the floor's beat (`both_painters_paint_one_frame_per_beat`).
        let end = (1..MINUTE_MS / FULL_TICK_MS)
            .map(|n| start + n * FULL_TICK_MS)
            .find(|&ms| {
                let now = phase(ms);
                if now != was {
                    changes.push(ms);
                    was = now;
                }
                now == Flashes::default()
            })
            .expect("a strike ends within a minute");
        Strike { changes, end }
    }

    /// Step `o` to `ms` with its screen clock there too, and say whether the
    /// frame was written.
    fn step_at(o: &mut Office, screen: &ManualClock, ms: u64) -> bool {
        screen.at(SystemTime::UNIX_EPOCH + Duration::from_millis(ms));
        o.step(ms as f64, 160, 96)
    }

    /// A page that draws one still at a time learns from `step` that the
    /// flash hold kept it back, and draws it again once the floor has passed.
    #[test]
    fn step_says_whether_the_hold_kept_its_frame_back() {
        use pixtuoid_scene::anim::PHOTOSENSITIVE_PHASE_MIN_MS as FLOOR_MS;
        let strike = storm_strike();
        let second = strike.changes[1];
        let (mut o, screen) = storm_on_screen();
        assert!(step_at(&mut o, &screen, strike.changes[0] - 2 * FLOOR_MS));
        assert!(step_at(&mut o, &screen, second - FLOOR_MS / 4));
        assert!(!step_at(&mut o, &screen, second), "inside the floor: held");
        assert!(
            step_at(&mut o, &screen, second + FLOOR_MS),
            "past it: written"
        );
    }

    /// Each phase of a strike stays on the page at least the photosensitive
    /// floor at the backdrop's paint gate, its frames landing on a phase's
    /// start or half a frame after: the frame `step` leaves is the one the
    /// page draws. A strike lifts the whole room, so a frame that changes most
    /// of the pixels is a change of phase.
    #[test]
    fn each_strike_phase_holds_the_floor_on_the_page() {
        use pixtuoid_scene::anim::PHOTOSENSITIVE_PHASE_MIN_MS;
        let strike = storm_strike();
        // The page's gate is this one in whole ms: the scene's
        // `the_site_paints_its_offices_at_paint_fps`.
        let frame = pixtuoid_scene::anim::PAINT_FRAME.as_millis() as u64;
        // The dark before has shown the floor, as the gap between strikes sees to.
        let lead = frame * (PHOTOSENSITIVE_PHASE_MIN_MS.div_ceil(frame) + 1);
        for offset in [0, frame / 2] {
            let (mut o, screen) = storm_on_screen();
            let mut now = strike.changes[0] - lead + offset;
            step_at(&mut o, &screen, now);
            let mut shown = o.frame().to_vec();
            let mut changed = Vec::new();
            while now < strike.end + lead {
                now += frame;
                step_at(&mut o, &screen, now);
                let pixels = o.frame().chunks(4).zip(shown.chunks(4));
                if 2 * pixels.filter(|(a, b)| a != b).count() > shown.len() / 4 {
                    changed.push(now);
                }
                shown = o.frame().to_vec();
            }
            assert_eq!(
                changed.len(),
                strike.changes.len(),
                "+{offset} ms: {changed:?}"
            );
            for pair in changed.windows(2) {
                let shown_ms = pair[1] - pair[0];
                assert!(
                    shown_ms >= PHOTOSENSITIVE_PHASE_MIN_MS,
                    "+{offset} ms: a phase shown {shown_ms} ms"
                );
            }
        }
    }

    /// The page's labels are those of the frame it shows: a held frame
    /// keeps the last frame's, however the office moved since.
    #[test]
    fn a_held_frame_keeps_the_labels_of_the_one_shown() {
        use pixtuoid_scene::anim::PHOTOSENSITIVE_PHASE_MIN_MS as FLOOR_MS;
        let strike = storm_strike();
        let second = strike.changes[1];
        let (mut o, screen) = storm_on_screen();
        step_at(&mut o, &screen, strike.changes[0] - 2 * FLOOR_MS);
        step_at(&mut o, &screen, second - FLOOR_MS / 4);
        let labels = |o: &mut Office| {
            let v: serde_json::Value =
                serde_json::from_str(&o.overlay_json().expect("the overlay serializes"))
                    .expect("overlay_json is valid JSON");
            v["labels"].as_array().expect("labels").len()
        };
        let shown = labels(&mut o);
        assert!(shown > 0, "premise: the cast is on the page");
        let before = o.frame().to_vec();
        o.scene.agents.clear();
        step_at(&mut o, &screen, second);
        assert!(o.frame() == before.as_slice(), "premise: held");
        assert_eq!(labels(&mut o), shown);
    }

    /// A canvas shrunk too small for the office and grown back inside a
    /// strike phase's floor gets a frame its size: the backdrop it showed
    /// flashed nothing, so the frame after it is a new shape's, never held.
    #[test]
    fn a_canvas_grown_back_from_too_small_is_never_held() {
        use pixtuoid_scene::anim::PHOTOSENSITIVE_PHASE_MIN_MS as FLOOR_MS;
        let strike = storm_strike();
        let [first, second] = [strike.changes[0], strike.changes[1]];
        let (mut o, screen) = storm_on_screen();
        step_at(&mut o, &screen, first - 2 * FLOOR_MS);
        step_at(&mut o, &screen, second - FLOOR_MS / 4);
        screen.at(SystemTime::UNIX_EPOCH + Duration::from_millis(second - FLOOR_MS / 8));
        let s = o.scale() as usize;
        o.step((second - FLOOR_MS / 8) as f64, 8, 8);
        assert_eq!(o.frame_len(), 8 * s * 8 * s * 4, "premise: the backdrop");
        screen.at(SystemTime::UNIX_EPOCH + Duration::from_millis(second));
        o.step(second as f64, 160, 96);
        assert_eq!(o.frame_len(), 160 * s * 96 * s * 4);
    }

    /// A phase holds the floor from when its frame is written, not from the
    /// instant `step` is handed: after a slow step, the next phase waits for
    /// the floor to pass on the screen clock, though the page's own clock says
    /// it has.
    #[test]
    fn a_slow_steps_phase_holds_the_floor_from_when_it_lands() {
        use pixtuoid_scene::anim::PHOTOSENSITIVE_PHASE_MIN_MS as FLOOR_MS;
        const SLOW_MS: u64 = 60;
        let strike = storm_strike();
        let [first, second] = [strike.changes[0], strike.changes[1]];
        let (mut o, screen) = storm_on_screen();
        step_at(&mut o, &screen, first - 2 * FLOOR_MS);
        screen.at(SystemTime::UNIX_EPOCH + Duration::from_millis(first + SLOW_MS));
        o.step(first as f64, 160, 96);
        let shown = o.frame().to_vec();
        assert!(second - first >= FLOOR_MS, "the page's clock says it has");
        step_at(&mut o, &screen, second);
        assert!(o.frame() == shown.as_slice(), "held");
        step_at(&mut o, &screen, first + SLOW_MS + FLOOR_MS);
        assert!(o.frame() != shown.as_slice(), "shown once the floor has");
    }

    /// A paused page steps at one frozen instant, to repaint a resized canvas;
    /// a hold that instant lands inside still runs out on the screen clock, so
    /// the held frame goes out.
    #[test]
    fn a_pause_inside_a_hold_never_wedges_the_page() {
        use pixtuoid_scene::anim::PHOTOSENSITIVE_PHASE_MIN_MS as FLOOR_MS;
        let next = storm_strike().changes[1];
        let (mut o, screen) = storm_on_screen();
        step_at(&mut o, &screen, next - 1);
        let shown = o.frame().to_vec();
        step_at(&mut o, &screen, next);
        assert!(o.frame() == shown.as_slice(), "held");
        screen.advance(Duration::from_millis(FLOOR_MS));
        o.step(next as f64, 160, 96);
        assert!(
            o.frame() != shown.as_slice(),
            "the paused frame went out once the hold ran out"
        );
    }

    /// A still anchored inside a strike is the frame a page shows once the
    /// strike has passed, though its two steps run back to back.
    #[test]
    fn a_still_anchored_in_a_strike_is_the_frame_the_page_shows_after_it() {
        let strike = storm_strike();
        let (t0, at) = (strike.changes[0], strike.end);
        let (mut page, screen) = storm(opened(Office::new(SEED, false)));
        step_at(&mut page, &screen, t0);
        let anchor = page.frame().to_vec();
        step_at(&mut page, &screen, at);
        assert!(
            page.frame() != anchor.as_slice(),
            "premise: the page moved on"
        );
        let still = Office::still(
            SEED,
            Some("storm".into()),
            t0 as f64,
            (at - t0) as f64,
            160,
            96,
        )
        .expect("the bundled pack parses");
        assert!(still.frame() == page.frame());
    }

    #[test]
    fn resize_reshapes_the_frame_and_a_tiny_canvas_never_panics() {
        let mut o = office();
        let s = o.scale() as usize;
        o.step(T0_MS, 320, 180);
        assert_eq!(o.frame_len(), 320 * s * 180 * s * 4);
        o.step(T0_MS + 100.0, 480, 270);
        assert_eq!(o.frame_len(), 480 * s * 270 * s * 4);
        // Too small for any layout: render early-returns, still a valid frame.
        o.step(T0_MS + 200.0, 8, 8);
        assert_eq!(o.frame_len(), 8 * s * 8 * s * 4);
        let bg = NORMAL.surface.bg_fallback;
        assert!(
            o.frame()
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [bg.r, bg.g, bg.b, 255]),
            "the theme's background"
        );
    }

    /// The browser upscales the frame, so the office renders at the bundled
    /// art's own density.
    #[test]
    fn the_office_renders_at_the_arts_own_density() {
        let density = load_bundled_pack()
            .expect("the bundled pack parses")
            .max_density_variant()
            .get();
        assert_eq!(office().scale(), u32::from(density));
    }

    /// `hero_still` sizes its PNG by `frame_size`: each axis the units `step`
    /// lays out, at most what the buffer's u16 holds and at least one.
    #[test]
    fn frame_size_is_the_frame_step_renders() {
        let mut o = office();
        let s = u16::try_from(o.scale()).expect("a u16 scale");
        assert_eq!(o.frame_size(160, 96), (160 * s, 96 * s));
        assert_eq!(o.frame_size(u32::MAX, 0), ((u16::MAX / s) * s, s));
        o.step(T0_MS, 160, 96);
        let (fw, fh) = o.frame_size(160, 96);
        assert_eq!(o.frame_len(), usize::from(fw) * usize::from(fh) * 4);
    }

    #[test]
    fn the_cast_stays_bounded_across_a_wrap() {
        let mut o = office();
        let step_ms = 5_000u64;
        let total = LOOP_MS + LOOP_MS / 2;
        let mut t = 0u64;
        while t <= total {
            o.step(T0_MS + t as f64, 160, 96);
            t += step_ms;
        }
        assert!(
            (8..=11).contains(&o.scene.agents.len()),
            "cast bounded across the wrap, got {}",
            o.scene.agents.len()
        );
    }

    #[test]
    fn overlay_json_before_first_step_is_empty_but_valid() {
        let mut o = office();
        let v: serde_json::Value =
            serde_json::from_str(&o.overlay_json().expect("the overlay serializes"))
                .expect("valid JSON");
        assert!(v["labels"].as_array().unwrap().is_empty());
        assert!(v["board"].is_null());
    }

    #[test]
    fn the_sign_counts_the_cast_through_the_real_reducer() {
        let mut o = office();
        o.step(T0_MS, 288, 180);
        o.step(T0_MS + 1_000.0, 288, 180);
        let overlay: serde_json::Value =
            serde_json::from_str(&o.overlay_json().expect("the overlay serializes"))
                .expect("overlay_json is valid JSON");
        let context = overlay["board"]["context"].as_array().expect("a row");
        let row: String = (context.iter())
            .map(|segment| segment["text"].as_str().expect("text"))
            .collect();
        assert!(row.contains("1.2M tokens"), "{row:?}");
    }

    #[test]
    fn overlay_json_exports_a_board_and_a_label_per_visible_agent() {
        let mut o = office();
        // Poster-sized canvas, driven to mid-loop, so several agents are seated.
        let mut t = 0u64;
        while t <= LOOP_MS / 2 {
            o.step(T0_MS + t as f64, 288, 180);
            t += 5_000;
        }
        assert!(
            !o.scene.agents.is_empty(),
            "the hero script populated the office"
        );

        let json = o.overlay_json().expect("the overlay serializes");
        let v: serde_json::Value = serde_json::from_str(&json).expect("overlay_json is valid JSON");

        let board = &v["board"];
        assert_eq!(
            board["brand"]["text"].as_str().unwrap(),
            pixtuoid_scene::neon_sign::BOARD_BRAND
        );
        assert_eq!(board["star"]["text"].as_str().unwrap(), "\u{2605} Star");
        assert!(board["mood"].is_array() && board["context"].is_array());
        // A lamp is flagged beside its glyph, so the site draws the lamp.
        let lamps = board["mood"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["lamp"] == true)
            .count();
        assert!(lamps > 0, "{board}");
        assert_eq!(
            board["rect"]["w"].as_u64().unwrap(),
            u64::from(pixtuoid_scene::layout::NEON_PANEL_INNER_W)
        );
        assert_eq!(
            board["rect"]["h"].as_u64().unwrap(),
            u64::from(pixtuoid_scene::layout::NEON_PANEL_INNER_H)
        );
        assert!(board["brand"]["color"].as_str().unwrap().starts_with('#'));

        let labels = v["labels"].as_array().unwrap();
        assert!(!labels.is_empty(), "visible agents produce badges");
    }

    /// Every badge the frame drew reaches the site, in its text and inks, and
    /// hangs at its anchor: the site centres each span on `x`.
    #[test]
    fn overlay_json_carries_every_badge_at_its_anchor() {
        let mut o = office();
        let mut t = 0u64;
        while t <= LOOP_MS / 2 {
            o.step(T0_MS + t as f64, 288, 180);
            t += 5_000;
        }
        let v: serde_json::Value =
            serde_json::from_str(&o.overlay_json().expect("the overlay serializes"))
                .expect("overlay_json is valid JSON");
        let got: Vec<serde_json::Value> = v["labels"].as_array().expect("labels").clone();
        let want: Vec<serde_json::Value> = o
            .session
            .picture()
            .and_then(|picture| picture.text)
            .map_or(&[][..], |text| text.badges)
            .iter()
            .map(|b| {
                serde_json::json!({
                    "x": b.at.x,
                    "y": b.at.y,
                    "text": b.name.text(),
                    "ring": b.marker.to_string(),
                    "ink": b.name.ink.to_string(),
                    "plate": b.plate.to_string(),
                })
            })
            .collect();
        assert!(!want.is_empty(), "premise: agents are drawn");
        assert_eq!(got, want);
        let pixtuoid_scene::display::PlateInsets { rim, ring_w, gap } =
            pixtuoid_scene::display::BADGE_INSETS;
        assert_eq!(
            v["badge_insets"],
            serde_json::json!({ "rim": rim, "ring_w": ring_w, "gap": gap }),
            "the site frames each label as the office does"
        );
    }

    #[test]
    fn overlay_json_colors_track_set_theme() {
        let mut o = office();
        o.step(T0_MS, 288, 180);
        let normal: serde_json::Value =
            serde_json::from_str(&o.overlay_json().expect("the overlay serializes")).unwrap();
        o.set_theme("cyberpunk");
        o.step(T0_MS + 100.0, 288, 180);
        let cyber: serde_json::Value =
            serde_json::from_str(&o.overlay_json().expect("the overlay serializes")).unwrap();
        assert_ne!(
            normal["board"]["brand"]["color"], cyber["board"]["brand"]["color"],
            "the brand hue differs between normal and cyberpunk"
        );
    }

    #[test]
    fn a_long_hidden_tab_resumes_a_coherent_office() {
        let mut o = office();
        o.step(T0_MS, 160, 96);
        // 10 simulated minutes of a hidden tab.
        let gap = 10 * 60 * 1_000u64;
        o.step(T0_MS + gap as f64, 160, 96);
        assert!(
            (8..=11).contains(&o.scene.agents.len()),
            "office coherent after the gap, got {}",
            o.scene.agents.len()
        );
    }

    #[test]
    fn exited_agents_render_state_is_evicted_so_loop_two_walks_dont_teleport() {
        // The door-traffic cast ids RECUR next loop; a stale entry/exit leg gates
        // on `is_none()`, so a leftover would skip the new walk-in.
        let mut o = office();
        let mut t = 0u64;
        while t <= 60_000 {
            o.step(T0_MS + t as f64, 160, 96);
            t += 1_000;
        }
        assert!(
            o.scene.agents.contains_key(&cast_id(5))
                && o.session.floor().ctx.walks.contains_key(&cast_id(5)),
            "agent 5 must be live with walk state mid-loop (positive control)"
        );
        // Past agent 5's SessionEnd + the exit grace + sweep.
        while t <= 115_000 {
            o.step(T0_MS + t as f64, 160, 96);
            t += 1_000;
        }
        assert!(
            !o.scene.agents.contains_key(&cast_id(5)),
            "agent 5 exited and was GC'd"
        );
        assert!(
            !o.session.floor().ctx.walks.contains_key(&cast_id(5)),
            "agent 5's walk state was evicted with its slot"
        );
        assert!(
            !o.session.office.coffee.map().contains_key(&cast_id(5)),
            "agent 5's coffee state was evicted with its slot"
        );
    }

    #[test]
    fn the_journey_walks_one_agent_in_through_its_read_and_out() {
        let mut o = opened(Office::journey(SEED));
        let mut t = T0_MS;
        o.step(t, 160, 96);
        t += 60_000.0;
        o.step(t, 160, 96);
        assert!(o.scene.agents.is_empty(), "it plays nothing on its own");
        let lines = Office::journey_lines();
        let mut landed = Vec::new();
        for line in &lines {
            t += 1_000.0;
            o.step(t, 160, 96);
            let json = o
                .land_hook(line, pixtuoid_scene::anim::from_epoch_ms(t))
                .expect("a recorded line lands");
            landed.push(serde_json::from_str::<serde_json::Value>(&json).expect("JSON"));
        }
        let kinds = |l: &serde_json::Value| {
            l["events"]
                .as_array()
                .expect("events")
                .iter()
                .filter_map(|e| e.as_object()?.keys().next().cloned())
                .collect::<Vec<_>>()
        };
        assert_eq!(landed.len(), 4, "the recording's four hooks");
        assert!(kinds(&landed[0]).contains(&"SessionStart".to_owned()));
        assert!(kinds(&landed[1]).contains(&"ToolUseStart".to_owned()));
        assert!(kinds(&landed[2]).contains(&"ToolUseEnd".to_owned()));
        assert!(kinds(&landed[3]).contains(&"SessionEnd".to_owned()));
        for l in &landed {
            assert_eq!(
                l["stamps"],
                serde_json::json!([FORWARDED_AT_STAMP, SOURCE_STAMP, PID_STAMP]),
                "the keys the shim added to Claude Code's line"
            );
        }
        let state = |l: &serde_json::Value| l["agents"][0]["state"].clone();
        assert_eq!(state(&landed[0]), serde_json::json!("Idle"));
        for l in &landed[..3] {
            assert!(
                !l["agents"][0]["desk"].is_null(),
                "the session sits at a desk: {l}"
            );
        }
        assert_eq!(
            state(&landed[1])["Running"]["item"]["kind"],
            serde_json::json!("Read")
        );
        assert!(
            landed[3]["agents"][0]["exiting_at"].is_object(),
            "an ended session walks out"
        );
        // The page wraps back to the first hook a jump after the last, and its still there sweeps
        // the ended session. Leave that still out: the line's own landing must sweep it, so it
        // walks in afresh rather than revived where it stood.
        t += Office::journey_jump_ms();
        let mut again = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                t += 1_000.0;
                o.step(t, 160, 96);
            }
            let json = o
                .land_hook(line, pixtuoid_scene::anim::from_epoch_ms(t))
                .expect("a recorded line lands again");
            again.push(serde_json::from_str::<serde_json::Value>(&json).expect("JSON"));
        }
        assert_eq!(
            landed[3]["agents"][0]["tool_call_count"],
            serde_json::json!(1),
            "the ended session made its one read"
        );
        assert_eq!(
            again[0]["agents"].as_array().map(Vec::len),
            Some(1),
            "the ended session was swept"
        );
        assert_eq!(
            again[0]["agents"][0]["tool_call_count"],
            serde_json::json!(0),
            "a fresh slot, not the ended one revived with its read"
        );
        assert_eq!(
            state(&again[0]),
            serde_json::json!("Idle"),
            "it walks in again"
        );
        assert_eq!(
            state(&again[1])["Running"]["item"]["kind"],
            serde_json::json!("Read"),
            "and reads again"
        );
        assert!(again[3]["agents"][0]["exiting_at"].is_object());
        // The page's still a jump after the last hook is what empties the office there.
        o.step(t + Office::journey_jump_ms(), 160, 96);
        assert!(
            o.scene.agents.is_empty(),
            "the still after the last hook sweeps the ended session"
        );
    }

    #[test]
    fn lobster_presence_follows_the_scripted_loop_through_the_real_state_machine() {
        use pixtuoid_core::state::DaemonState;
        let mut o = office();
        let gw = hero_gateway();
        let lobster = |o: &Office| {
            o.scene
                .daemon(gw.source(), gw.instance())
                .map(|p| p.display_state())
        };
        o.step(T0_MS, 160, 96);
        o.step(T0_MS + 10_000.0, 160, 96);
        assert!(lobster(&o).is_none(), "no lobster before 25s");
        o.step(T0_MS + 30_000.0, 160, 96);
        assert_eq!(lobster(&o), Some(DaemonState::Idle));
        o.step(T0_MS + 45_000.0, 160, 96);
        assert_eq!(lobster(&o), Some(DaemonState::Running));
        assert_eq!(
            o.scene
                .daemon(gw.source(), gw.instance())
                .map(|p| p.in_flight_turns.len()),
            Some(1)
        );
        o.step(T0_MS + 100_000.0, 160, 96);
        assert_eq!(lobster(&o), Some(DaemonState::Idle));
        // Down ≠ absent — the leave animation anchors on it.
        o.step(T0_MS + 115_000.0, 160, 96);
        assert_eq!(lobster(&o), Some(DaemonState::Down));
        o.step(T0_MS + 121_000.0, 160, 96);
        assert_eq!(
            lobster(&o),
            None,
            "a walked-out gateway must go ABSENT, not linger Down to the loop wrap"
        );
        let wrap30 = T0_MS + LOOP_MS as f64 + 30_000.0;
        o.step(wrap30, 160, 96);
        assert_eq!(lobster(&o), Some(DaemonState::Idle));
    }

    #[test]
    fn hire_walks_in_works_and_leaves_without_replaying_on_wrap() {
        let mut o = office();
        assert!(!o.hire(), "hire before the first step is refused");
        assert!(
            o.hires.pending.is_empty(),
            "hire before the first step is ignored"
        );

        o.step(T0_MS, 160, 96);
        o.step(T0_MS + 30_000.0, 160, 96);
        let baseline = o.scene.agents.len();
        assert!(o.hire(), "the hire is admitted");
        o.step(T0_MS + 31_000.0, 160, 96);
        assert_eq!(o.scene.agents.len(), baseline + 1, "the hire walked in");
        o.step(T0_MS + 80_000.0, 160, 96);
        assert_eq!(o.scene.agents.len(), baseline + 1);
        // Past SessionEnd + exit grace + GC, and across the loop wrap.
        let after = T0_MS + 31_000.0 + HIRE_STAY.as_millis() as f64 + 20_000.0 + LOOP_MS as f64;
        o.step(after, 160, 96);
        assert_eq!(hires_alive(&o), 0, "the hire left and never replays");
    }

    /// An unseated agent walking out leaves the free desk to a hire.
    #[test]
    fn a_hire_takes_the_desk_an_unseated_leaver_never_will() {
        let t0 = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let mut desks = [0; pixtuoid_core::state::MAX_FLOORS];
        desks[0] = 1;
        let mut scene = SceneState::new(desks);
        let mut r = Reducer::new();
        let [seated, leaver] = ["seated", "leaver"].map(|s| AgentId::from_parts("claude-code", s));
        for (agent_id, session) in [(seated, "seated"), (leaver, "leaver")] {
            let start = AgentEvent::SessionStart {
                agent_id,
                source: "claude-code".into(),
                session_id: session.into(),
                cwd: "/repo".into(),
                parent_id: None,
            };
            r.apply(&mut scene, start, t0, Transport::Hook);
        }
        let end = AgentEvent::SessionEnd {
            agent_id: leaver,
            as_child: false,
        };
        r.apply(&mut scene, end, t0, Transport::Hook);
        desks[0] = 2;
        scene.set_capacities(desks, t0);
        assert_eq!(scene.agents[&leaver].desk, None, "premise: walking out");

        assert!(VisitorHires::default().try_hire(t0, &scene));
    }

    #[test]
    fn frame_exposes_the_same_bytes_as_the_ptr_len_contract() {
        let mut o = office();
        o.step(T0_MS, 160, 96);
        assert_eq!(o.frame().len(), o.frame_len());
        assert_eq!(o.frame().as_ptr(), o.frame_ptr());
    }

    #[test]
    fn capacity_tracks_the_canvas_layout_so_no_agent_is_stranded_unpainted() {
        use pixtuoid_scene::layout::SceneLayout;
        // This width at the site's target height seats the full cast plus at
        // least one spare. The free-desk count is DERIVED, not a size
        // literal — the density pass re-tunes desks-per-floor out from under a literal.
        let (w, h) = (192u32, FRAMING_UNITS_H);
        let mut o = office();
        let mut t = 0u64;
        while t <= 30_000 {
            o.step(T0_MS + t as f64, w, h);
            t += 1_000;
        }
        let free = o.scene.total_capacity() - o.scene.agents.len();
        assert!(free >= 1, "the layout must leave a spare desk for a hire");
        let clicks = free.min(VisitorHires::MAX_LIVE) + 1;
        let admitted: Vec<bool> = (0..clicks).map(|_| o.hire()).collect();
        assert!(
            admitted[..clicks - 1].iter().all(|&ok| ok),
            "every free desk (capped by MAX_LIVE) seats a click: {admitted:?}"
        );
        assert!(
            !admitted[clicks - 1],
            "the click past exhaustion is refused outright: {admitted:?}"
        );
        o.step(T0_MS + 32_000.0, w, h);
        let picture = o.session.picture().expect("the portrait buffer lays out");
        let layout = picture.hits.layout();
        let viewport = pixtuoid_scene::layout::Viewport::full(w as u16, h as u16);
        assert_eq!(
            layout.walkable,
            SceneLayout::compute(viewport, None, u64::from(SEED))
                .expect("the portrait buffer lays out")
                .walkable,
            "the hero draws its own variant"
        );
        assert_eq!(
            o.scene.total_capacity(),
            layout.home_desks.len(),
            "reducer capacity derives from the SAME layout the canvas renders"
        );
        for a in o.scene.agents.values() {
            assert!(
                a.desk
                    .is_some_and(|desk| layout.home_desk(desk.index).is_some()),
                "agent {:?} at {:?} has no paintable anchor in the canvas layout",
                a.agent_id,
                a.desk
            );
        }
        assert_eq!(
            o.hires.ids.len(),
            free.min(VisitorHires::MAX_LIVE),
            "hires the office can't seat are refused, not admitted-invisible"
        );
    }

    #[test]
    fn a_phone_narrow_office_the_cast_fills_refuses_hires_outright() {
        let (w, h) = (96u32, 130u32);
        let mut o = office();
        let mut t = 0u64;
        while t <= 30_000 {
            o.step(T0_MS + t as f64, w, h);
            t += 1_000;
        }
        assert!(
            o.scene.total_capacity() <= CAST_LEN,
            "premise: this width seats no more than the cast"
        );
        assert_eq!(
            o.scene.agents.values().filter(|a| a.desk.is_some()).count(),
            o.scene.total_capacity(),
            "the cast fills every desk the narrow canvas lays out"
        );
        assert!(!o.hire(), "no free desk: the hire click is refused");
    }

    #[test]
    fn hire_cap_holds_under_click_spam() {
        // A roomy canvas: this exercises the MAX_LIVE cap, not desk exhaustion.
        let mut o = office();
        o.step(T0_MS, 320, 180);
        o.step(T0_MS + 30_000.0, 320, 180);
        let admitted: Vec<bool> = (0..10).map(|_| o.hire()).collect();
        assert_eq!(
            admitted.iter().filter(|&&ok| ok).count(),
            VisitorHires::MAX_LIVE,
            "only the first MAX_LIVE clicks are admitted; click spam past it is refused"
        );
        o.step(T0_MS + 32_000.0, 320, 180);
        assert_eq!(
            hires_alive(&o),
            VisitorHires::MAX_LIVE,
            "click spam caps at the limit"
        );
        assert!(!o.hire(), "a post-burst click must not overshoot the cap");
        o.step(T0_MS + 33_000.0, 320, 180);
        assert_eq!(
            hires_alive(&o),
            VisitorHires::MAX_LIVE,
            "a post-burst click must not overshoot the cap"
        );
    }

    #[test]
    fn hire_after_the_stay_ends_re_admits_past_the_cap() {
        let mut o = office();
        o.step(T0_MS, 320, 180);
        o.step(T0_MS + 30_000.0, 320, 180);
        let admitted: Vec<bool> = (0..VisitorHires::MAX_LIVE).map(|_| o.hire()).collect();
        assert!(
            admitted.iter().all(|&ok| ok),
            "the first MAX_LIVE clicks all seat"
        );
        assert!(
            !o.hire(),
            "a click past the cap is refused while the first MAX_LIVE are live"
        );
        o.step(T0_MS + 32_000.0, 320, 180);

        assert_eq!(hires_alive(&o), VisitorHires::MAX_LIVE);

        // Past the stay + exit grace + GC sweep.
        let after_stay = T0_MS + 32_000.0 + HIRE_STAY.as_millis() as f64 + 20_000.0;
        o.step(after_stay, 320, 180);
        assert_eq!(hires_alive(&o), 0, "the earlier hires left the office");

        assert!(
            o.hire(),
            "the cap frees up once the earlier hires pruned out"
        );
        o.step(after_stay + 1_000.0, 320, 180);
        assert_eq!(hires_alive(&o), 1, "the re-admitted hire walked in");
    }

    #[test]
    fn set_weather_forces_that_weather_and_two_offices_dont_fight() {
        let mut storm = Office::new(1, false).unwrap();
        storm.set_weather(Some("storm".into()));
        storm.step(T0_MS, 160, 96);
        let storm_frame = storm.frame().to_vec();

        let mut clear = Office::new(1, false).unwrap();
        clear.set_weather(Some("clear".into()));
        clear.step(T0_MS, 160, 96);
        let clear_frame = clear.frame().to_vec();
        assert_ne!(storm_frame, clear_frame, "storm vs clear must differ");

        storm.step(T0_MS, 160, 96);
        assert_eq!(
            storm.frame(),
            &storm_frame[..],
            "storm office must keep its own weather after another office stepped"
        );

        let mut typo = Office::new(1, false).unwrap();
        typo.set_weather(Some("stormy".into()));
        typo.step(T0_MS, 160, 96);
        let typo_frame = typo.frame().to_vec();

        let mut unforced = Office::new(1, false).unwrap();
        unforced.step(T0_MS, 160, 96);
        // `assert!` over the slices, not `assert_eq!`: a mismatch would otherwise
        // dump two whole frames into the failure output.
        assert!(
            typo_frame == unforced.frame(),
            "an unknown weather name must render the clock-based cycle"
        );
    }

    /// An office's rain sounds follow its own weather, whatever another
    /// office stepped since.
    #[test]
    fn an_offices_rain_follows_its_own_weather_after_another_steps() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_millis(T0_MS as u64);
        let rain = |o: &mut Office| {
            let conditions = o.conditions();
            o.session.audio_frame(&o.scene, conditions, now).stems
        };
        let mut storm = Office::new(1, false).unwrap();
        storm.set_weather(Some("storm".into()));
        storm.step(T0_MS, 160, 96);
        let alone = rain(&mut storm);

        let mut clear = Office::new(1, false).unwrap();
        clear.set_weather(Some("clear".into()));
        clear.step(T0_MS, 160, 96);
        assert_ne!(rain(&mut clear), alone, "storm vs clear must sound apart");
        assert_eq!(
            rain(&mut storm),
            alone,
            "the storm office keeps its own rain after the clear one stepped"
        );
    }

    #[test]
    fn set_theme_recolors_and_unknown_is_noop() {
        let mut a = Office::new(2, false).unwrap();
        a.step(T0_MS, 160, 96);
        let normal = a.frame().to_vec();

        a.set_theme("cyberpunk");
        a.step(T0_MS, 160, 96);
        assert_ne!(
            a.frame(),
            &normal[..],
            "cyberpunk must repaint the office differently from normal"
        );

        a.set_theme("nonsense");
        let before = a.frame().to_vec();
        a.step(T0_MS, 160, 96);
        assert_eq!(a.frame(), &before[..], "unknown theme is a no-op");
    }

    #[test]
    fn is_day_matches_the_engine_sun_window() {
        let o = office();
        assert!(!o.is_day(4.9), "pre-dawn is night");
        assert!(o.is_day(5.0), "sunrise is day");
        assert!(o.is_day(12.0), "noon is day");
        assert!(o.is_day(19.9), "just before sunset is day");
        assert!(!o.is_day(20.0), "sunset flips to night");
        assert!(!o.is_day(23.0), "late night is night");
    }
}
