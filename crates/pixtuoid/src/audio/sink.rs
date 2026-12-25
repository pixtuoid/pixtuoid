//! The playback seam: `AudioSink` is the ONE device boundary, so everything above
//! it is device-free and tests (or CI runners with no sound card) ride
//! `NullSink`.

use std::sync::Arc;

use pixtuoid_scene::audio::mixer::LoopStem;
use pixtuoid_scene::audio::{CEILING_DBFS, LIMITER_ATTACK, LIMITER_RELEASE, ceiling_amplitude};
use rodio::source::{LimitSettings, Source};

use super::music::{self, MusicReader};

pub(crate) trait AudioSink {
    /// Start `stem` looping `samples` (mono f32 at [`pixtuoid_scene::audio::SAMPLE_RATE`]) at gain 0.
    fn start_loop(&mut self, stem: LoopStem, samples: Arc<Vec<f32>>);
    /// Play the music `reader` hands out, for the sink's whole life.
    fn start_music(&mut self, reader: MusicReader);
    /// Set a looping stem's gain (0..=1, already master-scaled).
    fn set_loop_gain(&mut self, stem: LoopStem, gain: f32);
    /// Fire-and-forget: the one-shot is detached, never tracked.
    fn play_once(&mut self, samples: Arc<Vec<f32>>, gain: f32);
    /// Whether the device went away, so nothing plays any more.
    fn lost(&self) -> bool {
        false
    }
}

/// Records calls instead of making sound — the CI/test double.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct NullSink {
    pub(crate) loops_started: Vec<LoopStem>,
    pub(crate) music: Option<MusicReader>,
    pub(crate) one_shots: usize,
}

#[cfg(test)]
impl AudioSink for NullSink {
    fn start_loop(&mut self, stem: LoopStem, _samples: Arc<Vec<f32>>) {
        self.loops_started.push(stem);
    }
    fn start_music(&mut self, reader: MusicReader) {
        self.music = Some(reader);
    }
    fn set_loop_gain(&mut self, _stem: LoopStem, _gain: f32) {}
    fn play_once(&mut self, _samples: Arc<Vec<f32>>, gain: f32) {
        if gain > 0.0 {
            self.one_shots += 1;
        }
    }
}

/// A synthesized buffer (mono f32 at [`pixtuoid_scene::audio::SAMPLE_RATE`]) as
/// a rodio source.
pub(crate) fn mono(samples: &[f32]) -> rodio::buffer::SamplesBuffer {
    let channels = std::num::NonZero::new(1u16).expect("1 != 0");
    let rate =
        std::num::NonZero::new(pixtuoid_scene::audio::SAMPLE_RATE).expect("SAMPLE_RATE != 0");
    rodio::buffer::SamplesBuffer::new(channels, rate, samples)
}

/// The music as a rodio source at [`pixtuoid_scene::audio::SAMPLE_RATE`],
/// endless, so the bus's converter is built once
/// (`rodio::source::UniformSourceIterator` rebuilds it per span).
pub(crate) struct MusicSource {
    reader: MusicReader,
    /// Whether the bus has one channel, where rodio would keep only each
    /// frame's left sample (<https://docs.rs/rodio/0.23.0/src/rodio/conversions/channels.rs.html#59-80>),
    /// so the source folds the frame itself.
    mono: bool,
    /// The right sample of the frame whose left one went out last.
    right: Option<f32>,
}

impl MusicSource {
    /// The music for a bus of `channels`: folded to mono on a 1-channel bus,
    /// interleaved stereo on any other.
    pub(crate) fn new(reader: MusicReader, channels: rodio::ChannelCount) -> Self {
        Self {
            reader,
            mono: channels.get() == 1,
            right: None,
        }
    }
}

impl Iterator for MusicSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.mono {
            return Some(music::fold(self.reader.next_frame()));
        }
        if let Some(right) = self.right.take() {
            return Some(right);
        }
        let [left, right] = self.reader.next_frame();
        self.right = Some(right);
        Some(left)
    }
}

impl Source for MusicSource {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        std::num::NonZero::new(if self.mono { 1 } else { 2 }).expect("1, 2 != 0")
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        std::num::NonZero::new(pixtuoid_scene::audio::SAMPLE_RATE).expect("SAMPLE_RATE != 0")
    }
    fn total_duration(&self) -> Option<std::time::Duration> {
        None
    }
}

/// `source` held under [`CEILING_DBFS`]: the one output stage of the device's
/// bus and the LISTEN render alike.
pub(crate) fn limited<S: Source>(source: S) -> impl Source {
    // The default's soft knee stays: a zero one divides by zero at the
    // threshold (`LimitBase::new`'s `inv_knee_8`), so this curve bends where
    // the web's hard-kneed one doesn't.
    let settings = LimitSettings::default()
        .with_threshold(CEILING_DBFS)
        .with_attack(LIMITER_ATTACK)
        .with_release(LIMITER_RELEASE);
    // A distortion of gain 1 is a bare clamp. It catches what overshoots the
    // limiter, which is feedforward with no lookahead (`rodio::source::limit`).
    source.limit(settings).distortion(1.0, ceiling_amplitude())
}

/// The bus every loop and one-shot sums into, at the device's format, and its
/// [`limited`] output for the device's mixer.
fn bus(
    channels: rodio::ChannelCount,
    rate: rodio::SampleRate,
) -> (rodio::mixer::Mixer, impl Source + Send + 'static) {
    let (mixer, out) = rodio::mixer::mixer(channels, rate);
    // An empty mixer ends (`rodio::mixer::mixer`), and the device's mixer
    // drops an ended source for good: silence holds it open.
    mixer.add(rodio::source::Zero::new(channels, rate));
    (mixer, limited(out))
}

/// The real device sink — rodio/cpal construction glue. Opening one needs real
/// audio hardware, so no unit test does.
#[cfg(feature = "audio")]
pub(crate) mod rodio_sink {
    use super::*;
    #[cfg(target_os = "macos")]
    use rodio::cpal::{
        BufferSize, SupportedBufferSize,
        traits::{DeviceTrait as _, HostTrait as _},
    };
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    pub(crate) struct RodioSink {
        // field order = drop order: players release before the device sink
        loops: HashMap<LoopStem, rodio::Player>,
        bus: rodio::mixer::Mixer,
        channels: rodio::ChannelCount,
        lost: Arc<AtomicBool>,
        _stream: rodio::MixerDeviceSink,
    }

    impl RodioSink {
        /// `None` when no output device opens (headless boxes) —
        /// callers degrade to silence, never error the office.
        pub(crate) fn open() -> Option<Self> {
            let lost = Arc::new(AtomicBool::new(false));
            let tell = Arc::clone(&lost);
            let on_error = move |e: rodio::cpal::Error| {
                tracing::error!(error = %e, "audio: stream error");
                // Not `StreamInvalidated`, which cpal sends on Windows whenever
                // the default output changes, and plays on
                // (<https://github.com/RustAudio/cpal/blob/v0.18.2/src/host/wasapi/stream.rs#L772-L778>).
                if e.kind() == rodio::cpal::ErrorKind::DeviceNotAvailable {
                    tell.store(true, Relaxed);
                }
            };
            // The device's own rate stays, though our sounds are `SAMPLE_RATE`: on
            // macOS, opening at another rate reclocks the shared hardware for every
            // app on it
            // (<https://github.com/RustAudio/cpal/blob/v0.18.2/src/host/coreaudio/macos/device.rs#L837-L849>).
            match with_stderr_silenced(|| open_default(on_error)) {
                Ok(mut stream) => {
                    stream.log_on_drop(false);
                    let config = stream.config();
                    let (bus, out) = bus(config.channel_count(), config.sample_rate());
                    stream.mixer().add(out);
                    Some(Self {
                        loops: HashMap::new(),
                        bus,
                        channels: config.channel_count(),
                        lost,
                        _stream: stream,
                    })
                }
                Err(e) => {
                    // `?`: rodio's `Display` leaves out what the device refused
                    // (rodio-0.23.0 `stream.rs:463-465`).
                    tracing::warn!(error = ?e, "audio: no output opened, running silent");
                    None
                }
            }
        }
    }

    /// The default output, else the first other one that opens: rodio's
    /// fallback, whose stream keeps rodio's own error callback, so its loss goes
    /// unnoticed (rodio-0.23.0 `stream.rs:233-260`).
    #[cfg(not(target_os = "macos"))]
    fn open_default(
        on_error: impl FnMut(rodio::cpal::Error) + Send + 'static,
    ) -> Result<rodio::MixerDeviceSink, rodio::DeviceSinkError> {
        rodio::DeviceSinkBuilder::from_default_device()
            .and_then(|output| output.with_error_callback(on_error).open_stream())
            .or_else(|_| rodio::DeviceSinkBuilder::open_default_sink())
    }

    /// The default output. rodio's fallback has no other to try here: it asks
    /// each for a driver's name, which cpal gives none of on a Mac
    /// (<https://github.com/RustAudio/rodio/issues/949>).
    #[cfg(target_os = "macos")]
    fn open_default(
        on_error: impl FnMut(rodio::cpal::Error) + Send + 'static,
    ) -> Result<rodio::MixerDeviceSink, rodio::DeviceSinkError> {
        let output = rodio::cpal::default_host()
            .default_output_device()
            .ok_or(rodio::DeviceSinkError::NoDevice)?;
        let config = output
            .default_output_config()
            .map_err(rodio::DeviceSinkError::DefaultSinkConfigError)?;
        rodio::DeviceSinkBuilder::default()
            .with_device(output)
            .with_supported_config(&config)
            .with_buffer_size(buffer(&config))
            .with_error_callback(on_error)
            .open_stream()
    }

    /// How many of the device's buffers make a second: rodio's own aim
    /// (rodio-0.23.0 `stream.rs:207-209`).
    #[cfg(target_os = "macos")]
    const BUFFERS_PER_SECOND: u32 = 20;

    /// The buffer to ask an output of `config` for, never more than it takes:
    /// rodio doesn't look, and AirPods refuse what it asks. This arm goes once
    /// rodio ships <https://github.com/RustAudio/rodio/pull/914>.
    #[cfg(target_os = "macos")]
    pub(super) fn buffer(config: &rodio::SupportedStreamConfig) -> BufferSize {
        match *config.buffer_size() {
            SupportedBufferSize::Range { max, .. } if max > 0 => {
                BufferSize::Fixed(max.min(config.sample_rate() / BUFFERS_PER_SECOND))
            }
            _ => BufferSize::Default,
        }
    }

    /// Run `f` with fd 2 pointed at /dev/null (Unix): ALSA and friends print raw
    /// diagnostics to stderr during device open, while the office is on screen,
    /// and one stray line corrupts it. What any other thread prints meanwhile is
    /// lost too.
    #[cfg(unix)]
    fn with_stderr_silenced<T>(f: impl FnOnce() -> T) -> T {
        // SAFETY: plain dup/dup2 fd shuffling; restored before returning.
        // A panic inside `f` would leak the redirect — acceptable for a
        // device-open that must not unwind (rodio returns Result).
        unsafe {
            let saved = libc::dup(2);
            if saved >= 0 {
                let devnull = libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY);
                if devnull >= 0 {
                    libc::dup2(devnull, 2);
                    libc::close(devnull);
                }
            }
            let out = f();
            if saved >= 0 {
                libc::dup2(saved, 2);
                libc::close(saved);
            }
            out
        }
    }

    #[cfg(not(unix))]
    fn with_stderr_silenced<T>(f: impl FnOnce() -> T) -> T {
        f()
    }

    impl AudioSink for RodioSink {
        fn start_music(&mut self, reader: MusicReader) {
            // Straight onto the bus: a `Player` locks its controls on the
            // device callback every 5 ms (`rodio::Player::append`).
            self.bus.add(MusicSource::new(reader, self.channels));
        }

        fn start_loop(&mut self, stem: LoopStem, samples: Arc<Vec<f32>>) {
            let player = rodio::Player::connect_new(&self.bus);
            player.set_volume(0.0);
            player.append(mono(&samples).repeat_infinite());
            self.loops.insert(stem, player);
        }

        fn set_loop_gain(&mut self, stem: LoopStem, gain: f32) {
            if let Some(player) = self.loops.get(&stem) {
                player.set_volume(gain);
            }
        }

        fn play_once(&mut self, samples: Arc<Vec<f32>>, gain: f32) {
            if gain <= 0.0 {
                return;
            }
            let player = rodio::Player::connect_new(&self.bus);
            player.set_volume(gain);
            player.append(mono(&samples));
            player.detach();
        }

        fn lost(&self) -> bool {
            self.lost.load(Relaxed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pixtuoid_scene::audio::SAMPLE_RATE;

    /// Frames whose channels differ, as a stereo song's do.
    const WIDE: [pixtuoid_scene::audio::Frame; 2] = [[1.0, 0.0], [0.2, 0.6]];

    fn heard(channels: u16) -> (u16, Vec<f32>) {
        let channels = std::num::NonZero::new(channels).expect("a channel");
        let mut source = MusicSource::new(super::super::music::reader_of(&WIDE), channels);
        let per_frame = source.channels().get();
        let samples = (0..WIDE.len() * usize::from(per_frame))
            .map(|_| source.next().expect("endless"))
            .collect();
        (per_frame, samples)
    }

    #[test]
    fn a_mono_device_hears_the_music_folded_to_the_mean() {
        assert_eq!(heard(1), (1, vec![0.5, 0.4]));
    }

    #[test]
    fn a_stereo_device_hears_both_channels_as_rendered() {
        assert_eq!(heard(2), (2, vec![1.0, 0.0, 0.2, 0.6]));
    }

    fn tone(amplitude: f32, hz: f32, secs: f32) -> Vec<f32> {
        let n = (secs * SAMPLE_RATE as f32) as usize;
        (0..n)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE as f32;
                // cos, not sin: the burst starts at its crest
                amplitude * libm::cosf(std::f32::consts::TAU * hz * t)
            })
            .collect()
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0f32, |a, &v| a.max(v.abs()))
    }

    #[test]
    fn a_burst_from_silence_never_passes_the_ceiling() {
        let mut input = vec![0.0; SAMPLE_RATE as usize / 2];
        input.extend(tone(2.0, 440.0, 1.0));
        let out: Vec<f32> = limited(mono(&input)).collect();
        assert!(
            peak(&out) <= ceiling_amplitude(),
            "the limiter's attack lets the burst's first samples through: {}",
            peak(&out)
        );
    }

    #[test]
    fn a_sustained_overload_comes_out_limited_not_clipped() {
        let input = tone(2.0, 110.0, 2.0);
        let out: Vec<f32> = limited(mono(&input)).collect();
        let attack = (LIMITER_ATTACK.as_secs_f32() * SAMPLE_RATE as f32) as usize;
        let settled = &out[10 * attack..];
        let at_clamp = settled
            .iter()
            .filter(|v| v.abs() >= ceiling_amplitude())
            .count();
        let share = at_clamp as f32 / settled.len() as f32;
        // Only the crests the release lets past between two peaks: a clamp
        // alone holds most of this tone's samples there.
        assert!(share < 0.15, "{share} of the samples sit at the clamp");
    }

    #[test]
    fn a_quiet_signal_passes_unchanged() {
        let input = tone(0.1, 440.0, 1.0);
        let out: Vec<f32> = limited(mono(&input)).collect();
        let worst = input
            .iter()
            .zip(&out)
            .fold(0.0f32, |a, (x, y)| a.max((x - y).abs()));
        assert!(worst < 1e-6, "a −20 dBFS tone moved by {worst}");
    }

    #[test]
    fn the_bus_limits_every_source_summed_into_it() {
        let channels = std::num::NonZero::new(2u16).expect("2 != 0");
        let rate = std::num::NonZero::new(48_000u32).expect("48 kHz != 0");
        let (bus, mut out) = bus(channels, rate);
        assert_eq!(
            out.next(),
            Some(0.0),
            "an empty bus must stay open, or the device mixer drops it before the first lane"
        );
        for _ in 0..3 {
            bus.add(mono(&tone(0.9, 110.0, 1.0)));
        }
        let mixed: Vec<f32> = out.take(rate.get() as usize).collect();
        assert!(peak(&mixed) <= ceiling_amplitude(), "{}", peak(&mixed));
        assert!(
            peak(&mixed) > ceiling_amplitude() / 2.0,
            "the summed sources never reached the output"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_output_is_asked_for_no_more_than_it_takes() {
        use rodio::cpal::{BufferSize, SampleFormat, SupportedBufferSize};
        let asked = |max| {
            let takes = SupportedBufferSize::Range { min: 15, max };
            let config = rodio::SupportedStreamConfig::new(2, 48_000, takes, SampleFormat::F32);
            rodio_sink::buffer(&config)
        };
        // AirPods Pro 3 (<https://github.com/RustAudio/rodio/issues/949>).
        assert_eq!(asked(960), BufferSize::Fixed(960));
        // The same Mac's speakers.
        assert_eq!(asked(4096), BufferSize::Fixed(2400));
    }
}
