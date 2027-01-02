//! A `WebAudioDriver` that runs the SAME `pixtuoid_scene::audio` mixer the
//! native rodio thread runs, but instead of writing to a device it RECORDS the
//! sink commands each tick for the site's WebAudio glue to flush.
//!
//! Time is a PARAMETER (`now_ms` from JS): the driver never reads a clock, and
//! a tick makes up at most [`MAX_DT_S`] of it, or [`HIDDEN_TICK`] on a hidden
//! page, so a page back from a sleep doesn't replay a keystroke backlog.

use std::sync::Arc;
use std::time::Duration;

use pixtuoid_scene::audio::bank::{AssetBank, Synthesis};
use pixtuoid_scene::audio::mixer::LoopStem;
use pixtuoid_scene::audio::{AudioEngine, AudioFrame, MAX_DT_S, MusicCmd, OneShotPool, PlayCmd};
use serde::Serialize;

/// How often a hidden page ticks the sound: WebKit holds its timers to a second
/// (<https://github.com/WebKit/WebKit/blob/d8e21fca1191590f19ad135448892b63e175a221/Source/WebCore/page/DOMTimer.h#L54>)
/// even while it plays
/// (<https://github.com/WebKit/WebKit/blob/d8e21fca1191590f19ad135448892b63e175a221/Source/WebCore/page/Page.cpp#L3487-L3493>).
pub(crate) const HIDDEN_TICK: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub(crate) struct WebAudioDriver {
    synthesis: Synthesis,
    bank: Option<AssetBank>,
    rain: Option<Arc<Vec<f32>>>,

    engine: AudioEngine,
    last_ms: Option<f64>,
}

impl WebAudioDriver {
    /// Master is fixed 1.0: the web has no volume UI — mute = JS suspending the
    /// AudioContext, so the mixer always runs unmuted.
    pub(crate) fn new() -> Self {
        Self {
            synthesis: Synthesis::new(),
            bank: None,
            rain: None,
            engine: AudioEngine::new(1.0),
            last_ms: None,
        }
    }

    /// Build ONE synthesis piece (bank → rain, the [`Synthesis`] order),
    /// returning the pieces REMAINING.
    pub(crate) fn warmup_step(&mut self) -> u32 {
        if self.bank.is_none() {
            self.bank = Some(self.synthesis.assets());
        } else if self.rain.is_none() {
            self.rain = Some(self.synthesis.rain());
        }
        u32::from(self.bank.is_none()) + u32::from(self.rain.is_none())
    }

    pub(crate) fn is_ready(&self) -> bool {
        self.bank.is_some() && self.rain.is_some()
    }

    /// `now_ms` is the site's PAUSE-SHIFTED clock, so pause freezes the sound
    /// coherently.
    pub(crate) fn tick(&mut self, now_ms: f64, hidden: bool, frame: AudioFrame) -> Tick {
        // More on a shown page would sound over its next ticks.
        let most_s = if hidden {
            HIDDEN_TICK.as_secs_f32()
        } else {
            MAX_DT_S
        };
        let elapsed_s = (self.last_ms.replace(now_ms))
            .map_or(0.0, |prev| ((now_ms - prev) / 1000.0) as f32)
            .clamp(0.0, most_s);
        // The engine takes at most `MAX_DT_S` a step.
        let steps = (elapsed_s / MAX_DT_S).ceil().max(1.0);
        let dt = elapsed_s / steps;
        let mut frame = Some(frame);
        let mut tick = Tick::default();
        for step in 0..steps as u16 {
            let cmd = self.engine.tick(dt, frame.take());
            let after_s = f32::from(step) * dt;
            tick.plays
                .extend(cmd.plays.into_iter().map(|play| (play, after_s)));
            tick.gains = cmd.gains;
            tick.music = cmd.music;
        }
        tick
    }

    /// JS reads this zero-copy, so it must re-read after any wasm call that
    /// may `memory.grow`.
    pub(crate) fn loop_buffer(&self, idx: usize) -> &[f32] {
        match LoopStem::ALL.get(idx) {
            Some(LoopStem::Rain) => self.rain.as_deref().map(Vec::as_slice).unwrap_or(&[]),
            None => &[],
        }
    }

    /// MUST return empty for any `index` past the pool's end: the JS discovery
    /// loop grows until the first empty slot, so an unbounded non-empty would
    /// spin the site's office host forever.
    pub(crate) fn oneshot_buffer(&self, pool: OneShotPool, index: usize) -> &[f32] {
        let Some(bank) = &self.bank else {
            return &[];
        };
        bank.get(pool, index).map_or(&[], |a| a.as_slice())
    }
}

/// What a page's tick plays: the gains and music its last engine step left, and
/// every step's one-shots, each with the seconds after the tick it starts at.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Tick {
    gains: [f32; LoopStem::ALL.len()],
    plays: Vec<(PlayCmd, f32)>,
    music: Option<MusicCmd>,
}

/// A [`Tick`] as the site's WebAudio glue reads it
/// ([`Office::audio_tick`](crate::Office::audio_tick)).
#[derive(Serialize)]
struct Commands {
    gains: [f32; LoopStem::ALL.len()],
    plays: Vec<(u8, usize, f32, f32)>,
    music: Option<Music>,
}

#[derive(Serialize)]
struct Music {
    controls: [f32; 3],
    gain: f32,
}

pub(crate) fn commands_json(tick: &Tick) -> serde_json::Result<String> {
    let commands = Commands {
        gains: tick.gains,
        plays: (tick.plays.iter())
            .map(|(p, after_s)| (p.pool.wire(), p.index, p.gain, *after_s))
            .collect(),
        music: tick.music.map(|m| Music {
            controls: pixtuoid_scene::audio::controls_wire(m.controls),
            gain: m.gain,
        }),
    };
    serde_json::to_string(&commands)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pixtuoid_scene::anim::PAINT_FRAME;
    use pixtuoid_scene::audio::bank::{DROP_POOL, KEYSTROKE_POOL};
    use pixtuoid_scene::audio::{Controls, bank, controls_from_wire};

    /// The index of `stem` in a tick's `gains` and the loop wire.
    fn at(stem: LoopStem) -> usize {
        LoopStem::ALL
            .iter()
            .position(|s| *s == stem)
            .expect("every stem is in ALL")
    }

    /// A running office in the rain: every loop stem and the typing above zero.
    fn running_rainy() -> AudioFrame {
        AudioFrame {
            stems: pixtuoid_scene::audio::stem_levels(
                &pixtuoid_scene::tally::StateCounts {
                    running: 3,
                    requires_action: 0,
                    idle: 0,
                    exiting: 0,
                    total: 3,
                },
                0.5,
            ),
            events: Vec::new(),
            music: Controls::default().with_daylight(0.0),
        }
    }

    #[test]
    fn warmup_draws_in_the_synthesis_order() {
        let mut d = WebAudioDriver::new();
        while d.warmup_step() > 0 {}
        assert!(d.is_ready());

        let mut want = bank::Synthesis::new();
        let assets = want.assets();
        let rain = want.rain();

        for pool in OneShotPool::ALL {
            let mut index = 0;
            while let Some(buf) = assets.get(pool, index) {
                assert_eq!(
                    d.oneshot_buffer(pool, index),
                    buf.as_slice(),
                    "{pool:?} {index}"
                );
                index += 1;
            }
        }
        assert_eq!(d.loop_buffer(at(LoopStem::Rain)), rain.as_slice());
    }

    #[test]
    fn every_oneshot_pool_has_a_finite_end_the_js_discovery_loop_can_find() {
        let mut d = WebAudioDriver::new();
        while d.warmup_step() > 0 {}
        for (pool, size) in ONESHOT_POOL_SIZES {
            for j in 0..size {
                assert!(
                    !d.oneshot_buffer(pool, j).is_empty(),
                    "{pool:?}[{j}] present"
                );
            }
            assert!(
                d.oneshot_buffer(pool, size).is_empty(),
                "{pool:?}[{size}] must be EMPTY — the discovery-loop terminator"
            );
        }
    }

    #[test]
    fn commands_json_is_parseable_and_pool_wire_round_trips() {
        let keystroke = PlayCmd {
            pool: OneShotPool::Keystroke,
            index: 7,
            gain: 0.12,
        };
        let printer = PlayCmd {
            pool: OneShotPool::PrinterWhir,
            index: 0,
            gain: 0.5,
        };
        let cmd = Tick {
            gains: [0.35; LoopStem::ALL.len()],
            plays: vec![(keystroke, 0.25), (printer, 0.0)],
            music: Some(MusicCmd {
                controls: Controls::default()
                    .with_daylight(0.25)
                    .with_intensity(1.0)
                    .with_rain(0.5),
                gain: 0.75,
            }),
        };
        let json = commands_json(&cmd).expect("the commands serialize");
        let v: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert_eq!(v["music"]["gain"], 0.75);
        let wire: Vec<f32> =
            serde_json::from_value(v["music"]["controls"].clone()).expect("floats");
        assert_eq!(
            controls_from_wire(&wire),
            cmd.music.map(|m| m.controls),
            "the worker hands back what the wire carried"
        );
        let silent: serde_json::Value =
            serde_json::from_str(&commands_json(&Tick::default()).expect("the commands serialize"))
                .expect("valid JSON");
        assert!(silent["music"].is_null(), "no frame, no song");
        assert_eq!(v["gains"].as_array().unwrap().len(), LoopStem::ALL.len());
        assert_eq!(v["gains"][at(LoopStem::Rain)].as_f64().unwrap(), 0.35);
        assert_eq!(v["plays"][0][0], 0, "keystroke wire = 0");
        assert_eq!(v["plays"][0][1], 7, "keystroke index");
        assert_eq!(v["plays"][0][3], 0.25, "keystroke start");
        assert_eq!(v["plays"][1][0], 3, "printer wire = 3");
        for p in OneShotPool::ALL {
            assert_eq!(OneShotPool::from_wire(p.wire()), Some(p));
        }
        assert_eq!(OneShotPool::from_wire(9), None);
    }

    /// A gain crosses in its shortest round-trip form, which the page parses to
    /// the same value, rather than at a fixed precision.
    #[test]
    fn a_gain_crosses_in_its_shortest_form() {
        let cmd = Tick {
            gains: [0.35; LoopStem::ALL.len()],
            ..Tick::default()
        };
        let json = commands_json(&cmd).expect("the commands serialize");
        let want = format!("\"gains\":[{}]", ["0.35"; LoopStem::ALL.len()].join(","));
        assert!(json.contains(&want), "{json}");
    }

    /// A non-finite gain reaches the page as JSON's `null`, never as a token
    /// that fails the whole tick's `JSON.parse`.
    #[test]
    fn a_non_finite_gain_still_makes_valid_json() {
        let cmd = Tick {
            gains: [f32::NAN; LoopStem::ALL.len()],
            ..Tick::default()
        };
        let v: serde_json::Value =
            serde_json::from_str(&commands_json(&cmd).expect("the commands serialize"))
                .expect("valid JSON");
        assert!(v["gains"][0].is_null(), "{v}");
    }

    #[test]
    fn warmup_builds_the_bank_then_rain_then_is_ready() {
        let mut d = WebAudioDriver::new();
        assert!(!d.is_ready());
        assert_eq!(d.warmup_step(), 1);
        assert!(!d.oneshot_buffer(OneShotPool::DoorChime, 0).is_empty());
        assert!(!d.is_ready(), "not ready before the rain bed");
        assert_eq!(d.warmup_step(), 0);
        assert!(d.is_ready());
        assert!(
            !d.loop_buffer(at(LoopStem::Rain)).is_empty(),
            "rain bed ready"
        );
        assert_eq!(d.warmup_step(), 0, "warmup is idempotent once ready");
        for i in 0..bank::KEYSTROKE_POOL {
            assert!(!d.oneshot_buffer(OneShotPool::Keystroke, i).is_empty());
        }
    }

    #[test]
    fn tick_ramps_loop_gains_and_fires_scheduled_typing() {
        let mut d = WebAudioDriver::new();
        while d.warmup_step() > 0 {}
        // 200 ticks × 50ms = 10s, so the typing scheduler's first burst gap
        // (~2-3s at this rate) fires well inside the window.
        let mut now = 0.0;
        let mut typed = 0;
        let mut last_rain = 0.0;
        for _ in 0..200 {
            now += 50.0;
            let cmd = d.tick(now, false, running_rainy());
            last_rain = cmd.gains[at(LoopStem::Rain)];
            typed += cmd
                .plays
                .iter()
                .filter(|(p, _)| p.pool == OneShotPool::Keystroke)
                .count();
        }
        assert!(last_rain > 0.0, "rain gain ramped up");
        assert_eq!(
            d.tick(now + 50.0, false, running_rainy())
                .music
                .map(|m| m.controls),
            Some(running_rainy().music),
            "the frame's music goes out with the tick"
        );
        assert!(
            typed > 0,
            "the typing scheduler fired keystrokes for a running office"
        );
    }

    /// A hidden page's keys are a shown page's: as many, each as far into its
    /// tick as the key fell in the time the tick makes up.
    #[test]
    fn a_hidden_page_types_as_a_shown_one_does() {
        // A whole number of both ticks.
        const SPAN: Duration = Duration::from_secs(30);
        let typed_at = |every: Duration, hidden: bool| {
            let mut d = WebAudioDriver::new();
            while d.warmup_step() > 0 {}
            let mut at = Vec::new();
            for n in 0..=SPAN.div_duration_f64(every) as u32 {
                let now = every * n;
                let tick = d.tick(now.as_secs_f64() * 1000.0, hidden, running_rainy());
                let made_up_from = now.saturating_sub(every).as_secs_f32();
                at.extend(
                    (tick.plays.iter())
                        .filter(|(p, _)| p.pool == OneShotPool::Keystroke)
                        .map(|(_, after_s)| made_up_from + after_s),
                );
            }
            at
        };
        let (hidden, shown) = (typed_at(HIDDEN_TICK, true), typed_at(PAINT_FRAME, false));
        assert!(!shown.is_empty(), "premise: the office types");
        assert_eq!(hidden.len(), shown.len());
        for (hidden, shown) in hidden.iter().zip(&shown) {
            assert!(
                (hidden - shown).abs() <= MAX_DT_S,
                "{hidden} s for {shown} s"
            );
        }
    }

    #[test]
    fn a_gap_of_any_length_makes_up_what_its_page_takes_at_most() {
        let after = |gap: Duration, hidden: bool| {
            let mut d = WebAudioDriver::new();
            while d.warmup_step() > 0 {}
            d.tick(0.0, hidden, running_rainy());
            d.tick(gap.as_secs_f64() * 1000.0, hidden, running_rainy())
        };
        for (hidden, most) in [
            (true, HIDDEN_TICK),
            (false, Duration::from_secs_f32(MAX_DT_S)),
        ] {
            assert_eq!(after(30 * HIDDEN_TICK, hidden), after(most, hidden));
        }
    }

    const ONESHOT_POOL_SIZES: [(OneShotPool, usize); 5] = [
        (OneShotPool::Keystroke, KEYSTROKE_POOL),
        (OneShotPool::Drop, DROP_POOL),
        (OneShotPool::DoorChime, 1),
        (OneShotPool::PrinterWhir, 1),
        (OneShotPool::VendingDrop, 1),
    ];
}
