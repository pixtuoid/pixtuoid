//! Ambient office audio — the only owner of any audio-device dependency, over the pure
//! synthesis in `pixtuoid_scene::audio`; every sound is ALL-PROCEDURAL, synthesized on
//! the playback thread, which sits behind a bounded `try_send` channel.

#[cfg(feature = "audio")]
mod music;
#[cfg(feature = "audio")]
pub(crate) mod sink;

use std::sync::mpsc;
#[cfg(feature = "audio")]
use std::time::Instant;

use crate::config::{SaveOutcome, Setting};
use pixtuoid_scene::audio::AudioFrame;
#[cfg(all(feature = "audio", test))]
use pixtuoid_scene::audio::OneShot;
#[cfg(feature = "audio")]
use pixtuoid_scene::audio::mixer::LoopStem;
#[cfg(feature = "audio")]
use pixtuoid_scene::audio::{AudioEngine, MAX_DT_S};
#[cfg(feature = "audio")]
use sink::AudioSink;

#[cfg(feature = "audio")]
use pixtuoid_scene::audio::bank::Synthesis;

/// The volume keys' increment ([`VOLUME_UP`](crate::panels::keys::VOLUME_UP),
/// [`VOLUME_DOWN`](crate::panels::keys::VOLUME_DOWN)), in percent.
pub(crate) const VOLUME_STEP: u8 = 5;
/// How long the volume readout stays up after a nudge, and the warning of a
/// missing output — also the volume-persist debounce window on both painters.
pub(crate) const FLASH_MS: u128 = 1000;

/// The two gestures both painters drive, decoded by the one
/// [`dispatch_key`](crate::panels::dispatch_key) and applied by [`apply_audio_action`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioAction {
    ToggleMute,
    /// `true` = volume up.
    Volume(bool),
}

pub(crate) struct AudioUi {
    pub(crate) handle: AudioHandle,
    pub(crate) muted: bool,
    /// In percent: an f32 fraction would drift as it steps, and end above 0.
    pub(crate) volume: u8,
}

/// What the caller persists after [`apply_audio_action`] — the side effects stay
/// painter-side so the transition itself is pure.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Persist {
    /// The mute flag CHANGED — persist now.
    pub(crate) muted: bool,
    /// A volume key was pressed, even one clamped at a rail — flash the readout
    /// and persist DEBOUNCED ([`VOLUME_UP`](crate::panels::keys::VOLUME_UP) and
    /// [`VOLUME_DOWN`](crate::panels::keys::VOLUME_DOWN) autorepeat).
    pub(crate) volume_nudged: bool,
}

/// THE audio mute/volume transition — the single authority both painters run. Mute toggles;
/// volume-up from muted IS the un-mute gesture; the lazy spawn (re)fires whenever sound is
/// wanted but the system is down, so [`VOLUME_UP`](crate::panels::keys::VOLUME_UP) and
/// [`MUTE`](crate::panels::keys::MUTE) are never dead keys (boot-muted and failed-spawn
/// both recover). `paused` folds the pause ([`PAUSE`](crate::panels::keys::PAUSE)
/// toggles it) into the effective mute, in both painters.
pub(crate) fn apply_audio_action(
    st: &mut AudioUi,
    action: AudioAction,
    paused: bool,
    respawn: impl FnOnce(&AudioHandle, u8),
) -> Persist {
    let mut persist = Persist {
        muted: false,
        volume_nudged: false,
    };
    match action {
        AudioAction::ToggleMute => {
            st.muted = !st.muted;
            persist.muted = true;
        }
        AudioAction::Volume(up) => {
            st.volume = if up {
                (st.volume + VOLUME_STEP).min(100)
            } else {
                st.volume.saturating_sub(VOLUME_STEP)
            };
            if up && st.muted {
                st.muted = false;
                persist.muted = true;
            }
            persist.volume_nudged = true;
        }
    }
    if !st.muted && !st.handle.is_enabled() {
        respawn(&st.handle, st.volume);
    }
    st.handle.set_muted(paused || st.muted);
    st.handle.set_volume(st.volume);
    persist
}

/// The mute/volume PERSIST protocol both painters share: the pure
/// [`apply_audio_action`] transition plus its side effects — mute saves NOW, a
/// volume nudge arms the `♩ N%` readout and a save debounced behind it (a held
/// volume key writes once, not per repeat), flushed on shutdown.
pub(crate) struct AudioController {
    ui: AudioUi,
    saves: crate::panels::Saves,
    volume_dirty: bool,
    /// When the `♩ N%` readout was armed. Doubles as the debounce clock: the
    /// volume save is queued once this window elapses.
    flash_at: Option<std::time::Instant>,
    /// When a frame first told of the audio thread's last end for want of an
    /// output.
    no_output_at: Option<std::time::Instant>,
}

/// Whether `at` is within [`FLASH_MS`] of `now`.
fn flashing(at: Option<std::time::Instant>, now: std::time::Instant) -> bool {
    at.is_some_and(|t| now.duration_since(t).as_millis() < FLASH_MS)
}

impl AudioController {
    /// Construct the controller AND own the device thread's whole lifecycle:
    /// boot-spawn here (iff a persisted unmute wants sound), tear down via
    /// [`Self::stop`], with `Drop` as the net for every other exit path. Each
    /// painter builds it AFTER its fallible boot steps, so no device thread can
    /// exist before its Drop-owner.
    pub(crate) fn new(cfg: crate::config::AudioConfig, saves: crate::panels::Saves) -> Self {
        Self::new_with(cfg, saves, respawn)
    }

    /// [`Self::new`] with the boot-spawn injected, so a test can build an UNMUTED
    /// controller without opening an output device — `pub(crate)` because `tui`'s
    /// key-action tests need one.
    pub(crate) fn new_with(
        cfg: crate::config::AudioConfig,
        saves: crate::panels::Saves,
        respawn: impl FnOnce(&AudioHandle, u8),
    ) -> Self {
        let crate::config::AudioConfig { muted, volume } = cfg;
        let handle = AudioHandle::disabled();
        if !muted {
            respawn(&handle, volume);
        }
        Self {
            ui: AudioUi {
                handle,
                muted,
                volume,
            },
            saves,
            volume_dirty: false,
            flash_at: None,
            no_output_at: None,
        }
    }

    /// Run one gesture: the shared transition, then persist — mute NOW, volume
    /// debounced.
    pub(crate) fn apply(
        &mut self,
        action: AudioAction,
        paused: bool,
        now: std::time::Instant,
        respawn: impl FnOnce(&AudioHandle, u8),
    ) {
        let persist = apply_audio_action(&mut self.ui, action, paused, respawn);
        if persist.volume_nudged {
            self.volume_dirty = true;
            self.flash_at = Some(now);
        }
        if persist.muted {
            let muted = self.ui.muted;
            self.saves.save(move |path| {
                let save = crate::config::save_audio_muted(path, muted);
                Some(SaveOutcome::of(Setting::Mute, save))
            });
        }
    }

    /// The `♩ N%` volume readout, `Some` iff the flash window is still fresh.
    pub(crate) fn volume_flash(&self, now: std::time::Instant) -> Option<u8> {
        flashing(self.flash_at, now).then_some(self.ui.volume)
    }

    /// Whether to warn that sound was wanted and no output played it. Only a
    /// frame about to be drawn asks: that starts the warning's time, which a
    /// hidden window would use up unseen.
    pub(crate) fn no_output(&mut self, now: std::time::Instant) -> bool {
        if self.ui.handle.take_no_output() {
            self.no_output_at = Some(now);
        }
        flashing(self.no_output_at, now)
    }

    /// Per frame: flush the debounced volume save once its window has elapsed,
    /// and return the `♩ N%` readout to draw.
    pub(crate) fn tick(&mut self, now: std::time::Instant) -> Option<u8> {
        if self.volume_dirty && !flashing(self.flash_at, now) {
            self.save_volume();
        }
        self.volume_flash(now)
    }

    fn flush_on_exit(&mut self) {
        if self.volume_dirty {
            self.save_volume();
        }
    }

    fn save_volume(&mut self) {
        self.volume_dirty = false;
        let volume = self.ui.volume;
        self.saves.save(move |path| {
            let save = crate::config::save_audio_volume(path, volume);
            Some(SaveOutcome::of(Setting::Volume, save))
        });
    }

    pub(crate) fn set_paused(&mut self, paused: bool) {
        self.ui.handle.set_muted(paused || self.ui.muted);
    }

    pub(crate) fn handle(&self) -> &AudioHandle {
        &self.ui.handle
    }

    /// The ONE exit verb for BOTH halves of the audio protocol: QUEUE a
    /// pending debounced volume's save, which the quit's
    /// [`join_off_loop_threads`](crate::panels::join_off_loop_threads) or the
    /// window's teardown writes within [`EXIT_WAIT`](crate::EXIT_WAIT), THEN
    /// stop the device thread. Both run
    /// unconditionally, so a Ctrl-C / terminate / error can't lose a nudge that
    /// landed inside the debounce window. Both halves are panic-free, so this
    /// is safe to run during unwind. Idempotent, so a painter can run it ahead
    /// of the drop to order the join against its own teardown.
    pub(crate) fn stop(&mut self) {
        self.flush_on_exit();
        self.ui.handle.shutdown();
    }
}

/// The net under [`AudioController::stop`] for every exit path that never
/// called it (an error, an unwind). `stop` is idempotent, so a caller that ran
/// it first leaves this nothing to do.
impl Drop for AudioController {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod controller_tests {
    use super::*;
    use crate::config::AudioConfig;
    use crate::panels::{Landed, Saves};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    /// A controller over a config of its own, and where its saves land.
    struct Ctl {
        c: AudioController,
        saves: Saves,
        landed: tokio::sync::mpsc::UnboundedReceiver<Landed>,
        path: std::path::PathBuf,
        _dir: tempfile::TempDir,
    }

    impl Ctl {
        fn new(muted: bool, volume: u8) -> Self {
            Self::with(AudioConfig { muted, volume }, |_, _| {})
        }

        /// A controller booted with `respawn`, which must never open a real device.
        fn with(cfg: AudioConfig, respawn: impl FnOnce(&AudioHandle, u8)) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            std::fs::write(&path, "theme = \"normal\"\n").unwrap();
            let (tx, landed) = tokio::sync::mpsc::unbounded_channel();
            let saves = Saves::spawn(path.clone(), tx).expect("a save thread");
            Self {
                c: AudioController::new_with(cfg, saves.clone(), respawn),
                saves,
                landed,
                path,
                _dir: dir,
            }
        }

        /// The outcomes of every save queued so far, landed.
        fn saved(&mut self) -> Vec<SaveOutcome> {
            crate::panels::noted::saved(&self.saves, &mut self.landed)
        }

        fn file(&self) -> String {
            std::fs::read_to_string(&self.path).unwrap()
        }
    }

    fn saved_ok(setting: Setting) -> SaveOutcome {
        SaveOutcome {
            setting,
            written: true,
        }
    }

    #[test]
    fn new_boot_spawns_only_when_unmuted_and_drop_joins_the_device_thread() {
        let muted_spawned = std::cell::Cell::new(false);
        let k = Ctl::with(
            AudioConfig {
                muted: true,
                volume: 40,
            },
            |_, _| muted_spawned.set(true),
        );
        assert!(!muted_spawned.get(), "a muted boot spawns no device thread");
        assert!(!k.c.handle().is_enabled());
        drop(k);

        let done = std::cell::OnceCell::new();
        let got_vol = std::cell::Cell::new(0);
        let k = Ctl::with(
            AudioConfig {
                muted: false,
                volume: 60,
            },
            |h, v| {
                got_vol.set(v);
                let _ = done.set(install_slow_fake_device(h));
            },
        );
        assert_eq!(
            got_vol.get(),
            60,
            "an unmuted boot spawns at the kept volume"
        );
        assert!(k.c.handle().is_enabled());

        drop(k);
        assert!(
            done.get().unwrap().load(Ordering::SeqCst),
            "dropping the controller must JOIN the boot-spawned device thread so \
             its teardown completes — the RAII teardown-on-quit guarantee"
        );
    }

    /// `stop` queues the save and joins once; the drop after it, which production runs
    /// at every floating quit, does nothing more and does not panic.
    #[test]
    fn stop_then_drop_queues_and_joins_once() {
        let done = std::cell::OnceCell::new();
        let Ctl {
            mut c,
            saves,
            mut landed,
            path,
            _dir,
        } = Ctl::with(
            AudioConfig {
                muted: false,
                volume: 50,
            },
            |h, _| {
                let _ = done.set(install_slow_fake_device(h));
            },
        );
        c.apply(AudioAction::Volume(false), false, Instant::now(), |_, _| {});
        c.stop();
        assert!(done.get().unwrap().load(Ordering::SeqCst), "stop joins");
        let saved = |landed: &mut _| crate::panels::noted::saved(&saves, landed);
        assert_eq!(saved(&mut landed), [saved_ok(Setting::Volume)]);
        assert!(
            std::fs::read_to_string(&path).unwrap().contains("volume"),
            "stop queues the pending nudge, and the drain writes it"
        );
        drop(c);
        assert_eq!(saved(&mut landed), [], "the drop after stop writes nothing");
    }

    #[test]
    fn mute_saves_immediately_and_does_not_arm_the_volume_flash() {
        let mut k = Ctl::new(false, 40);
        let t0 = Instant::now();
        k.c.apply(AudioAction::ToggleMute, false, t0, |_, _| {});
        assert_eq!(k.saved(), [saved_ok(Setting::Mute)]);
        assert!(
            k.file().contains("muted = true"),
            "mute toggled on AND its save queued NOW (like a theme commit)"
        );
        assert_eq!(k.c.volume_flash(t0), None, "mute does not flash ♩ N%");
    }

    #[test]
    fn volume_flashes_now_and_debounces_the_save_until_the_window_elapses() {
        let mut k = Ctl::new(false, 50);
        let t0 = Instant::now();
        k.c.apply(AudioAction::Volume(true), false, t0, |_, _| {});
        assert_eq!(k.c.volume_flash(t0), Some(55), "readout armed immediately");
        assert_eq!(
            k.saved(),
            [],
            "volume save NOT queued mid-flash (debounced, not per-repeat)"
        );
        assert_eq!(
            k.c.tick(t0 + Duration::from_millis(FLASH_MS as u64 / 2)),
            Some(55)
        );
        assert_eq!(k.saved(), [], "still within the window → no flush");
        let after = t0 + Duration::from_millis(FLASH_MS as u64 + 50);
        assert_eq!(k.c.tick(after), None, "readout expired");
        assert_eq!(k.saved(), [saved_ok(Setting::Volume)]);
        assert!(
            k.file().contains("volume"),
            "window elapsed → debounced save flushes"
        );
    }

    #[test]
    fn a_missing_output_is_warned_of_for_as_long_as_the_volume_readout() {
        let mut k = Ctl::new(false, 50);
        let t0 = Instant::now();
        assert!(!k.c.no_output(t0));
        k.c.handle().no_output.store(true, Ordering::Relaxed);
        k.c.tick(t0);
        let flash = Duration::from_millis(FLASH_MS as u64);
        let ms = Duration::from_millis(1);
        let shown = t0 + flash;
        assert!(k.c.no_output(shown), "a hidden window's tick keeps it");
        // A retry fails too, with the first warning still up.
        k.c.handle().no_output.store(true, Ordering::Relaxed);
        let again = shown + flash - ms;
        assert!(k.c.no_output(again));
        assert!(
            k.c.no_output(again + flash - ms),
            "it gets a second of its own"
        );
        assert!(!k.c.no_output(again + flash));
    }

    /// A config the save refuses to rewrite fails each save, which says so.
    #[test]
    fn a_refused_save_says_it_was_not_written() {
        let mut k = Ctl::new(false, 50);
        std::fs::write(&k.path, "not = [valid").unwrap();
        let failed = |setting| SaveOutcome {
            setting,
            written: false,
        };
        let t0 = Instant::now();
        k.c.apply(AudioAction::Volume(false), false, t0, |_, _| {});
        let after = t0 + Duration::from_millis(FLASH_MS as u64 + 50);
        k.c.tick(after);
        assert_eq!(k.saved(), [failed(Setting::Volume)]);
        k.c.apply(AudioAction::ToggleMute, false, after, |_, _| {});
        assert_eq!(k.saved(), [failed(Setting::Mute)]);
    }

    #[test]
    fn flush_on_exit_queues_a_pending_nudge() {
        let mut k = Ctl::new(false, 50);
        k.c.apply(AudioAction::Volume(false), false, Instant::now(), |_, _| {});
        k.c.flush_on_exit();
        assert_eq!(k.saved(), [saved_ok(Setting::Volume)]);
        assert!(
            k.file().contains("volume"),
            "a nudge-then-quit queues its save on exit, and the drain writes it"
        );
    }

    #[test]
    fn drop_queues_a_pending_nudge_even_without_the_quit_path() {
        let Ctl {
            mut c,
            saves,
            mut landed,
            path,
            _dir,
        } = Ctl::new(false, 50);
        c.apply(AudioAction::Volume(false), false, Instant::now(), |_, _| {});
        assert_eq!(
            crate::panels::noted::saved(&saves, &mut landed),
            [],
            "not yet queued — still inside the debounce window"
        );
        drop(c); // the ONLY exit signal: no quit key, no explicit flush_on_exit()
        assert_eq!(
            crate::panels::noted::saved(&saves, &mut landed),
            [saved_ok(Setting::Volume)],
            "AudioController::drop must queue a pending nudge's save (the #752 Ctrl-C fix)"
        );
        assert!(std::fs::read_to_string(&path).unwrap().contains("volume"));
    }

    #[test]
    fn a_clean_drop_does_not_rewrite_the_config() {
        let Ctl {
            c,
            saves,
            mut landed,
            ..
        } = Ctl::new(false, 50);
        drop(c);
        assert_eq!(
            crate::panels::noted::saved(&saves, &mut landed),
            [],
            "an un-dirtied drop must not touch the user's config"
        );
    }

    /// The quit's join waits for the saves still queued when the last handle on
    /// them goes, the exit's flush included, a stalled one too; the quit itself
    /// bounds that join by [`EXIT_WAIT`](crate::EXIT_WAIT).
    #[cfg(unix)]
    #[test]
    fn the_quit_join_waits_for_the_queued_saves() {
        let Ctl {
            mut c, path, _dir, ..
        } = Ctl::new(false, 50);
        let stall = crate::panels::noted::stall(&path);
        c.apply(AudioAction::Volume(false), false, Instant::now(), |_, _| {});
        drop(c);
        // The disk answers only once the join has taken the save's thread.
        let releaser = std::thread::spawn(move || {
            crate::panels::noted::until_joining();
            stall.release();
        });
        crate::panels::join_off_loop_threads();
        assert!(
            std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_file()),
            "the quit left its queued save unwritten"
        );
        assert!(std::fs::read_to_string(&path).unwrap().contains("volume"));
        releaser.join().expect("the stall ends");
    }
}

#[cfg(test)]
mod controls_tests {
    use super::*;

    #[test]
    fn shutdown_joins_the_device_thread_so_its_teardown_runs_before_return() {
        use std::sync::atomic::Ordering;

        let handle = AudioHandle::disabled();
        let done = install_slow_fake_device(&handle);

        let t0 = std::time::Instant::now();
        handle.shutdown();

        assert!(
            done.load(Ordering::SeqCst),
            "shutdown() must JOIN the device thread so its teardown (the RodioSink \
             Drop that closes the OS device) completes before it returns — without \
             the join it returns mid-teardown and the OS output is stranded"
        );
        assert!(
            t0.elapsed() >= std::time::Duration::from_millis(FAKE_TEARDOWN_MS),
            "shutdown() returned before the thread's teardown could finish — it did \
             not actually wait"
        );
        assert!(
            !handle.is_enabled(),
            "shutdown() drops the sole sender — the handle is inert afterwards"
        );
    }

    #[test]
    fn unmute_lazy_spawns_and_mute_back_does_not() {
        let mut st = AudioUi {
            handle: AudioHandle::disabled(),
            muted: true,
            volume: 40,
        };
        let mut spawned_at = None;
        let p = apply_audio_action(&mut st, AudioAction::ToggleMute, false, |h, v| {
            spawned_at = Some(v);
            h.install_test_channel();
        });
        assert!(!st.muted);
        assert_eq!(
            spawned_at,
            Some(40),
            "first unmute spawns at the kept volume"
        );
        assert!(st.handle.is_enabled() && !st.handle.is_muted());
        assert_eq!(
            p,
            Persist {
                muted: true,
                volume_nudged: false
            }
        );
        let p = apply_audio_action(&mut st, AudioAction::ToggleMute, false, |_, _| {
            panic!("mute must never spawn")
        });
        assert!(st.muted && st.handle.is_muted());
        assert_eq!(
            p,
            Persist {
                muted: true,
                volume_nudged: false
            }
        );
    }

    #[test]
    fn volume_up_from_muted_unmutes_and_respawns_a_dead_system() {
        let mut st = AudioUi {
            handle: AudioHandle::disabled(),
            muted: true,
            volume: 50,
        };
        let mut spawns = 0;
        let p = apply_audio_action(&mut st, AudioAction::Volume(true), false, |h, _| {
            spawns += 1;
            h.install_test_channel();
        });
        assert!(!st.muted, "volume-up IS the un-mute gesture");
        assert_eq!(spawns, 1);
        assert_eq!(
            p,
            Persist {
                muted: true,
                volume_nudged: true
            }
        );
        assert_eq!(st.volume, 50 + VOLUME_STEP);
        assert_eq!(st.handle.master(), 0.55);
        let p = apply_audio_action(&mut st, AudioAction::Volume(false), false, |_, _| {
            panic!("live system must not respawn")
        });
        assert_eq!(
            p,
            Persist {
                muted: false,
                volume_nudged: true
            }
        );
        assert_eq!(st.volume, 50);
    }

    #[test]
    fn volume_clamps_at_both_rails() {
        let (live, _rx) = AudioHandle::test_pair();
        let mut st = AudioUi {
            handle: live,
            muted: false,
            volume: 100,
        };
        apply_audio_action(
            &mut st,
            AudioAction::Volume(true),
            false,
            |_, _| unreachable!(),
        );
        assert_eq!(st.volume, 100, "top rail");
        let down = |st: &mut AudioUi| {
            apply_audio_action(st, AudioAction::Volume(false), false, |_, _| unreachable!());
        };
        st.volume = 3;
        down(&mut st);
        assert_eq!(st.volume, 0, "bottom rail");
        assert!(!st.handle.wants_output(), "0% is silence");
    }

    #[test]
    fn paused_forces_effective_mute_without_touching_the_flag() {
        let (live, _rx) = AudioHandle::test_pair();
        let mut st = AudioUi {
            handle: live,
            muted: false,
            volume: 50,
        };
        apply_audio_action(
            &mut st,
            AudioAction::Volume(true),
            true,
            |_, _| unreachable!(),
        );
        assert!(!st.muted, "the user's flag stays unmuted");
        assert!(st.handle.is_muted(), "but paused silences the handle");
    }

    #[test]
    fn frame_on_a_disabled_handle_does_not_panic_and_an_enabled_one_delivers() {
        let handle = AudioHandle::disabled();
        handle.frame(AudioFrame::default());
        let rx = handle.install_test_channel();
        handle.frame(AudioFrame::default());
        assert_eq!(drain_frames(&rx).len(), 1, "an enabled handle delivers");
    }

    #[test]
    fn a_consumer_clone_survives_a_lazy_respawn_in_place() {
        let handle = AudioHandle::disabled();
        let cached = handle.clone(); // what a renderer caches once, at init
        assert!(!cached.is_enabled());
        let rx = handle.install_test_channel(); // a lazy respawn fills the shared tx
        assert!(
            cached.is_enabled(),
            "the pre-respawn clone must see the swapped-in channel"
        );
        cached.frame(AudioFrame::default());
        assert_eq!(
            drain_frames(&rx).len(),
            1,
            "frames from the pre-respawn clone reach the live channel"
        );
    }
}

/// The painters' handle — clone-cheap, non-blocking.
#[derive(Debug, Clone)]
pub(crate) struct AudioHandle {
    /// The live device sender, swappable IN PLACE behind a shared cell: every
    /// clone shares this `Arc`, so a consumer's cached clone survives a lazy
    /// respawn. `None` = disabled: sound not requested yet, or the audio thread
    /// ended, for want of an output or once it had closed a lost one.
    tx: std::sync::Arc<std::sync::Mutex<Option<mpsc::SyncSender<AudioFrame>>>>,
    /// Mute is STATE, not an event: it rides this atomic instead of the
    /// droppable frame channel, so a [`MUTE`](crate::panels::keys::MUTE) or
    /// [`PAUSE`](crate::panels::keys::PAUSE) keypress lands even when a
    /// `try_send` drops.
    muted: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Master volume in percent — same state-not-event rationale as `muted`.
    volume: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// Whether the audio thread holds an open output.
    open: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set when the audio thread ends for want of an output, until
    /// [`AudioController::no_output`] takes it.
    no_output: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The device thread's join handle, so [`shutdown`](Self::shutdown) can WAIT
    /// for `run_loop` to drop its `RodioSink` (the OS device close) before the
    /// process exits: detached, its teardown races exit, and on macOS CoreAudio a
    /// half-closed output strands playback (`sudo killall coreaudiod`).
    join: std::sync::Arc<std::sync::Mutex<Option<std::thread::JoinHandle<()>>>>,
}

impl AudioHandle {
    /// The inert handle: sound not requested yet, or no usable output device.
    pub(crate) fn disabled() -> Self {
        Self {
            tx: std::sync::Arc::new(std::sync::Mutex::new(None)),
            muted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            volume: std::sync::Arc::new(std::sync::atomic::AtomicU8::new(100)),
            open: std::sync::Arc::default(),
            no_output: std::sync::Arc::default(),
            join: std::sync::Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// Whether an audio thread runs, its output open or not.
    pub(crate) fn is_enabled(&self) -> bool {
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Push one frame of audio intent. `try_send` — a saturated audio thread
    /// drops frames rather than ever stalling the render loop. A disabled handle drops
    /// it, so callers need no `is_enabled` guard.
    pub(crate) fn frame(&self, frame: AudioFrame) {
        if let Some(tx) = self.tx.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = tx.try_send(frame);
        }
    }

    pub(crate) fn set_muted(&self, muted: bool) {
        self.muted
            .store(muted, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn set_volume(&self, percent: u8) {
        self.volume
            .store(percent, std::sync::atomic::Ordering::Relaxed);
    }

    /// The volume as the mixer takes it, 0..=1.
    pub(crate) fn master(&self) -> f32 {
        f32::from(self.volume.load(std::sync::atomic::Ordering::Relaxed)) / 100.0
    }

    /// The EFFECTIVE silence state — the [`MUTE`](crate::panels::keys::MUTE)
    /// toggle OR'd with pause, since the caller stores the combined value here.
    pub(crate) fn is_muted(&self) -> bool {
        self.muted.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether the user would hear an open output.
    fn wants_output(&self) -> bool {
        !self.is_muted() && self.master() > 0.0
    }

    /// The ONE audibility predicate both painters' footer ♩ indicators read.
    pub(crate) fn is_audible(&self) -> bool {
        self.open.load(std::sync::atomic::Ordering::Relaxed) && self.wants_output()
    }

    #[cfg(feature = "audio")]
    fn set_open(&self, open: bool) {
        self.open.store(open, std::sync::atomic::Ordering::Relaxed);
    }

    fn take_no_output(&self) -> bool {
        self.no_output
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    fn set_tx(&self, tx: Option<mpsc::SyncSender<AudioFrame>>) {
        *self.tx.lock().unwrap_or_else(|e| e.into_inner()) = tx;
    }

    /// (Re)start the audio thread and swap the live sender INTO this handle in
    /// place, so every consumer that cached a clone keeps working. A
    /// feature-off build leaves the handle disabled.
    pub(crate) fn respawn_in_place(&self, volume: u8) {
        self.set_volume(volume);
        #[cfg(feature = "audio")]
        self.spawn(sink::rodio_sink::RodioSink::open);
    }

    /// Start the audio thread, which opens its output through `open`: that can
    /// take long, or never return, and the caller draws the office and reads
    /// the keys.
    #[cfg(feature = "audio")]
    fn spawn<S: AudioSink>(&self, open: impl FnMut() -> Option<S> + Send + 'static) {
        let (tx, rx) = mpsc::sync_channel(64);
        // Before the thread, which clears it on ending.
        self.set_tx(Some(tx));
        let handle = self.clone();
        let started = std::time::SystemTime::now();
        match std::thread::Builder::new()
            .name("pixtuoid-audio".into())
            .spawn(move || {
                // It feeds the music, which drops out once a render runs
                // `MUSIC_AHEAD` late, while agents load the machine. Our
                // inference from Apple's QoS table: user-initiated, "Work
                // that the user has initiated and requires immediate
                // results", not utility, "Work that may take some time to
                // complete and doesn't require an immediate result"
                // (<https://developer.apple.com/library/archive/documentation/Performance/Conceptual/EnergyGuide-iOS/PrioritizeWorkWithQoS.html>).
                // The device plays on its output callback's own thread.
                #[cfg(target_os = "macos")]
                promote_to_user_initiated();
                run_loop(rx, open, &handle, started);
                // Only now, its output closed, may the next press start another.
                handle.set_tx(None);
            }) {
            Ok(join) => *self.join.lock().unwrap_or_else(|e| e.into_inner()) = Some(join),
            Err(e) => {
                self.set_tx(None);
                tracing::warn!(error = %e, "audio: thread spawn failed, running silent");
            }
        }
    }

    /// Stop the device thread SYNCHRONOUSLY: dropping the sole sender makes `run_loop` return
    /// and drop its `RodioSink` (the OS device close); the JOIN makes that Drop finish before
    /// the process exits (see `join`). INVARIANT: only from `AudioController::stop`, after the
    /// painter's loop ended, so no press starts another thread meanwhile.
    pub(crate) fn shutdown(&self) {
        self.set_tx(None);
        let handle = self.join.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(handle) = handle {
            // A hung device close must not hold the exit for good.
            crate::within("audio-join", SHUTDOWN_JOIN_TIMEOUT, move || {
                let _ = handle.join();
            });
        }
    }

    /// Test seam: a live handle, its output open, whose receiver the test drains,
    /// to see what the render path feeds the audio thread.
    #[cfg(test)]
    pub(crate) fn test_pair() -> (Self, mpsc::Receiver<AudioFrame>) {
        let handle = Self::disabled();
        let rx = handle.install_test_channel();
        handle
            .open
            .store(true, std::sync::atomic::Ordering::Relaxed);
        (handle, rx)
    }

    /// Test seam: fill the shared sender in place, as a lazy respawn would.
    #[cfg(test)]
    pub(crate) fn install_test_channel(&self) -> mpsc::Receiver<AudioFrame> {
        let (tx, rx) = mpsc::sync_channel(256);
        self.set_tx(Some(tx));
        rx
    }
}

#[cfg(test)]
const FAKE_TEARDOWN_MS: u64 = 300;

/// Install a fake device thread on `handle` that mirrors `run_loop` (block on the channel,
/// exit on disconnect) but tears down MEASURABLY slowly: a zero-cost teardown lets an
/// un-joined thread pass a join assert by luck. The returned flag flips once teardown ends.
#[cfg(test)]
fn install_slow_fake_device(handle: &AudioHandle) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let rx = handle.install_test_channel();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = std::sync::Arc::clone(&done);
    let thread = std::thread::spawn(move || {
        while rx.recv().is_ok() {}
        std::thread::sleep(std::time::Duration::from_millis(FAKE_TEARDOWN_MS));
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    });
    *handle.join.lock().unwrap() = Some(thread);
    done
}

#[cfg(test)]
pub(crate) fn drain_frames(rx: &mpsc::Receiver<AudioFrame>) -> Vec<AudioFrame> {
    let mut out = Vec::new();
    while let Ok(f) = rx.try_recv() {
        out.push(f);
    }
    out
}

/// How often the audio thread wakes to ramp gains / run schedulers when no
/// frames arrive (frames themselves also wake it).
#[cfg(feature = "audio")]
const TICK_MS: u64 = 50;

/// Upper bound on [`AudioHandle::shutdown`]'s wait for the device thread's teardown. The
/// common case returns within one [`TICK_MS`], but `run_loop` is BLIND to the closed channel
/// while it synthesizes the one-shots and rain at spawn, so a quit landing there must wait
/// that build out: a ceiling under its worst case times the join out and leaves the thread
/// DETACHED, the very failure the join exists to prevent. An output can take longer to open,
/// or hang, and the quit gives up on it.
const SHUTDOWN_JOIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// The production spawn every caller injects — a named fn so they can't drift.
pub(crate) fn respawn(handle: &AudioHandle, volume: u8) {
    handle.respawn_in_place(volume);
}

/// Raise the calling thread to user-initiated QoS, Chromium's `kDefault`
/// (<https://chromium.googlesource.com/chromium/src/+/refs/tags/161.0.8196.1/base/threading/platform_thread_apple.mm#311>).
/// A new thread reads back default QoS (measured on an M1 Max), which "falls between
/// user-initiated and utility"
/// (<https://developer.apple.com/library/archive/documentation/Performance/Conceptual/EnergyGuide-iOS/PrioritizeWorkWithQoS.html>).
/// Elsewhere `kDefault` is no raise: Windows' is `THREAD_PRIORITY_NORMAL`
/// (<https://chromium.googlesource.com/chromium/src/+/refs/tags/161.0.8196.1/base/threading/platform_thread_win.cc#383>),
/// which "All threads are created using"
/// (<https://learn.microsoft.com/en-us/windows/win32/procthread/scheduling-priorities>),
/// and Linux's is nice 0
/// (<https://chromium.googlesource.com/chromium/src/+/refs/tags/161.0.8196.1/base/threading/platform_thread_linux.cc#294>),
/// which an unprivileged thread lowers its nice to only under a suitable `RLIMIT_NICE`
/// (<https://man7.org/linux/man-pages/man2/setpriority.2.html#DESCRIPTION>). Best
/// effort: a refusal leaves the thread as it was.
#[cfg(target_os = "macos")]
pub fn promote_to_user_initiated() {
    // SAFETY: sets the calling thread's own QoS class; nothing is borrowed.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod thread_class_tests {
    /// A promoted thread reads back user-initiated, from a class below it,
    /// and the thread that spawned it keeps its own.
    #[test]
    fn a_promoted_thread_reads_back_the_user_initiated_class() {
        let before = class_of_this_thread();
        let after = std::thread::spawn(|| {
            // SAFETY: sets the calling thread's own QoS class.
            let ok = unsafe {
                libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0)
            };
            assert_eq!(ok, 0);
            assert_ne!(class_of_this_thread(), user_initiated(), "premise: lowered");
            super::promote_to_user_initiated();
            class_of_this_thread()
        })
        .join()
        .expect("the thread ran");
        assert_eq!(after, user_initiated(), "the promoted thread");
        assert_eq!(class_of_this_thread(), before, "only that thread");
    }

    fn class_of_this_thread() -> i64 {
        let (mut class, mut relative) = (libc::qos_class_t::QOS_CLASS_UNSPECIFIED, 0);
        // SAFETY: reads the calling thread's QoS into two locals.
        let ok = unsafe {
            libc::pthread_get_qos_class_np(libc::pthread_self(), &mut class, &mut relative)
        };
        assert_eq!(ok, 0);
        class as i64
    }

    fn user_initiated() -> i64 {
        libc::qos_class_t::QOS_CLASS_USER_INITIATED as i64
    }
}

/// The per-tick dt, CLAMPED to `MAX_DT_S` — the shell's half of the engine's
/// gap-immunity (the wasm painter clamps its `now_ms` delta the same way). A
/// scheduler-starvation gap must not cover seconds and snap a ramp or burst
/// the schedulers.
#[cfg(feature = "audio")]
fn clamped_dt(prev: Instant, now: Instant) -> f32 {
    now.saturating_duration_since(prev)
        .as_secs_f32()
        .min(MAX_DT_S)
}

/// The audio thread body — the DEVICE shell over the shared [`AudioEngine`],
/// which owns all mixing/scheduling. `started` picks the run of songs. Returns
/// once every sender is gone, or once no output opens or the open one is lost,
/// its own output closed.
#[cfg(feature = "audio")]
fn run_loop<S: AudioSink>(
    rx: mpsc::Receiver<AudioFrame>,
    mut open: impl FnMut() -> Option<S>,
    handle: &AudioHandle,
    started: std::time::SystemTime,
) {
    use std::sync::atomic::Ordering::Relaxed;

    let built_at = Instant::now();
    let mut synthesis = Synthesis::new();
    let bank = synthesis.assets();
    let rain = synthesis.rain();
    let mut music = music::MusicProducer::new(started);
    tracing::debug!(
        ms = built_at.elapsed().as_millis(),
        "audio: one-shots + rain synthesized"
    );

    let mut engine = AudioEngine::new(handle.master());
    let mut last_step = Instant::now();
    // Open only while the office can be heard: macOS won't idle-sleep over an
    // open output, silent or not (CoreAudio's AudioHardware.h,
    // `kAudioHardwarePropertySleepingIsAllowed`).
    let mut device: Option<S> = None;

    loop {
        if device.is_none() && handle.wants_output() {
            let Some(mut opened) = open() else {
                handle.no_output.store(true, Relaxed);
                break;
            };
            // The door chimes of the frames queued meanwhile would ring at once.
            while rx.try_recv().is_ok() {}
            opened.start_loop(LoopStem::Rain, std::sync::Arc::clone(&rain));
            opened.start_music(music.reader());
            device = Some(opened);
            handle.set_open(true);
        }

        let msg = rx.recv_timeout(std::time::Duration::from_millis(TICK_MS));
        engine.set_muted(handle.is_muted());
        engine.set_master(handle.master());

        let now = Instant::now();
        let dt = clamped_dt(last_step, now);
        last_step = now;

        let frame = match msg {
            Ok(frame) => Some(frame),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };

        let cmds = engine.tick(dt, frame);
        let Some(sink) = &mut device else { continue };
        // Not reopened: another output could be the speakers, right after a
        // headset came off. A Mac, Windows and PipeWire move there by themselves
        // (<https://github.com/RustAudio/cpal/blob/v0.18.2/src/host/coreaudio/macos/mod.rs#L255-L259>,
        // <https://github.com/RustAudio/cpal/blob/v0.18.2/src/host/wasapi/device.rs#L346-L350>,
        // <https://github.com/PipeWire/wireplumber/blob/0.5.21/docs/rst/policies/linking.rst?plain=1#L94-L101>).
        if sink.lost() {
            handle.no_output.store(true, Relaxed);
            break;
        }
        let faded =
            cmds.gains.iter().all(|&g| g == 0.0) && cmds.music.is_none_or(|m| m.gain == 0.0);
        let heard = play(cmds, sink, &mut music, &bank);
        if heard > 0 {
            tracing::debug!(frames = heard, "audio: the music underran");
        }
        if faded && !handle.wants_output() {
            device = None;
            handle.set_open(false);
        }
    }
    handle.set_open(false);
}

/// Flush one tick's commands to `device` and the `music`; returns the music
/// frames the listener heard as silence since the last tick.
#[cfg(feature = "audio")]
fn play(
    cmds: pixtuoid_scene::audio::TickCommands,
    device: &mut impl AudioSink,
    music: &mut music::MusicProducer,
    bank: &pixtuoid_scene::audio::bank::AssetBank,
) -> u64 {
    for (stem, gain) in LoopStem::ALL.into_iter().zip(cmds.gains) {
        device.set_loop_gain(stem, gain);
    }
    for play in cmds.plays {
        device.play_once(bank.sample(play.pool, play.index), play.gain);
    }
    music.tick(cmds.music)
}

#[cfg(all(test, feature = "audio"))]
mod tests {
    use super::*;
    use pixtuoid_scene::audio::StemLevels;
    use std::sync::Arc;

    /// The outputs an audio thread opened, and what it did to them.
    #[derive(Default)]
    struct Outputs {
        seen: std::sync::Mutex<Seen>,
        progress: std::sync::Condvar,
    }

    #[derive(Default)]
    struct Seen {
        opened: usize,
        closed: usize,
        /// Whether the open output says it was lost.
        lost: bool,
        sink: sink::NullSink,
    }

    impl Outputs {
        fn note(&self, f: impl FnOnce(&mut Seen)) {
            f(&mut self.seen.lock().unwrap());
            self.progress.notify_all();
        }

        /// Block until `done`. UNBOUNDED on purpose: nextest's `terminate-after`
        /// names a stuck loop, and an in-test deadline is the one flakiness knob
        /// it cannot reach.
        fn wait(&self, done: impl Fn(&Seen) -> bool) {
            let mut seen = self.seen.lock().unwrap();
            while !done(&seen) {
                seen = self.progress.wait(seen).unwrap();
            }
        }

        /// The open an audio thread is handed.
        fn opener(self: &Arc<Self>) -> impl FnMut() -> Option<Output> + Send + 'static {
            let outputs = Arc::clone(self);
            move || {
                outputs.note(|s| s.opened += 1);
                Some(Output(Arc::clone(&outputs)))
            }
        }
    }

    struct Output(Arc<Outputs>);

    impl AudioSink for Output {
        fn start_loop(&mut self, stem: LoopStem, samples: Arc<Vec<f32>>) {
            self.0.note(|s| s.sink.start_loop(stem, samples));
        }
        fn start_music(&mut self, reader: music::MusicReader) {
            self.0.note(|s| s.sink.start_music(reader));
        }
        fn set_loop_gain(&mut self, stem: LoopStem, gain: f32) {
            self.0.note(|s| s.sink.set_loop_gain(stem, gain));
        }
        fn play_once(&mut self, samples: Arc<Vec<f32>>, gain: f32) {
            self.0.note(|s| s.sink.play_once(samples, gain));
        }
        fn lost(&self) -> bool {
            self.0.seen.lock().unwrap().lost
        }
    }

    impl Drop for Output {
        fn drop(&mut self) {
            self.0.note(|s| s.closed += 1);
        }
    }

    /// Wait for the audio thread to end by itself.
    fn ended(handle: &AudioHandle) {
        let thread = handle.join.lock().unwrap().take();
        thread.expect("an audio thread").join().unwrap();
    }

    /// [`AudioHandle::shutdown`] without its time limit, which a busy machine
    /// can outlast.
    fn quit(handle: &AudioHandle) {
        handle.set_tx(None);
        ended(handle);
    }

    #[test]
    fn run_loop_starts_rain_and_music_plays_events_and_exits_on_disconnect() {
        let outputs = Arc::new(Outputs::default());
        let handle = AudioHandle::disabled();
        handle.spawn(outputs.opener());
        // Frames queued before the output opened are dropped.
        outputs.wait(|s| s.sink.music.is_some());

        // Rain stays 0 so no scheduler one-shot can race the count — only the
        // two frame events are audible.
        let ring = |events| {
            handle.frame(AudioFrame {
                stems: StemLevels::default(),
                events,
                music: Default::default(),
            });
        };
        ring(vec![OneShot::DoorChime, OneShot::PrinterWhir]);
        // The mute lands BETWEEN the frames.
        outputs.wait(|s| s.sink.one_shots == 2);
        assert!(handle.is_audible());
        handle.set_muted(true);
        ring(vec![OneShot::DoorChime, OneShot::VendingDrop]);
        quit(&handle);

        let seen = outputs.seen.lock().unwrap();
        assert_eq!(
            seen.closed, 1,
            "run_loop must DROP its device when the channel closes — that Drop is \
             the RodioSink closing the OS output; a refactor that leaked it would \
             re-strand audio on quit (the bug shutdown()'s join exists to force)"
        );
        assert_eq!(seen.sink.loops_started, [LoopStem::Rain]);
        assert!(
            seen.sink.music.as_ref().is_some_and(|m| m.queued() > 0),
            "the music renders once a frame asks for it"
        );
        assert_eq!(
            seen.sink.one_shots, 2,
            "the unmuted frame's 2 events played; the post-mute frame's 2 did not"
        );
    }

    #[test]
    fn the_output_is_open_only_while_the_office_can_be_heard() {
        let outputs = Arc::new(Outputs::default());
        let mut open = outputs.opener();
        let handle = AudioHandle::disabled();
        let (tell, audible_at_open) = mpsc::channel();
        let asked = handle.clone();
        handle.spawn(move || {
            tell.send(asked.is_audible()).unwrap();
            open()
        });
        outputs.wait(|s| s.sink.music.is_some());
        handle.frame(AudioFrame::default());
        handle.set_muted(true);
        outputs.wait(|s| s.closed == 1);
        assert!(handle.is_enabled(), "the thread keeps the song");

        handle.set_muted(false);
        outputs.wait(|s| s.sink.loops_started.len() == 2);
        handle.set_volume(0);
        outputs.wait(|s| s.closed == 2);
        quit(&handle);
        assert_eq!(outputs.seen.lock().unwrap().opened, 2);
        assert_eq!(audible_at_open.iter().collect::<Vec<_>>(), [false, false]);
    }

    #[test]
    fn a_chime_sent_while_the_output_opens_never_rings() {
        let outputs = Arc::new(Outputs::default());
        let mut open = outputs.opener();
        let (answer, answered) = mpsc::channel::<()>();
        let handle = AudioHandle::disabled();
        handle.spawn(move || {
            answered.recv().expect("the output's answer");
            open()
        });
        let chime = || {
            handle.frame(AudioFrame {
                events: vec![OneShot::DoorChime],
                ..Default::default()
            });
        };
        chime();
        answer.send(()).unwrap();
        outputs.wait(|s| s.sink.music.is_some());
        chime();
        outputs.wait(|s| s.sink.one_shots >= 1);
        quit(&handle);
        assert_eq!(outputs.seen.lock().unwrap().sink.one_shots, 1);
    }

    /// The caller draws the office and reads the keys, and an output can take
    /// long to open, or never answer.
    #[test]
    fn the_output_opens_off_the_callers_thread() {
        let (tell, opened_on) = mpsc::channel();
        let handle = AudioHandle::disabled();
        handle.spawn(move || {
            tell.send(std::thread::current().id()).unwrap();
            None::<sink::NullSink>
        });
        let opened_on = opened_on.recv().expect("the output was asked for");
        assert_ne!(opened_on, std::thread::current().id());
        ended(&handle);
        assert!(!handle.is_enabled(), "the next press tries again");
        assert!(handle.take_no_output());
    }

    #[test]
    fn a_lost_output_is_closed_and_leaves_the_next_press_to_open_another() {
        let outputs = Arc::new(Outputs::default());
        let handle = AudioHandle::disabled();
        handle.spawn(outputs.opener());
        outputs.wait(|s| s.sink.music.is_some());
        assert!(!handle.take_no_output());
        outputs.note(|s| s.lost = true);
        ended(&handle);
        assert!(!handle.is_audible(), "no ♩ over silence");
        assert!(!handle.is_enabled());
        assert!(handle.take_no_output());
        let seen = outputs.seen.lock().unwrap();
        assert_eq!((seen.opened, seen.closed), (1, 1));
    }

    #[test]
    fn clamped_dt_caps_a_stall_gap_but_passes_a_normal_tick() {
        let t0 = Instant::now();
        assert_eq!(
            clamped_dt(t0, t0 + std::time::Duration::from_secs(2)),
            MAX_DT_S,
            "a multi-second stall clamps to the ceiling"
        );
        let dt = clamped_dt(t0, t0 + std::time::Duration::from_millis(20));
        assert!(
            (dt - 0.020).abs() < 1e-4,
            "a normal tick passes through: {dt}"
        );
    }
}

/// The LISTEN gate: renders the office at each busy-ness tier, across dusk and
/// in rain, through the REAL mixer/schedulers/synth, the music's ring and the
/// device's [`sink::limited`] output into wav files for the owner's audition.
/// `#[ignore]` — run explicitly:
/// `just test -p pixtuoid --lib audio::listen_gate --run-ignored only --no-capture`
#[cfg(all(test, feature = "audio"))]
mod listen_gate {
    use super::*;
    use pixtuoid_scene::audio::bank::AssetBank;
    use pixtuoid_scene::audio::{SAMPLE_RATE, music_controls, stem_levels};
    use std::io::Write;
    use std::sync::Arc;

    /// Sample-accurate mixdown of loops, one-shots and the music into one
    /// master buffer, as a mono device hears it: the music folded as
    /// `MusicSource` folds it on a 1-channel bus.
    struct OfflineSink {
        master: Vec<f32>,
        loops: Vec<(Arc<Vec<f32>>, f32)>, // (samples, current gain)
        loop_ids: Vec<LoopStem>,
        music: Option<music::MusicReader>,
        write_pos_samples: usize,
    }

    impl OfflineSink {
        fn new(secs: f32) -> Self {
            Self {
                master: vec![0.0; (secs * SAMPLE_RATE as f32) as usize],
                loops: Vec::new(),
                loop_ids: Vec::new(),
                music: None,
                write_pos_samples: 0,
            }
        }

        fn advance(&mut self, n: usize) {
            for i in 0..n {
                let at = self.write_pos_samples + i;
                if at >= self.master.len() {
                    return;
                }
                for (samples, gain) in &self.loops {
                    self.master[at] += samples[at % samples.len()] * gain;
                }
                if let Some(music) = &mut self.music {
                    self.master[at] += music::fold(music.next_frame());
                }
            }
            self.write_pos_samples += n;
        }
    }

    impl AudioSink for OfflineSink {
        fn start_loop(&mut self, stem: LoopStem, samples: Arc<Vec<f32>>) {
            self.loops.push((samples, 0.0));
            self.loop_ids.push(stem);
        }
        fn start_music(&mut self, reader: music::MusicReader) {
            self.music = Some(reader);
        }
        fn set_loop_gain(&mut self, stem: LoopStem, gain: f32) {
            if let Some(i) = self.loop_ids.iter().position(|s| *s == stem) {
                self.loops[i].1 = gain;
            }
        }
        fn play_once(&mut self, samples: Arc<Vec<f32>>, gain: f32) {
            for (i, &s) in samples.iter().enumerate() {
                if let Some(slot) = self.master.get_mut(self.write_pos_samples + i) {
                    *slot += s * gain;
                }
            }
        }
    }

    fn write_wav(path: &std::path::Path, samples: &[f32]) {
        let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
        let data_len = (samples.len() * 2) as u32;
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        bytes.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for &s in samples {
            let clipped = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
            bytes.extend_from_slice(&clipped.to_le_bytes());
        }
        std::fs::File::create(path)
            .unwrap()
            .write_all(&bytes)
            .unwrap();
    }

    /// One audition: an office of `running` agents under `rain`, its sky's
    /// nightfall at each second, its one-shots, and its length.
    struct Row<'a> {
        name: &'a str,
        running: usize,
        rain: f32,
        nightfall: fn(f32) -> f32,
        events_at: &'a [(f32, OneShot)],
        secs: f32,
    }

    /// When every row's music starts, so the rows differ only in their office.
    const STARTED: std::time::SystemTime = std::time::UNIX_EPOCH;

    fn render(bank: &AssetBank, rain_bed: &Arc<Vec<f32>>, row: &Row) -> Vec<f32> {
        let counts = pixtuoid_scene::tally::StateCounts {
            running: row.running,
            requires_action: 0,
            idle: 0,
            exiting: 0,
            total: row.running,
        };
        let mut sink = OfflineSink::new(row.secs);
        sink.start_loop(LoopStem::Rain, Arc::clone(rain_bed));
        let (mut music, reader) = music::stream(STARTED);
        sink.start_music(reader);
        // Drive the SAME shared `AudioEngine` the app runs, so the audition
        // mixes exactly what ships (incl. the production bus trim).
        let mut engine = AudioEngine::new(1.0);
        let step_s = 0.05f32;
        let step_n = (step_s * SAMPLE_RATE as f32) as usize;
        let mut fired = vec![false; row.events_at.len()];
        let mut now_s = 0.0f32;
        while now_s < row.secs {
            let mut events = Vec::new();
            for (i, (at, ev)) in row.events_at.iter().enumerate() {
                if !fired[i] && now_s >= *at {
                    fired[i] = true;
                    events.push(*ev);
                }
            }
            let frame = AudioFrame {
                stems: stem_levels(&counts, row.rain),
                events,
                music: music_controls(&counts, (row.nightfall)(now_s), row.rain),
            };
            play(
                engine.tick(step_s, Some(frame)),
                &mut sink,
                &mut music,
                bank,
            );
            sink.advance(step_n);
            now_s += step_s;
        }
        sink::limited(sink::mono(&sink.master)).collect()
    }

    #[test]
    #[ignore = "the LISTEN gate: renders audition wavs for the owner's ears"]
    fn render_listen_gate_wavs() {
        let out = std::env::temp_dir().join("pixtuoid-audio-audition");
        std::fs::create_dir_all(&out).unwrap();
        let mut synthesis = Synthesis::new();
        let bank = synthesis.assets();
        let rain_bed = synthesis.rain();
        let volley = [
            (5.0, OneShot::DoorChime),
            (10.0, OneShot::PrinterWhir),
            (15.0, OneShot::VendingDrop),
        ];
        // The limiter's worst case: every appliance at once, over and over, on
        // the busiest tier in a storm.
        let pileup: Vec<(f32, OneShot)> = (0..8u8)
            .flat_map(|k| {
                let at = 5.0 + f32::from(k) * 1.5;
                [
                    OneShot::DoorChime,
                    OneShot::PrinterWhir,
                    OneShot::VendingDrop,
                ]
                .map(|e| (at, e))
            })
            .collect();
        let day: fn(f32) -> f32 = |_| 0.0;
        let night: fn(f32) -> f32 = |_| 1.0;
        // Through the first minute, so the next song is the night family's.
        let dusk: fn(f32) -> f32 = |t| (t / 60.0).min(1.0);
        let row = |name, running, rain, nightfall, events_at, secs| Row {
            name,
            running,
            rain,
            nightfall,
            events_at,
            secs,
        };
        for row in [
            row("tier_1_empty", 0, 0.0, day, &[][..], 60.0),
            row("tier_2_moderate", 1, 0.0, day, &[][..], 60.0),
            row("tier_3_busy_oneshot_volley", 3, 0.0, day, &volley[..], 60.0),
            row("tier_4_rainy_busy", 3, 1.0, day, &[][..], 60.0),
            row("tier_5_rainy_busy_pileup", 3, 1.0, day, &pileup[..], 60.0),
            row("dusk_moderate", 1, 0.0, dusk, &[][..], 240.0),
            // The rain stem over the music the rain darkens, at night.
            row("night_rain_moderate", 1, 1.0, night, &[][..], 120.0),
        ] {
            let buf = render(&bank, &rain_bed, &row);
            assert!(
                buf.iter().any(|&s| s.abs() > 0.01),
                "{}: every row is audible",
                row.name
            );
            write_wav(&out.join(format!("{}.wav", row.name)), &buf);
        }
        println!("LISTEN GATE wavs at: {}", out.display());
    }
}
