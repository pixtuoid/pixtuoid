//! Each painter's loop's per-surface UI state, `run_tui`'s and the floating
//! window's: [`UiState`] owns each modal surface's open/close transitions,
//! projects the dispatch-facing [`ModalState`] (one source of truth instead of
//! an ad-hoc literal per key event), and computes the per-frame renderer
//! mirrors ([`RenderFrames`]). The loop keeps its painter's lifecycle and every
//! renderer/config side effect; a change of the sources, and a read of the
//! Sources panel's rows, runs off the loop ([`super::PanelJob`]).

use std::time::{Instant, SystemTime};

use pixtuoid_core::source::manager::SourceDeath;
use pixtuoid_core::state::{SceneState, SlotLabel};
use pixtuoid_scene::look::LookKind;
use pixtuoid_scene::theme;

use super::{ModalState, connection, dashboard, welcome};
use connection::{ConnectionFrame, ConnectionRow, ConnectionUi};
use dashboard::{DashboardFrame, DashboardUi};
use welcome::{OnboardingFrame, WelcomeUi};

/// One frame's renderer mirrors — bundling them keeps the compute (here) and
/// the push (one call in the loop) from drifting apart per surface.
#[derive(Debug, Default)]
pub struct RenderFrames {
    pub appearance: AppearanceFrame,
    pub version_popup: VersionPopupFrame,
    pub help_open: bool,
    /// The office's clock is held.
    pub paused: bool,
    /// [`footer_warning`]'s.
    pub warning: Option<String>,
    pub dashboard: DashboardFrame,
    pub connection: ConnectionFrame,
    pub onboarding: OnboardingFrame,
}

/// What the appearance picker sets: a theme, and the look where the run can
/// switch looks.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AppearancePick {
    /// Its index in [`theme::ALL_THEMES`].
    pub theme: usize,
    /// `None` where the run draws one look only, whose picker has no look row.
    pub look: Option<LookKind>,
}

/// The appearance picker: whether it is open, and what it shows, or would.
#[derive(Debug, Default, Clone, Copy)]
pub struct AppearanceFrame {
    pub open: bool,
    pub shown: AppearancePick,
}

/// The version popup: whether it is open, and what its title says.
#[derive(Debug, Default, Clone)]
pub struct VersionPopupFrame {
    pub open: bool,
    /// This run's boot crossed an upgrade, which the title says.
    pub upgraded: bool,
}

impl RenderFrames {
    /// Every panel closed: a still's.
    pub(crate) fn closed() -> &'static Self {
        static CLOSED: std::sync::LazyLock<RenderFrames> =
            std::sync::LazyLock::new(RenderFrames::default);
        &CLOSED
    }

    /// Its panels as `paint_overlays` draws them, `host_keys` after the help's
    /// shared rows.
    /// The one place a frame's panels become an
    /// [`OverlayFrame`](super::OverlayFrame).
    pub(crate) fn overlays(
        &self,
        host_keys: &'static [super::widgets::Shortcut],
    ) -> super::OverlayFrame<'_> {
        super::OverlayFrame {
            appearance: self.appearance,
            dashboard: &self.dashboard,
            connection: &self.connection,
            version_popup: &self.version_popup,
            help_open: self.help_open,
            host_keys,
            onboarding: &self.onboarding,
        }
    }

    /// Whether a panel is open, and so takes the keys.
    pub(crate) fn any_open(&self) -> bool {
        self.overlays(&[]).any_open()
    }
}

/// The per-surface UI state. Fields stay `pub(crate)` where the loop's I/O arms
/// read/write them directly: state lives here, side effects stay in the loop.
pub(crate) struct UiState {
    // First-run onboarding "move-in" overlay (TOP of the modal precedence
    // chain). It is "open" exactly while `onboarding_opened_at` is `Some`, which
    // is also the clock its painter's typewriter reads.
    pub(crate) onboarding_ui: WelcomeUi,
    onboarding_opened_at: Option<Instant>,
    /// `(fade start, the dim the open ramp was interrupted at)`.
    onboarding_closing_at: Option<(Instant, pixtuoid_scene::look::Dim)>,
    version_popup_open: bool,
    /// [`resolve_version_popup`]'s answer, before the onboarding could hold the
    /// popup back.
    upgraded: bool,
    help_open: bool,
    /// The pause (toggled by [`PAUSE`](super::keys::PAUSE)): while paused, `now()`
    /// returns the frozen instant so every clock-driven animation (and the
    /// dashboard marquee) holds still.
    pause: pixtuoid_scene::anim::PauseClock,
    /// `$PIXTUOID_FAKE_NOW`'s instant, Unix seconds, and when it was read:
    /// the clock `just pace-check` starts at a transition or at dusk, read
    /// nowhere else.
    fake_now: Option<(Instant, SystemTime)>,
    /// The appearance picker's preview while it is open.
    pub(crate) appearance: Option<AppearancePick>,
    /// The committed appearance, which a cancel reverts to.
    pub(crate) saved: AppearancePick,
    pub(crate) dashboard: DashboardUi,
    pub(crate) connection: ConnectionUi,
    /// The panel job running off the loop, until its result lands.
    pub(crate) running_job: Option<super::PanelJob>,
    /// The settings changed this run whose last save failed.
    unsaved: enum_map::EnumMap<crate::config::Setting, bool>,
    drift: crate::doctor::DriftSeen,
    socket_path: std::path::PathBuf,
    /// Where the warn-floor log lives, for the Sources panel; `None` for a
    /// preview, which has no run.
    log: Option<crate::run_log::LogLocation>,
}

/// What a painter's loop hands its panels at boot.
pub(crate) struct Boot<'a> {
    pub(crate) theme: &'static theme::Theme,
    /// Whether the onboarding may open ([`crate::sources::is_first_run`]).
    pub(crate) first_run: bool,
    pub(crate) config_path: &'a std::path::Path,
    pub(crate) socket_path: std::path::PathBuf,
    pub(crate) log: crate::run_log::LogLocation,
    pub(crate) drift: crate::doctor::DriftSeen,
    /// The look the run starts in, where it can switch looks.
    pub(crate) look: Option<LookKind>,
}

/// `$PIXTUOID_FAKE_NOW`'s clock, said once at warn: a stray export would
/// otherwise skew the sky and the weather unseen.
fn fake_now() -> Option<(Instant, SystemTime)> {
    let set = pixtuoid_core::platform::text_env("PIXTUOID_FAKE_NOW")?;
    let Some(at) =
        set.trim().parse::<u64>().ok().and_then(|secs| {
            SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(secs))
        })
    else {
        tracing::warn!(value = ?set, "PIXTUOID_FAKE_NOW is not a Unix second this clock holds: the clock is now");
        return None;
    };
    tracing::warn!(at = ?at, "the clock starts at PIXTUOID_FAKE_NOW, not now");
    Some((Instant::now(), at))
}

impl UiState {
    /// The panels a run opens with: the onboarding on a first run that finds
    /// an agent CLI to connect, else the version popup when this version is
    /// new to the config at `boot.config_path`.
    pub(crate) fn boot(boot: Boot<'_>) -> Self {
        let detected = if boot.first_run {
            crate::sources::detect_sources()
        } else {
            Vec::new()
        };
        Self::boot_with(
            boot,
            WelcomeUi::from_detected(&detected),
            &semver::Version::parse(env!("CARGO_PKG_VERSION"))
                .expect("CARGO_PKG_VERSION is SemVer"),
        )
    }

    /// [`Self::boot`] with the onboarding and this build's version injected.
    fn boot_with(boot: Boot<'_>, onboarding_ui: WelcomeUi, current: &semver::Version) -> Self {
        let upgraded = resolve_version_popup(boot.config_path, current);
        // Yields to the onboarding but still STAMPS `last_seen_version`: gated on
        // the overlay SHOWING, not on `first_run`, which a no-CLI user carries
        // forever.
        let pops_up = upgraded && onboarding_ui.is_empty();
        let mut ui = Self::new(
            boot.theme,
            onboarding_ui,
            boot.socket_path,
            Some(boot.log),
            boot.drift,
        );
        ui.upgraded = upgraded;
        ui.saved.look = boot.look;
        if pops_up {
            ui.open_version_popup();
        }
        ui
    }

    pub(crate) fn new(
        boot_theme: &'static theme::Theme,
        onboarding_ui: WelcomeUi,
        socket_path: std::path::PathBuf,
        log: Option<crate::run_log::LogLocation>,
        drift: crate::doctor::DriftSeen,
    ) -> Self {
        let onboarding_opened_at = (!onboarding_ui.is_empty()).then(Instant::now);
        let theme = theme::ALL_THEMES
            .iter()
            .position(|t| std::ptr::eq(*t, boot_theme))
            .expect("the boot theme is one of ALL_THEMES");
        Self {
            onboarding_ui,
            onboarding_opened_at,
            onboarding_closing_at: None,
            version_popup_open: false,
            upgraded: false,
            help_open: false,
            pause: pixtuoid_scene::anim::PauseClock::default(),
            fake_now: fake_now(),
            appearance: None,
            saved: AppearancePick { theme, look: None },
            dashboard: DashboardUi::default(),
            connection: ConnectionUi::default(),
            running_job: None,
            unsaved: enum_map::EnumMap::default(),
            drift,
            socket_path,
            log,
        }
    }

    /// The dispatch-facing modal snapshot — THE projection: no surface's open
    /// flag has a second home.
    pub(crate) fn modal(&self) -> ModalState {
        ModalState {
            onboarding_open: self.onboarding_open(),
            onboarding_busy: self.onboarding_open() && self.running_job.is_some(),
            help_open: self.help_open,
            version_popup_open: self.version_popup_open,
            appearance: self.appearance,
            dashboard_open: self.dashboard.open,
            connection_open: self.connection.open,
            connection_confirm: self.connection.confirm.is_some(),
        }
    }

    /// This frame's time: [`Self::wall`], or the instant the pause began.
    pub(crate) fn now(&mut self) -> SystemTime {
        let wall = self.wall();
        self.pause.now(wall)
    }

    /// `$PIXTUOID_FAKE_NOW`'s clock or the real one, running on while paused:
    /// an office's wait read against the frozen instant would never pass a
    /// change scheduled just after it, and repaint at that gap for the whole
    /// pause.
    pub(crate) fn wall(&self) -> SystemTime {
        self.fake_now
            .and_then(|(read, at)| at.checked_add(read.elapsed()))
            .unwrap_or_else(SystemTime::now)
    }

    pub(crate) fn toggle_pause(&mut self) {
        self.pause.toggle();
    }

    pub(crate) fn paused(&self) -> bool {
        self.pause.paused()
    }

    pub(crate) fn toggle_help(&mut self) {
        self.help_open = !self.help_open;
    }

    pub(crate) fn close_help(&mut self) {
        self.help_open = false;
    }

    pub(crate) fn help_open(&self) -> bool {
        self.help_open
    }

    pub(crate) fn dismiss_version_popup(&mut self) {
        self.version_popup_open = false;
    }

    pub(crate) fn open_version_popup(&mut self) {
        self.version_popup_open = true;
    }

    pub(crate) fn open_appearance(&mut self) {
        self.appearance = Some(self.saved);
    }

    pub(crate) fn preview_theme(&mut self, idx: usize) {
        if let Some(open) = &mut self.appearance {
            open.theme = idx;
        }
    }

    /// Preview `look`, where the picker has a look row.
    pub(crate) fn preview_look(&mut self, look: LookKind) {
        if let Some(open) = &mut self.appearance {
            open.look = open.look.map(|_| look);
        }
    }

    /// Enter in the picker: close, keeping what it showed, which it returns.
    pub(crate) fn commit_appearance(&mut self) -> Option<AppearancePick> {
        let committed = self.appearance.take()?;
        self.saved = committed;
        Some(committed)
    }

    /// Esc in the picker: close and return the saved appearance to revert to.
    pub(crate) fn cancel_appearance(&mut self) -> AppearancePick {
        self.appearance = None;
        self.saved
    }

    /// Hold a failed save in the footer until a later save of its setting is written:
    /// the warn-floor log is no user surface in either painter (the TUI's alternate
    /// screen owns the terminal).
    pub(crate) fn note_save(&mut self, outcome: crate::config::SaveOutcome) {
        self.unsaved[outcome.setting] = !outcome.written;
    }

    pub(crate) fn toggle_dashboard(&mut self, scene: &SceneState) {
        self.dashboard.open = !self.dashboard.open;
        if self.dashboard.open {
            self.dashboard_rows(scene);
        }
    }

    /// The list's rows, its selection put on one of them: a fold or an exit can
    /// take its row away, and the keys of one frame all read the list before
    /// the next frame does.
    fn dashboard_rows(&mut self, scene: &SceneState) -> Vec<dashboard::DashboardRow> {
        let rows = dashboard::build_dashboard_rows(scene, &self.dashboard.folds);
        self.dashboard.selected =
            dashboard::reanchor_selection(scene, &rows, self.dashboard.selected);
        rows
    }

    pub(crate) fn close_dashboard(&mut self) {
        self.dashboard.open = false;
    }

    pub(crate) fn dashboard_move(&mut self, scene: &SceneState, delta: i32) {
        let rows = self.dashboard_rows(scene);
        self.dashboard.selected = dashboard::move_selection(&rows, self.dashboard.selected, delta);
    }

    /// `←/h`: collapse the root the selection is under, or is.
    pub(crate) fn dashboard_fold_left(&mut self, scene: &SceneState) {
        let rows = self.dashboard_rows(scene);
        if let Some(sel) = self.dashboard.selected
            && let Some(at) = rows.iter().position(|r| r.agent_id == sel)
            && let Some(root) = rows[..=at].iter().rfind(|r| r.depth == 0)
            && root.can_fold()
        {
            self.dashboard.folds.fold_all([root.agent_id]);
        }
    }

    /// `→/l`: expand the selected root.
    pub(crate) fn dashboard_fold_right(&mut self, scene: &SceneState) {
        let rows = self.dashboard_rows(scene);
        if let Some(sel) = self.dashboard.selected
            && rows.iter().any(|r| r.agent_id == sel && r.can_fold())
        {
            self.dashboard.folds.unfold_all([sel]);
        }
    }

    /// [`keys::DASHBOARD_FOLD_ALL`](super::keys::DASHBOARD_FOLD_ALL): fold-all / unfold-all toggle
    /// across every root that has subagents.
    pub(crate) fn dashboard_fold_all(&mut self, scene: &SceneState) {
        let mut roots = self.dashboard_rows(scene);
        roots.retain(dashboard::DashboardRow::can_fold);
        let any_expanded = roots.iter().any(|r| !r.collapsed);
        let roots = roots.iter().map(|r| r.agent_id);
        if any_expanded {
            self.dashboard.folds.fold_all(roots);
        } else {
            self.dashboard.folds.unfold_all(roots);
        }
    }

    /// `Enter`: close and return the selected agent's floor (if resolvable)
    /// for the loop to navigate to.
    pub(crate) fn dashboard_jump(&mut self, scene: &SceneState) -> Option<usize> {
        let rows = self.dashboard_rows(scene);
        let selected = self.dashboard.selected;
        let floor = selected.and_then(|sel| dashboard::resolve_floor(&rows, sel));
        self.dashboard.open = false;
        floor
    }

    /// [`keys::DASHBOARD_FOCUS`](super::keys::DASHBOARD_FOCUS): the selected
    /// row's agent, for the focus-jump. The panel STAYS open — focusing a
    /// terminal is a glance-and-return action, unlike Enter's floor navigation
    /// which closes to show it.
    pub(crate) fn dashboard_focus(&mut self, scene: &SceneState) -> Option<pixtuoid_core::AgentId> {
        self.dashboard_rows(scene);
        self.dashboard.selected
    }

    /// Open the Sources panel on `rows`: kept from its last job, else the
    /// [placeholders](connection::placeholder_rows), which a
    /// [`Refresh`](super::PanelJob::Refresh) then replaces; never rebuilt per
    /// frame.
    pub(crate) fn open_connection(&mut self, rows: Vec<ConnectionRow>) {
        self.connection.open = true;
        self.connection.confirm = None;
        self.connection.rows = rows;
        self.connection.selected =
            connection::move_selection(&self.connection.rows, self.connection.selected, 0);
        self.connection.last_result = None;
    }

    /// Park the selection on `source_id`'s row, leaving it where it is when the
    /// panel has no such row. `open_connection` deliberately CARRIES the previous
    /// index, so a caller that opens the panel about ONE source has to say which;
    /// otherwise the [`keys::SOURCE_TOGGLE`](super::keys::SOURCE_TOGGLE) and
    /// [`keys::SOURCE_RECONNECT`](super::keys::SOURCE_RECONNECT) it offers act on
    /// an unrelated row. Unlike `connection_move` this keeps
    /// `last_result` — the reason the panel opened.
    pub(crate) fn select_connection_source(&mut self, source_id: &str) {
        if let Some(idx) = self
            .connection
            .rows
            .iter()
            .position(|r| r.source_id == source_id)
        {
            self.connection.selected = idx;
        }
    }

    pub(crate) fn connection_move(&mut self, delta: i32) {
        self.connection.selected =
            connection::move_selection(&self.connection.rows, self.connection.selected, delta);
        self.connection.last_result = None;
    }

    pub(crate) fn cancel_connection_confirm(&mut self) {
        self.connection.confirm = None;
    }

    pub(crate) fn close_connection(&mut self) {
        self.connection.open = false;
        self.connection.confirm = None;
    }

    pub(crate) fn onboarding_open(&self) -> bool {
        self.onboarding_opened_at.is_some()
    }

    /// Whether an overlay that moves with the clock shows: the onboarding,
    /// its dim ramping, its text typing and its caret blinking while it is
    /// open, and its dim fading after; or the dashboard's or Sources panel's
    /// marquee.
    pub(crate) fn overlay_moves(&self) -> bool {
        self.onboarding_opened_at.is_some()
            || self.onboarding_closing_at.is_some()
            || self.dashboard.open
            || self.connection.open
    }

    /// Show every row of an onboarding card still typing them out; whether it
    /// was. Until it has, the card names neither the CLIs a confirm connects
    /// nor the key that confirms.
    pub(crate) fn show_onboarding_rows(&mut self) -> bool {
        let shown = super::widgets::rows_shown_after(self.onboarding_ui.rows.len());
        let typing = |opened: &Instant| opened.elapsed() < shown;
        let Some(opened) = self.onboarding_opened_at.filter(typing) else {
            return false;
        };
        self.onboarding_opened_at = Some(Instant::now().checked_sub(shown).unwrap_or(opened));
        true
    }

    /// Confirm/skip both end the overlay the same way: card gone, close fade
    /// armed from the open ramp's current dim.
    pub(crate) fn close_onboarding(&mut self) {
        self.onboarding_closing_at = self.onboarding_opened_at.take().map(|o| {
            (
                Instant::now(),
                welcome::dim_opening(o.elapsed().as_millis() as u64),
            )
        });
    }

    /// Compute this frame's renderer mirrors from the live scene + source deaths
    /// snapshot. Mutates the pieces that are themselves per-frame state: the
    /// dashboard reanchor/scroll clamp and the onboarding close-fade expiry.
    pub(crate) fn build_frames(
        &mut self,
        now: SystemTime,
        scene: &SceneState,
        deaths: &[SourceDeath],
        no_output: bool,
    ) -> RenderFrames {
        let unsaved: Vec<&str> = self
            .unsaved
            .iter()
            .filter(|&(_, &failed)| failed)
            .map(|(setting, _)| setting.name())
            .collect();
        let warning = footer_warning(deaths, &unsaved, no_output, &self.drift.prefixes());

        let dashboard_frame = if self.dashboard.open {
            let rows = self.dashboard_rows(scene);
            self.dashboard.scroll = dashboard::clamp_scroll(
                &rows,
                self.dashboard.selected,
                self.dashboard.scroll,
                dashboard::DASHBOARD_VIEWPORT_ROWS,
            );
            DashboardFrame {
                open: true,
                rows,
                selected: self.dashboard.selected,
                scroll: self.dashboard.scroll,
            }
        } else {
            DashboardFrame::default()
        };

        // The HOOK facet (`connection.rows`) is cached — rebuilt on open and
        // after actions, NOT per frame, because it does FS reads. Only the LIVE
        // facet + socket line recompute here.
        let connection_frame = if self.connection.open {
            // NOT "(listening)": a second pixtuoid instance subscribes to the
            // lock-holding owner, so THIS process may own no socket at all.
            // Don't assert what we haven't checked.
            let socket_line = format!("socket  {}", self.socket_path.display());
            ConnectionFrame {
                open: true,
                rows: connection::live_view(
                    now,
                    &self.connection.rows,
                    scene,
                    deaths,
                    self.running_job.as_ref(),
                ),
                selected: self.connection.selected,
                confirm: self.connection.confirm,
                result: self.connection.last_result.clone(),
                socket_line,
            }
        } else {
            ConnectionFrame::default()
        };

        let onboarding_frame = if let Some(opened) = self.onboarding_opened_at {
            let e = opened.elapsed().as_millis() as u64;
            OnboardingFrame {
                open: true,
                rows: self.onboarding_ui.rows.clone(),
                selected: self.onboarding_ui.selected,
                elapsed_ms: e,
                dim: welcome::dim_opening(e),
                busy: self.running_job.is_some(),
            }
        } else if let Some((closing, from)) = self.onboarding_closing_at {
            match welcome::dim_closing(from, closing.elapsed().as_millis() as u64) {
                Some(dim) => OnboardingFrame {
                    dim,
                    ..Default::default()
                },
                None => {
                    self.onboarding_closing_at = None;
                    OnboardingFrame::default()
                }
            }
        } else {
            OnboardingFrame::default()
        };

        RenderFrames {
            appearance: AppearanceFrame {
                open: self.appearance.is_some(),
                shown: self.appearance.unwrap_or(self.saved),
            },
            version_popup: VersionPopupFrame {
                open: self.version_popup_open,
                upgraded: self.upgraded,
            },
            help_open: self.help_open,
            paused: self.paused(),
            warning,
            dashboard: dashboard_frame,
            connection: connection_frame,
            onboarding: onboarding_frame,
        }
    }

    /// Where the Sources panel's drift history comes from.
    pub(crate) fn log(&self) -> Option<&crate::run_log::LogLocation> {
        self.log.as_ref()
    }
}

/// `log`'s text, read fresh at each rebuild of the Sources panel's rows, whose
/// per-source HEALTH summary scans it: none for a preview, which has no run.
pub(crate) fn log_text(log: Option<&crate::run_log::LogLocation>) -> String {
    log.map(|at| at.read().0).unwrap_or_default()
}

/// What a dead source asks of the user, in the order that works: a restart
/// alone meets a lasting cause again.
const DEATH_STEPS: &str = " — see the log, then restart pixtuoid";

/// The one footer warning every painter shows: a source's death (HIGHEST
/// priority: nothing restarts it), else each setting named
/// `unsaved`, which the user just changed and which reverts at the next launch,
/// else that the sound found no output, else a passive decode-drift nudge naming
/// each `drifted` source prefix.
pub fn footer_warning(
    deaths: &[SourceDeath],
    unsaved: &[&str],
    no_output: bool,
    drifted: &[&str],
) -> Option<String> {
    match deaths {
        [] => {}
        [d] => {
            return Some(format!("{} source died{DEATH_STEPS}", d.source));
        }
        many => {
            return Some(format!("{} sources died{DEATH_STEPS}", many.len()));
        }
    }
    if !unsaved.is_empty() {
        return Some(format!(
            "{} not saved — reverts at the next launch (see log)",
            unsaved.join(", ")
        ));
    }
    if no_output {
        return Some("no sound output (see log)".into());
    }
    if drifted.is_empty() {
        return None;
    }
    let prefixes = drifted
        .iter()
        .map(|p| format!("{p}{}", SlotLabel::SEP))
        .collect::<Vec<_>>()
        .join(" ");
    // No leading `⚠`: the footer painter (`footer.rs` `" ⚠ {warn} "`) owns the
    // glyph, so embedding one here double-prints it (`⚠ ⚠ decode drift`).
    Some(format!("decode drift: {prefixes} — run `pixtuoid doctor`"))
}

/// Whether this version's popup shows: only once `current` is saved as
/// `last_seen_version` in the config at `config_path`, at boot, so the popup shows
/// at most once per upgrade however the run exits. The config's warnings
/// are dropped: `main`'s pre-altscreen pass already surfaced them.
fn resolve_version_popup(config_path: &std::path::Path, current: &semver::Version) -> bool {
    let cfg = crate::config::load(config_path, &mut Vec::new());
    let decision = crate::version::boot_decision(current, cfg.last_seen_version.as_deref());
    if decision.should_persist
        && let Err(e) = crate::config::save_version(config_path, &current.to_string())
    {
        tracing::warn!(error = ?e, "failed to persist version");
        return false;
    }
    decision.should_show_popup
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A death outranks every other warning, then a setting the user just
    /// changed, then the passive drift nudge; the footer painter owns the `⚠`.
    #[test]
    fn the_footer_warns_of_a_death_then_an_unsaved_setting_then_drift() {
        let died = |s: &str| SourceDeath::new(s, "boom");
        let drifted = ["cc", "cx"];
        assert_eq!(
            footer_warning(&[died("claude-code")], &[], true, &drifted).as_deref(),
            Some("claude-code source died — see the log, then restart pixtuoid")
        );
        assert_eq!(
            footer_warning(&[died("claude-code"), died("codex")], &[], false, &drifted).as_deref(),
            Some("2 sources died — see the log, then restart pixtuoid")
        );
        assert_eq!(
            footer_warning(&[], &["appearance", "volume"], true, &drifted).as_deref(),
            Some("appearance, volume not saved — reverts at the next launch (see log)")
        );
        assert_eq!(
            footer_warning(&[died("codex")], &["appearance"], false, &drifted),
            footer_warning(&[died("codex")], &[], false, &[])
        );
        let w = footer_warning(&[], &[], false, &drifted).unwrap();
        assert!(
            w.contains("cc·") && w.contains("cx·") && w.contains("doctor"),
            "{w}"
        );
        // An embedded glyph double-prints (`⚠ ⚠ …`).
        assert!(!w.contains('⚠'), "drift msg must not embed ⚠: {w}");
        let dw = footer_warning(&[died("claude-code")], &[], false, &drifted).unwrap();
        assert!(!dw.contains('⚠'), "death msg must not embed ⚠: {dw}");
        assert_eq!(
            footer_warning(&[], &[], true, &drifted).as_deref(),
            Some("no sound output (see log)")
        );
        assert_eq!(footer_warning(&[], &[], false, &[]), None);
    }
    use pixtuoid_scene::theme::ALL_THEMES;

    fn ui() -> UiState {
        UiState::new(
            ALL_THEMES[0],
            WelcomeUi::from_detected(&[]),
            std::path::PathBuf::from("/tmp/sock"),
            None,
            crate::doctor::DriftSeen::default(),
        )
    }

    /// A fake instant past what `SystemTime` holds takes the real clock, as an
    /// unparseable one does, not a panic.
    #[test]
    fn a_fake_clock_past_the_end_of_time_is_the_real_clock() {
        temp_env::with_var("PIXTUOID_FAKE_NOW", Some(u64::MAX.to_string()), || {
            assert_eq!(fake_now(), None);
        });
        temp_env::with_var("PIXTUOID_FAKE_NOW", Some("tomorrow"), || {
            assert_eq!(fake_now(), None);
        });
    }

    /// `$PIXTUOID_FAKE_NOW`'s clock runs on from its instant, and holds still
    /// while paused, as the wall clock does: pace-check's sky rests on both.
    /// The clock an office's wait reads runs on through the pause.
    #[test]
    fn a_fake_clock_runs_from_its_instant_and_holds_when_paused() {
        let mut ui = ui();
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        ui.fake_now = Some((Instant::now(), at));
        let first = ui.now();
        assert!(first >= at && first < at + std::time::Duration::from_secs(60));
        std::thread::sleep(std::time::Duration::from_millis(5));
        let later = ui.now();
        assert!(later > first, "it advances");
        ui.toggle_pause();
        let held = ui.now();
        let running = ui.wall();
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert_eq!(ui.now(), held, "it holds while paused");
        assert!(held >= later);
        assert!(ui.wall() > running, "the wait's clock runs on while paused");
    }

    #[test]
    fn modal_projection_mirrors_each_surface_open_flag() {
        let mut ui = ui();
        let m = ui.modal();
        assert!(
            !m.onboarding_open
                && !m.help_open
                && !m.version_popup_open
                && m.appearance.is_none()
                && !m.dashboard_open
                && !m.connection_open
                && !m.connection_confirm,
            "everything closed at boot (no detected CLIs, no version popup)"
        );

        ui.toggle_help();
        assert!(ui.modal().help_open);
        ui.close_help();
        assert!(!ui.modal().help_open);

        ui.open_appearance();
        assert_eq!(ui.modal().appearance, Some(ui.saved));
        ui.preview_theme(2);
        assert_eq!(ui.modal().appearance.map(|a| a.theme), Some(2));
        assert_eq!(ui.commit_appearance().map(|a| a.theme), Some(2));
        assert_eq!(ui.modal().appearance, None);
        assert_eq!(ui.saved.theme, 2);

        let scene = SceneState::new([4, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        ui.toggle_dashboard(&scene);
        assert!(ui.modal().dashboard_open);
        ui.close_dashboard();
        assert!(!ui.modal().dashboard_open);

        ui.open_connection(vec![ConnectionRow {
            source_id: "codex",
            label_prefix: "cx",
            display_name: "Codex",
            state: connection::ConnState::Connected,
            config_path: None,
            target: None,
            health: None,
        }]);
        assert!(ui.modal().connection_open);
        assert!(!ui.modal().connection_confirm);
        ui.connection.confirm = Some(0);
        assert!(ui.modal().connection_confirm);
        ui.close_connection();
        let m = ui.modal();
        assert!(!m.connection_open && !m.connection_confirm);
    }

    /// The onboarding moves while it shows: its dim ramping, its text typing
    /// past the ramp, and its dim fading once closed.
    #[test]
    fn the_onboarding_moves_while_it_shows() {
        use std::time::Duration;
        let mut ui = UiState::new(
            ALL_THEMES[0],
            WelcomeUi::from_ids(&["codex"]),
            std::path::PathBuf::from("sock"),
            None,
            crate::doctor::DriftSeen::default(),
        );
        assert!(ui.overlay_moves(), "the open ramp");
        let ramped = Duration::from_millis(welcome::DIM_RAMP_MS);
        ui.onboarding_opened_at = Instant::now().checked_sub(ramped);
        assert!(ui.overlay_moves(), "dimmed, the card types");
        ui.close_onboarding();
        assert!(ui.overlay_moves(), "the close fade");
        let (_, from) = ui.onboarding_closing_at.expect("the fade is armed");
        let faded = Duration::from_millis(welcome::DIM_FADE_OUT_MS);
        ui.onboarding_closing_at = Instant::now().checked_sub(faded).map(|at| (at, from));
        ui.build_frames(SystemTime::now(), &SceneState::new([0; 10]), &[], false);
        assert!(!ui.overlay_moves(), "faded back");
        assert!(!self::ui().overlay_moves(), "no onboarding");
    }

    /// The dashboard's marquee moves while it is open.
    #[test]
    fn the_dashboard_moves_while_open() {
        let mut ui = ui();
        let scene = SceneState::new([0; 10]);
        ui.toggle_dashboard(&scene);
        assert!(ui.overlay_moves(), "open");
        ui.toggle_dashboard(&scene);
        assert!(!ui.overlay_moves(), "closed");
    }

    /// The Sources panel's marquee moves while it is open.
    #[test]
    fn the_sources_panel_moves_while_open() {
        let mut ui = ui();
        ui.open_connection(vec![ConnectionRow {
            source_id: "codex",
            label_prefix: "cx",
            display_name: "Codex",
            state: connection::ConnState::Connected,
            config_path: None,
            target: None,
            health: None,
        }]);
        assert!(ui.overlay_moves(), "open");
        ui.close_connection();
        assert!(!ui.overlay_moves(), "closed");
    }

    #[test]
    fn onboarding_opens_only_with_a_roster_and_closes_for_good() {
        assert!(!ui().modal().onboarding_open);

        let mut ui = UiState::new(
            ALL_THEMES[0],
            WelcomeUi::from_ids(&["codex", "claude-code"]),
            std::path::PathBuf::from("/tmp/sock"),
            None,
            crate::doctor::DriftSeen::default(),
        );
        assert!(ui.modal().onboarding_open, "a roster opens the overlay");
        ui.close_onboarding();
        assert!(!ui.modal().onboarding_open);
        let scene = SceneState::new([4, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let frames = ui.build_frames(SystemTime::now(), &scene, &[], false);
        assert!(!frames.onboarding.open, "the card itself is gone");
        // Closed immediately, so the open ramp had barely dimmed.
        assert!(
            frames.onboarding.dim.brightness() > 0.9,
            "an instantly-skipped overlay must not snap the office to the dim \
             floor before fading back, got {:?}",
            frames.onboarding.dim
        );
    }

    #[test]
    fn pause_freezes_the_clock() {
        let mut ui = ui();
        ui.toggle_pause();
        let a = ui.now();
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert_eq!(a, ui.now(), "paused: the same frozen instant");
        ui.toggle_pause();
        assert_ne!(a, ui.now(), "unpaused: live time again");
    }

    /// A run of `current` booted over the config at `path`, with `welcome`'s
    /// onboarding.
    fn boot_at(path: &std::path::Path, welcome: WelcomeUi, current: &semver::Version) -> UiState {
        boot_into(path, welcome, current, None)
    }

    /// [`boot_at`] with the look the run starts in, where it can switch looks.
    fn boot_into(
        path: &std::path::Path,
        welcome: WelcomeUi,
        current: &semver::Version,
        look: Option<LookKind>,
    ) -> UiState {
        UiState::boot_with(
            Boot {
                theme: &theme::NORMAL,
                first_run: false,
                config_path: path,
                socket_path: path.with_extension("sock"),
                log: crate::run_log::LogLocation::File(path.with_extension("log")),
                drift: crate::doctor::DriftSeen::default(),
                look,
            },
            welcome,
            current,
        )
    }

    /// A version new to the config shows its popup once, and stamps it; an
    /// open onboarding holds the popup back but still stamps.
    #[test]
    fn a_new_version_pops_up_once_and_yields_to_the_onboarding() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let this = semver::Version::parse(env!("CARGO_PKG_VERSION")).expect("SemVer");
        let boot = |path: &std::path::Path, welcome: WelcomeUi| {
            boot_at(path, welcome, &this).modal().version_popup_open
        };
        let stamped =
            |path: &std::path::Path| crate::config::load(path, &mut Vec::new()).last_seen_version;
        let path = tmp.path().join("config.toml");
        crate::config::save_version(&path, "0.0.1").expect("seed an old version");
        assert!(
            boot(&path, WelcomeUi::from_detected(&[])),
            "a new version pops up"
        );
        assert_eq!(stamped(&path).as_deref(), Some(env!("CARGO_PKG_VERSION")));
        assert!(!boot(&path, WelcomeUi::from_detected(&[])), "only once");

        let path = tmp.path().join("onboarding.toml");
        crate::config::save_version(&path, "0.0.1").expect("seed an old version");
        assert!(!boot(&path, WelcomeUi::from_ids(&["codex"])));
        assert_eq!(stamped(&path).as_deref(), Some(env!("CARGO_PKG_VERSION")));
    }

    /// A version the config can't take stays unseen, so its popup waits for a start
    /// that saves it: shown now, it would come back at every start.
    #[test]
    fn a_version_that_cannot_be_saved_does_not_pop_up() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("config.toml");
        crate::config::save_version(&path, "0.19.0").expect("seed an old version");
        let pops_up = || {
            let current = semver::Version::new(0, 20, 0);
            boot_at(&path, WelcomeUi::from_detected(&[]), &current)
                .modal()
                .version_popup_open
        };
        // Refuses the save as a read-only folder does, and holds for root and on Windows.
        let held = crate::install::io::lock_config(&path).expect("the config's lock");
        assert!(!pops_up(), "the version could not be saved");
        drop(held);
        assert!(pops_up(), "the first start that saves it");
        assert!(!pops_up(), "only once");
    }

    /// The picker opens on the look the run started in.
    #[test]
    fn the_boot_hands_the_picker_the_runs_look() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let this = semver::Version::parse(env!("CARGO_PKG_VERSION")).expect("SemVer");
        let path = tmp.path().join("config.toml");
        let ui = boot_into(
            &path,
            WelcomeUi::from_detected(&[]),
            &this,
            Some(LookKind::Classic),
        );
        assert_eq!(ui.saved.look, Some(LookKind::Classic));
    }

    /// A press on the link opens this release's page.
    #[test]
    fn a_press_on_the_link_opens_this_releases_page() {
        let mut ui = ui();
        ui.open_version_popup();
        let screen = (120, 44);
        let bounds = ratatui::layout::Rect::new(0, 0, screen.0, screen.1);
        let link = crate::panels::widgets::version_popup_url_rect(bounds).expect("a link");
        let pressed = crate::panels::modal_mouse(
            &mut ui,
            Some((link.x, link.y)),
            || Some(screen),
            crate::panels::noted::open,
        );
        assert_eq!(pressed, crate::panels::ModalMouse::Took);
        let page = crate::panels::widgets::release_url(env!("CARGO_PKG_VERSION"));
        assert_eq!(crate::panels::noted::take_opened(), [page]);
    }

    /// Only the run an upgrade booted says it updated, even on a
    /// [`keys::VERSION`](crate::panels::keys::VERSION) after the onboarding held its
    /// popup back; a later run, or a first install, does not.
    #[test]
    fn only_the_run_an_upgrade_booted_says_it_updated() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let upgraded = |name: &str, seed: Option<&str>, welcome: WelcomeUi| {
            let path = tmp.path().join(name);
            if let Some(seed) = seed {
                crate::config::save_version(&path, seed).expect("seed a version");
            }
            let mut ui = boot_at(&path, welcome, &semver::Version::new(0, 20, 0));
            ui.open_version_popup();
            let frames = ui.build_frames(SystemTime::now(), &SceneState::new([0; 10]), &[], false);
            frames.version_popup.upgraded
        };
        assert!(upgraded(
            "up.toml",
            Some("0.19.0"),
            WelcomeUi::from_detected(&[])
        ));
        assert!(
            upgraded("held.toml", Some("0.19.0"), WelcomeUi::from_ids(&["codex"])),
            "the onboarding held the popup back"
        );
        assert!(
            !upgraded("later.toml", Some("0.20.0"), WelcomeUi::from_detected(&[])),
            "a later run"
        );
        assert!(
            !upgraded("fresh.toml", None, WelcomeUi::from_detected(&[])),
            "a first install"
        );
        assert!(
            !upgraded("down.toml", Some("0.21.0"), WelcomeUi::from_detected(&[])),
            "a downgrade"
        );
    }
}
