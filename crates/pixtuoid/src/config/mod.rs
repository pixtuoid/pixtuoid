use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::floating::geometry::{DesktopSpot, Zoom};

/// One `[[pets]]` stanza. `kind` is an OPTIONAL raw `String` (NOT a serde-derived
/// `PetKind`) on purpose: an unknown or typo'd value is warn-skipped in
/// `resolve_pets` rather than failing the whole `toml::from_str` and tripping
/// `load`'s all-or-nothing malformed arm, which would silently revert EVERY user
/// setting to defaults.
#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PetEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct AppConfig {
    pub theme: Option<String>,
    /// Per-floor desk cap; excess agents overflow to additional floors. Absent ⇒
    /// capacity is auto-computed from terminal size.
    #[serde(rename = "max-desks")]
    pub max_desks: Option<usize>,
    /// A [`LookMode`](crate::graphics::LookMode) name, raw so a typo warns in
    /// `resolve_look` instead of failing the whole load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub look: Option<String>,
    /// A [`MotionMode`] name, raw so a typo warns in `resolve_motion`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion: Option<String>,
    #[serde(
        rename = "last-seen-version",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub last_seen_version: Option<String>,
    /// The connection flags `sources::is_on` reads (registry source id →
    /// connected). Keep BEFORE `pets` (see `pets`).
    #[serde(
        rename = "sources",
        default,
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub sources: BTreeMap<String, bool>,
    /// Keep BEFORE `pets` (see `pets`).
    #[serde(rename = "floating", default, skip_serializing_if = "Option::is_none")]
    pub floating: Option<FloatingConfigRaw>,
    /// Ambient office sound. Absent ⇒ MUTED — the office starts silent and
    /// [`keys::MUTE`](crate::panels::keys::MUTE) is the whole opt-in. Keep
    /// BEFORE `pets` (see `pets`).
    #[serde(rename = "audio", default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioConfigRaw>,
    /// Keep `pets` LAST in the struct: it is an array-of-tables, and any `[table]`
    /// serialized after it would re-parent under it.
    #[serde(rename = "pets", default, skip_serializing_if = "Option::is_none")]
    pub pets: Option<Vec<PetEntry>>,
}

/// Default `pixtuoid floating` window size (logical px); the window's own
/// minimum is the pack's (`floating::geometry::min_window`).
pub const FLOATING_DEFAULT_W: u32 = 720;
pub const FLOATING_DEFAULT_H: u32 = 500;

#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct FloatingConfigRaw {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    /// Wider than the zoom it holds: a hand-edited value past it clamps
    /// instead of failing the whole file's parse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zoom: Option<i64>,
    /// The table's one key the user sets: a launcher starts `floating` with
    /// fixed args, so a flag would not reach its users.
    #[serde(rename = "title-bar", default, skip_serializing_if = "Option::is_none")]
    pub title_bar: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FloatingConfig {
    pub width: u32,
    pub height: u32,
    /// `None` lets the OS place the window.
    pub position: Option<DesktopSpot>,
    pub zoom: Zoom,
    /// Whether the desktop draws the window's title bar and controls.
    pub title_bar: bool,
}

impl FloatingConfig {
    /// This geometry with its size raised to at least `min_w`×`min_h`, the
    /// one size the window opens at and is placed by.
    #[must_use]
    pub(crate) fn at_least(self, min_w: u32, min_h: u32) -> Self {
        Self {
            width: self.width.max(min_w),
            height: self.height.max(min_h),
            ..self
        }
    }
}

pub(crate) fn resolve_floating(config: &AppConfig) -> FloatingConfig {
    let raw = config.floating.clone().unwrap_or_default();
    FloatingConfig {
        width: raw.width.unwrap_or(FLOATING_DEFAULT_W),
        height: raw.height.unwrap_or(FLOATING_DEFAULT_H),
        position: raw.x.zip(raw.y).map(|(x, y)| DesktopSpot { x, y }),
        zoom: Zoom::new(
            raw.zoom
                .map_or(0, |z| z.clamp(i64::from(i8::MIN), i64::from(i8::MAX)) as i8),
        ),
        title_bar: raw.title_bar.unwrap_or_default(),
    }
}

#[derive(Debug, Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct AudioConfigRaw {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub muted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f32>,
}

/// `muted` is the ONE sound switch — there is deliberately no second `enabled`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct AudioConfig {
    pub muted: bool,
    /// In percent.
    pub volume: u8,
}

pub(crate) fn resolve_audio(config: &AppConfig) -> AudioConfig {
    let raw = config.audio.clone().unwrap_or_default();
    AudioConfig {
        muted: raw.muted.unwrap_or(true),
        volume: (raw.volume.unwrap_or(1.0).clamp(0.0, 1.0) * 100.0).round() as u8,
    }
}

/// A setting a painter saves when the user changes it (volume once its readout
/// fades, the floating window once it rests).
#[derive(Debug, Clone, Copy, PartialEq, Eq, enum_map::Enum)]
pub(crate) enum Setting {
    Appearance,
    Mute,
    Volume,
    /// The floating window's size, place and zoom.
    Window,
}

impl Setting {
    /// How the footer names it while it isn't saved.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Setting::Appearance => "appearance",
            Setting::Mute => "mute",
            Setting::Volume => "volume",
            Setting::Window => "window",
        }
    }
}

/// A save of `setting`, and whether it was `written`: one that wasn't leaves the
/// run's choice to revert at the next launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SaveOutcome {
    pub(crate) setting: Setting,
    pub(crate) written: bool,
}

impl SaveOutcome {
    /// What `save`, a save of `setting`, came to, its failure logged.
    pub(crate) fn of(setting: Setting, save: Result<()>) -> Self {
        if let Err(e) = &save {
            // A message is the log's stable grep key, so each keeps its own.
            match setting {
                Setting::Appearance => {
                    tracing::warn!(error = ?e, "failed to persist the appearance")
                }
                Setting::Mute => tracing::warn!(error = ?e, "failed to persist audio mute"),
                Setting::Volume => tracing::warn!(error = ?e, "failed to persist audio volume"),
                Setting::Window => tracing::warn!(error = ?e, "failed to persist the window"),
            }
        }
        Self {
            setting,
            written: save.is_ok(),
        }
    }
}

pub(crate) fn save_audio_muted(path: &Path, muted: bool) -> Result<()> {
    update_config(path, |doc| {
        set(&mut doc["audio"]["muted"], muted);
    })
}

pub(crate) fn save_audio_volume(path: &Path, percent: u8) -> Result<()> {
    update_config(path, |doc| {
        // As an f32 it would be written as 0.6499999761581421.
        set(&mut doc["audio"]["volume"], f64::from(percent) / 100.0);
    })
}

/// The directory `pixtuoid/` config lives under: a set `XDG_CONFIG_HOME`, else
/// [`user_home_opt`](pixtuoid_core::platform::user_home_opt)`/.config`. A relative or empty `XDG_CONFIG_HOME` falls through
/// ([`nonempty_abs_env`](crate::install::io::nonempty_abs_env) owns the rule) rather
/// than resolving against the CWD.
pub(crate) fn config_base() -> Option<PathBuf> {
    crate::install::io::nonempty_abs_env(XDG_CONFIG_ENV)
        .or_else(|| pixtuoid_core::platform::user_home_opt().map(|h| h.join(".config")))
}

const XDG_CONFIG_ENV: &str = "XDG_CONFIG_HOME";

/// The variables [`config_base`] resolves from on this platform, any one
/// enough, so the ones an unresolved-home error names.
pub(crate) const CONFIG_BASE_INPUTS: [&str; 2] =
    [XDG_CONFIG_ENV, pixtuoid_core::platform::USER_HOME_VAR];

/// Where pixtuoid keeps what a later run reads back, apart from a stow-managed
/// `~/.config` (invariant #4), which is a dotfiles repo.
pub(crate) fn state_dir() -> Option<PathBuf> {
    let base = crate::install::io::nonempty_abs_env("XDG_STATE_HOME").or_else(|| {
        pixtuoid_core::platform::user_home_opt().map(|h| h.join(".local").join("state"))
    })?;
    Some(base.join("pixtuoid"))
}

pub(crate) fn config_path() -> PathBuf {
    config_path_under(config_base())
}

/// [`config_path`] under a resolved base, so the no-home arm tests without the
/// passwd lookup the home read makes.
fn config_path_under(base: Option<PathBuf>) -> PathBuf {
    base.map_or_else(
        || PathBuf::from(".config/pixtuoid/config.toml"),
        |base| base.join("pixtuoid").join("config.toml"),
    )
}

/// Report ONE user-facing config warning to BOTH of its sinks from a single
/// control-char-stripped string. Both sinks are real terminals and these lines
/// interpolate config CONTENT — a `toml::de::Error` Display embeds the raw
/// offending source line — so an ANSI/OSC escape or a Trojan-Source bidi override
/// would render live. Keep it ONE emission point so neither sink drifts back to raw.
fn warn_user(warnings: &mut Vec<String>, line: String) {
    let line = crate::strip_control_chars(&line);
    tracing::warn!("{line}");
    warnings.push(line);
}

/// [`load`] plus the DEGRADED bit: the file exists but did not parse cleanly.
///
/// Captured here rather than read back off `warnings` at the call site. The
/// caller's Vec is shared with every `resolve_*` below it, so
/// `!warnings.is_empty()` only means "degraded" on the one line directly after
/// `load` — a temporal invariant nothing enforced, and reordering a resolver
/// above it silently flipped a first run into "previously configured",
/// suppressing onboarding forever (#836 review).
pub(crate) fn load_with_status(path: &Path, warnings: &mut Vec<String>) -> (AppConfig, bool) {
    let before = warnings.len();
    let cfg = load(path, warnings);
    let degraded = warnings.len() > before;
    (cfg, degraded)
}

/// Load the config, never crashing: unreadable/malformed files fall back to
/// defaults. Fallbacks go onto `warnings` (as well as the log) so `main` can
/// print them to stderr BEFORE the alternate screen swallows them; callers with
/// no user to warn pass a throwaway Vec.
pub(crate) fn load(path: &Path, warnings: &mut Vec<String>) -> AppConfig {
    let contents = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return AppConfig::default(),
        Err(e) => {
            warn_user(
                warnings,
                format!(
                    "cannot read config {} ({e}) — using defaults",
                    path.display()
                ),
            );
            return AppConfig::default();
        }
    };
    match toml::from_str(&contents) {
        Ok(cfg) => cfg,
        Err(e) => {
            warn_user(
                warnings,
                format!(
                    "malformed config {} — ALL settings reset to defaults: {e}",
                    path.display()
                ),
            );
            AppConfig::default()
        }
    }
}

/// What a launch reads from config.toml and its flags.
pub(crate) struct Resolved {
    pub(crate) theme: &'static pixtuoid_scene::theme::Theme,
    pub(crate) desk_cap: Option<usize>,
    pub(crate) pets: Vec<pixtuoid_scene::pet::Pet>,
    pub(crate) look: crate::graphics::LookChoice,
    pub(crate) motion: MotionMode,
    pub(crate) audio: AudioConfig,
    pub(crate) floating: FloatingConfig,
}

/// Every setting resolved, so `doctor` lists each warning a launch prints and
/// reads the look a `run` of its own look flags takes.
///
/// # Errors
///
/// [`resolve_theme`]'s.
pub(crate) fn resolve(
    config: &AppConfig,
    cli_theme: Option<&str>,
    cli_max_desks: Option<usize>,
    cli_look: crate::cli::LookArgs,
    warnings: &mut Vec<String>,
) -> Result<Resolved> {
    Ok(Resolved {
        theme: resolve_theme(config, cli_theme, warnings)?,
        desk_cap: resolve_desk_cap(config, cli_max_desks, warnings),
        pets: resolve_pets(config, warnings),
        look: crate::graphics::LookChoice::new(
            resolve_look(config, cli_look.look, warnings),
            cli_look.protocol,
        ),
        motion: resolve_motion(config, warnings),
        audio: resolve_audio(config),
        floating: resolve_floating(config),
    })
}

/// Load-modify-write under ONE advisory lock held across the whole
/// read→mutate→write round. The mutation edits the RAW TOML document, not a typed
/// `AppConfig` round-trip, so unknown keys (a newer pixtuoid's settings) and the
/// user's comments survive a save.
///
/// Data-safety contract: a config that EXISTS but does not parse is NEVER
/// rewritten — the save fails with the parse error, leaving the user's typo
/// fixable.
fn update_config<F>(path: &Path, mutate: F) -> Result<()>
where
    F: FnOnce(&mut toml_edit::DocumentMut),
{
    // The file's lock fails on contention, as another pixtuoid must; this
    // process's own writers (a painter's saves, a Sources change's thread)
    // take turns here instead.
    static OWN_WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = OWN_WRITES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let lock = crate::install::io::lock_config(path)?;
    let real_path = lock.target();
    // Read through the guard's pinned resolution, NOT a raw read of a re-derived
    // path: every leg of the locked round must address the ONE file the flock
    // protects.
    let contents = lock
        .read()
        .context("refusing to rewrite a config it cannot read")?;
    let mut doc = if contents.is_empty() {
        toml_edit::DocumentMut::new()
    } else {
        let doc = contents.parse::<toml_edit::DocumentMut>().map_err(|e| {
            anyhow::anyhow!(
                "refusing to rewrite {}: it exists but is not valid TOML; fix or delete it: {e}",
                real_path.display()
            )
        })?;
        // Syntax alone isn't enough: a type-invalid value (`max-desks = "oops"`)
        // parses as a document but fails the typed `load`, so persisting over it
        // would make this save "succeed" while never taking effect. Unknown keys
        // still pass (forward-compat).
        toml::from_str::<AppConfig>(&contents).map_err(|e| {
            anyhow::anyhow!(
                "refusing to rewrite {}: it exists but has invalid values; fix or delete it: {e}",
                real_path.display()
            )
        })?;
        doc
    };
    mutate(&mut doc);
    lock.write_atomic(&crate::install::merge::end_lines_like(
        &contents,
        doc.to_string(),
    ))
}

/// Set `item` to `value` for an [`update_config`] save. toml_edit holds a line's trailing
/// comment on its value
/// (<https://github.com/toml-rs/toml/blob/v0.25.21/crates/toml_edit/src/repr.rs#L185-L187>),
/// so the comment moves to the new one.
fn set(item: &mut toml_edit::Item, value: impl Into<toml_edit::Value>) {
    let mut value = value.into();
    if let Some(old) = item.as_value() {
        *value.decor_mut() = old.decor().clone();
    }
    *item = toml_edit::Item::Value(value);
}

/// Save the appearance picker's commit: `theme`, and the look `picked`
/// where the picker offered one. The look is written as the mode
/// [`LookMode::picking`](crate::graphics::LookMode::picking) makes of the
/// `look` the file holds (never this run's `--look`), and only where that
/// changes it.
pub(crate) fn save_appearance(
    path: &Path,
    theme: &str,
    picked: Option<pixtuoid_scene::look::LookKind>,
) -> Result<()> {
    update_config(path, |doc| {
        set(&mut doc["theme"], theme);
        let Some(picked) = picked else {
            return;
        };
        let persisted = doc
            .get("look")
            .and_then(toml_edit::Item::as_str)
            .and_then(parse_look)
            .unwrap_or_default();
        let target = persisted.picking(picked);
        if target != persisted {
            set(&mut doc["look"], target.to_string());
        }
    })
}

pub(crate) fn save_version(path: &Path, version: &str) -> Result<()> {
    update_config(path, |doc| {
        set(&mut doc["last-seen-version"], version);
    })
}

/// Set `sid`'s flag in `[sources]`, where one that is off is no key.
pub(crate) fn save_source_flag(path: &Path, sid: &str, on: bool) -> Result<()> {
    update_config(path, |doc| {
        if on {
            set(&mut doc["sources"][sid], true);
        } else if let Some(flags) = doc
            .get_mut("sources")
            .and_then(toml_edit::Item::as_table_like_mut)
        {
            flags.remove(sid);
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FloatingSave {
    pub(crate) geometry: FloatingGeometry,
    pub(crate) zoom: Zoom,
}

/// Keep the inner size separate from the outer position so decorations
/// don't eat into the office on reopen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FloatingGeometry {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) position: Option<DesktopSpot>,
}

pub(crate) fn save_floating(path: &Path, save: &FloatingSave) -> Result<()> {
    let &FloatingSave {
        geometry:
            FloatingGeometry {
                width,
                height,
                position,
            },
        zoom,
    } = save;
    update_config(path, |doc| {
        let mut write_key = |key: &str, val: Option<i64>| {
            match val {
                Some(v) => set(&mut doc["floating"][key], v),
                // `as_table_like_mut`, not `as_table_mut`: `floating` serializes as
                // an INLINE table, for which the standard-table accessor returns
                // None and the key would never drop.
                None => {
                    if let Some(t) = doc["floating"].as_table_like_mut() {
                        t.remove(key);
                    }
                }
            }
        };
        // The default size and no zoom are no keys, as unset ones read, so a new
        // default reaches whoever never resized the window.
        write_key(
            "zoom",
            (zoom != Zoom::default()).then(|| i64::from(zoom.steps())),
        );
        let resized = (width, height) != (FLOATING_DEFAULT_W, FLOATING_DEFAULT_H);
        write_key("width", resized.then(|| i64::from(width)));
        write_key("height", resized.then(|| i64::from(height)));
        // If the OS could not report a position, drop stale coordinates
        // so the OS places the window on the next launch.
        write_key("x", position.map(|p| i64::from(p.x)));
        write_key("y", position.map(|p| i64::from(p.y)));
    })
}

/// Resolve the config `max-desks` into the runtime desk cap. `0` is treated as
/// unset with a warning: the cap clamps every floor via `min`, so an accepted 0
/// would zero every floor's capacity and leave every agent unseated forever. The
/// `--max-desks` CLI flag rejects 0 at the clap seam; this is its config twin.
pub(crate) fn resolve_max_desks(config: &AppConfig, warnings: &mut Vec<String>) -> Option<usize> {
    match config.max_desks {
        Some(0) => {
            warn_user(
                warnings,
                "max-desks = 0 in config would hide every agent — ignoring it \
                 (the --max-desks flag or auto-computed capacity applies)"
                    .into(),
            );
            None
        }
        other => other,
    }
}

/// Resolve CLI + config into the desk cap the runtime uses (CLI > config).
///
/// The config lookup is EAGER — `.or`, never `.or_else` — so the
/// `max-desks = 0` warning still fires when the CLI flag wins (#836).
pub(crate) fn resolve_desk_cap(
    config: &AppConfig,
    cli_max_desks: Option<usize>,
    warnings: &mut Vec<String>,
) -> Option<usize> {
    cli_max_desks.or(resolve_max_desks(config, warnings))
}

/// Resolve CLI + config into the one `&'static Theme` the runtime uses
/// (CLI > config > `NORMAL`). The asymmetry is deliberate: a `--theme` typo is
/// explicit user intent and hard-errors, while a config typo soft-warns and
/// falls back so a stale config file never bricks startup.
///
/// # Errors
///
/// If `cli_theme` names no theme; the message lists the valid names.
pub(crate) fn resolve_theme(
    config: &AppConfig,
    cli_theme: Option<&str>,
    warnings: &mut Vec<String>,
) -> Result<&'static pixtuoid_scene::theme::Theme> {
    use pixtuoid_scene::theme::{ALL_THEMES, NORMAL, theme_by_name};

    // Validate the config theme even when the CLI overrides it — the warn is the
    // only signal that a persisted theme has gone stale.
    let config_theme = config.theme.as_deref().and_then(|t| {
        let theme = theme_by_name(t);
        if theme.is_none() {
            warn_user(
                warnings,
                format!("unknown theme {t:?} in config — ignoring (falling back to the default)"),
            );
        }
        theme
    });
    if let Some(name) = cli_theme {
        return theme_by_name(name).ok_or_else(|| {
            let valid: Vec<&str> = ALL_THEMES.iter().map(|t| t.name).collect();
            anyhow::anyhow!("unknown theme: {name}. Valid: {}", valid.join(", "))
        });
    }
    Ok(config_theme.unwrap_or(&NORMAL))
}

/// Resolve CLI + config into the run's [`LookMode`](crate::graphics::LookMode)
/// (CLI > config > default). The config value is checked even when a flag
/// wins, as in [`resolve_theme`], and by clap's own parser, so the file and the
/// flag accept the same names.
pub(crate) fn resolve_look(
    config: &AppConfig,
    cli: Option<crate::graphics::LookMode>,
    warnings: &mut Vec<String>,
) -> crate::graphics::LookMode {
    let configured = config.look.as_deref().and_then(|v| {
        let mode = parse_look(v);
        if mode.is_none() {
            warn_user(
                warnings,
                format!("unknown look {v:?} in config — ignoring (falling back to the default)"),
            );
        }
        mode
    });
    cli.or(configured).unwrap_or_default()
}

/// The `look` key's value as the mode it names, by the flag's own parser.
fn parse_look(value: &str) -> Option<crate::graphics::LookMode> {
    <crate::graphics::LookMode as clap::ValueEnum>::from_str(value, false).ok()
}

/// How much of the office moves, walks and elevator too: the `motion` config key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, clap::ValueEnum)]
pub(crate) enum MotionMode {
    /// What the display affords: calmer where a repaint is dear.
    #[default]
    Auto,
    /// Every ambient loop.
    Full,
    /// Every ambient loop, at a quarter of the pace.
    Calm,
    /// No ambient loop, no flash, no walk, no floor slide and no elevator opening.
    Still,
}

impl MotionMode {
    /// The tier this mode names, `auto` being `afforded`.
    pub(crate) fn or(self, afforded: pixtuoid_scene::anim::Motion) -> pixtuoid_scene::anim::Motion {
        use pixtuoid_scene::anim::Motion;
        match self {
            Self::Auto => afforded,
            Self::Full => Motion::Full,
            Self::Calm => Motion::Calm,
            Self::Still => Motion::Still,
        }
    }
}

/// Resolve config into the run's [`MotionMode`], warning on an unknown name
/// as [`resolve_look`] does.
pub(crate) fn resolve_motion(config: &AppConfig, warnings: &mut Vec<String>) -> MotionMode {
    let configured = config.motion.as_deref().and_then(|v| {
        let mode = <MotionMode as clap::ValueEnum>::from_str(v, false).ok();
        if mode.is_none() {
            warn_user(
                warnings,
                format!("unknown motion {v:?} in config — ignoring (falling back to the default)"),
            );
        }
        mode
    });
    configured.unwrap_or_default()
}

/// Resolve config into the office's `Pet`s. An unknown `kind` is warn-skipped —
/// the remaining stanzas survive. Resolving HERE (once, at startup) means the
/// render path reads `pet.name` directly, with no per-frame lookup.
pub(crate) fn resolve_pets(
    config: &AppConfig,
    warnings: &mut Vec<String>,
) -> Vec<pixtuoid_scene::pet::Pet> {
    use pixtuoid_scene::pet::{Pet, PetKind};

    match &config.pets {
        None => PetKind::ALL.iter().map(|&k| Pet::defaulted(k)).collect(),
        Some(entries) => {
            let mut out = Vec::with_capacity(entries.len());
            for entry in entries {
                let Some(kind) = entry.kind.as_deref().and_then(PetKind::from_config_name) else {
                    warn_user(
                        warnings,
                        format!(
                            "missing or unknown pet `kind` {:?} in [[pets]] config — skipping that pet",
                            entry.kind.as_deref().unwrap_or("<missing>")
                        ),
                    );
                    continue;
                };
                let name = entry
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| kind.default_name().to_string());
                out.push(Pet { kind, name });
            }
            if out.is_empty() && !entries.is_empty() {
                warn_user(
                    warnings,
                    "all [[pets]] entries had unknown kinds — no pets will appear".into(),
                );
            }
            out
        }
    }
}

#[cfg(test)]
mod tests;
