//! OpenClaw install target — the TWO-OWNERSHIP hybrid: a plugin DIR wholly owned
//! by pixtuoid (`<state-dir>/plugins/pixtuoid/`, the target's `beside` files,
//! with the shim path baked into `index.js`) PLUS a config merge into
//! `<state-dir>/openclaw.json`; neither alone loads the plugin. The install is a
//! pure `ConfigLock` write: a bare `plugins.load.paths` entry follows the normal
//! policy for its origin
//! (<https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/cli/plugins/install.md?plain=1#L334-L336>),
//! while `plugins install --link` creates a managed install record that requires
//! capability consent
//! (<https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/plugins/manage-plugins.md?plain=1#L217-L219>).
//! Uninstall leaves the plugin FILES in place (the config un-merge stops the
//! gateway loading them).

use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow};
use serde_json::{Value, json};

use crate::install::io;
use crate::install::merge::{self, emit_json, parse_json_or_empty, prune_empty, prune_empty_root};
use crate::install::target::{MergeOutcome, PluginWrite};

pub(crate) const PLUGIN_ID: &str = "pixtuoid";
pub(crate) const PLUGIN_NAME: &str = "Pixtuoid";

const STATE_DIR: &str = ".openclaw";
const CONFIG_FILE: &str = "openclaw.json";
#[cfg(test)]
const SENTINEL: &str = "@pixtuoid-openclaw-plugin";
pub(crate) const PLUGIN_TEMPLATE: &str = include_str!("openclaw_plugin.js");

/// The OpenClaw gateway hooks and agent-event stream the plugin forwards, pinned
/// to what it registers by its selftest and to `decode_openclaw_hook_payload`'s
/// arms by the test below.
#[cfg(test)]
pub(crate) const OPENCLAW_EVENTS: &[&str] = &[
    "gateway_start",
    "gateway_stop",
    "session_start",
    "session_end",
    "lifecycle",
];

/// OpenClaw's state dir (holds `openclaw.json` + `plugins/`), mirroring its own
/// `resolveStateDir` (<https://github.com/openclaw/openclaw/blob/v2026.12.20/src/config/state-dir.ts#L27-L55>):
/// the `OPENCLAW_STATE_DIR` override wins; else `<effective-home>/.openclaw`, suffixed
/// with `-<profile>` under a [`named_profile`].
fn openclaw_state_dir() -> Result<PathBuf> {
    let home = effective_home();
    let profile = pixtuoid_core::platform::text_env(PROFILE_ENV);
    resolve_openclaw_state_dir(
        pixtuoid_core::platform::path_env(STATE_DIR_ENV)
            .map(|v| io::expand_tilde(&v, home.as_deref())),
        profile.as_deref().and_then(named_profile),
        home,
    )
}

/// Upstream's `normalizeProfileName`
/// (<https://github.com/openclaw/openclaw/blob/v2026.12.20/src/cli/profile-utils.ts#L5-L23>):
/// `default` and a name it finds invalid are no profile.
fn named_profile(raw: &str) -> Option<&str> {
    const LONGEST: usize = 64;
    let name = js_trim(raw);
    let valid = name.len() <= LONGEST
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    (valid && !name.eq_ignore_ascii_case("default")).then_some(name)
}

const STATE_DIR_ENV: &str = "OPENCLAW_STATE_DIR";
const PROFILE_ENV: &str = "OPENCLAW_PROFILE";
const HOME_ENV: &str = "OPENCLAW_HOME";
const OS_HOME_ENV: &str = "HOME";
const OS_PROFILE_ENV: &str = "USERPROFILE";

/// Pure core for [`openclaw_state_dir`] — inputs injected so the precedence is
/// unit-testable without env mutation.
fn resolve_openclaw_state_dir(
    state_dir_env: Option<PathBuf>,
    profile: Option<&str>,
    effective_home: Option<PathBuf>,
) -> Result<PathBuf> {
    if let Some(d) = state_dir_env {
        return Ok(d);
    }
    let home = effective_home.ok_or_else(|| {
        let inputs = [STATE_DIR_ENV, HOME_ENV, OS_HOME_ENV, OS_PROFILE_ENV];
        io::home_unset("OpenClaw's home", &inputs.join("/"))
    })?;
    Ok(home.join(match profile {
        Some(name) => format!("{STATE_DIR}-{name}"),
        None => STATE_DIR.to_string(),
    }))
}

/// OpenClaw's effective home, its `resolveEffectiveHomeDir`
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/packages/normalization-core/src/home-dir.ts#L45-L62>):
/// `OPENCLAW_HOME`, `~`-expanded against [`os_home`], else [`os_home`] —
/// HOME-FIRST, NOT pixtuoid's generic `USERPROFILE`-first `user_home_opt`. A
/// Windows user who exports `HOME` (Git Bash / MSYS2 / Cygwin) has the gateway
/// read `%HOME%\.openclaw\`, so writing to `%USERPROFILE%\.openclaw\` would leave
/// our plugin where the gateway never loads it. Every other `~` mirrored here
/// expands against it (`resolveUserPath`,
/// <https://github.com/openclaw/openclaw/blob/v2026.11.3/src/infra/home-dir.ts#L79-L114>).
fn effective_home() -> Option<PathBuf> {
    resolve_effective_home(pixtuoid_core::platform::path_env(HOME_ENV), os_home())
}

/// Pure core of [`effective_home`], the reads injected.
fn resolve_effective_home(
    openclaw_home_env: Option<PathBuf>,
    os_home: Option<PathBuf>,
) -> Option<PathBuf> {
    match openclaw_home_env.and_then(home_dir_value) {
        Some(home) => Some(io::expand_tilde(&home, os_home.as_deref())),
        None => os_home,
    }
}

/// OpenClaw's OS home, its `resolveRawOsHomeDir`
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/packages/normalization-core/src/home-dir.ts#L28-L35>):
/// `HOME`, then `USERPROFILE`, then Node's `os.homedir()`, each through
/// [`home_dir_value`]. Not mirrored: its Termux rung, which needs Android's
/// `ANDROID_DATA`.
fn os_home() -> Option<PathBuf> {
    use pixtuoid_core::platform::{path_env_trimmed, user_home_opt};
    resolve_os_home(
        path_env_trimmed(OS_HOME_ENV),
        path_env_trimmed(OS_PROFILE_ENV),
        user_home_opt,
    )
}

/// Pure core of [`os_home`], the reads injected so every rung unit-tests.
fn resolve_os_home(
    home: Option<PathBuf>,
    userprofile: Option<PathBuf>,
    os_homedir: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    home.and_then(home_dir_value)
        .or_else(|| userprofile.and_then(home_dir_value))
        .or_else(|| os_homedir().and_then(home_dir_value))
}

/// Upstream's `normalizeHomeDirValue`
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/packages/normalization-core/src/home-dir.ts#L4-L7>):
/// a home that trims to nothing, `undefined` or `null` is unset.
fn home_dir_value(home: PathBuf) -> Option<PathBuf> {
    let unset = matches!(
        home.to_str().map(str::trim),
        Some("" | "undefined" | "null")
    );
    (!unset).then_some(home)
}

/// The config file we merge into, mirroring OpenClaw's `resolveConfigPath`
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/src/config/paths.ts#L234-L244>):
/// the `OPENCLAW_CONFIG_PATH` override (a
/// FULL config-file path), else `<state-dir>/openclaw.json`.
pub(crate) fn default_config_path() -> Result<PathBuf> {
    if let Some(p) = pixtuoid_core::platform::path_env("OPENCLAW_CONFIG_PATH") {
        return Ok(io::expand_tilde(&p, effective_home().as_deref()));
    }
    Ok(openclaw_state_dir()?.join(CONFIG_FILE))
}

fn plugin_dir() -> Result<PathBuf> {
    Ok(openclaw_state_dir()?.join("plugins").join(PLUGIN_ID))
}

/// Auto-detect probe: is OpenClaw present (its state dir exists), so the
/// Sources panel OFFERS it? Probes OpenClaw's OWN dir, NOT our plugin/config —
/// keying on our artifact would chicken-and-egg.
pub(crate) fn detect_installed() -> bool {
    openclaw_state_dir().is_ok_and(|d| d.exists())
}

/// The shim's absolute path, baked into the plugin — the gateway runs it under
/// Node, so there is no PATH to rely on.
pub(crate) fn hook_command(resolved: &Path, _explicit: bool) -> Result<String> {
    crate::install::merge::hook_path_str(resolved).map(str::to_string)
}

pub(crate) fn plugin_artifacts(hook_path: &str) -> Result<Vec<(PathBuf, String)>> {
    let dir = plugin_dir()?;
    let manifest = json!({
        "id": PLUGIN_ID,
        "name": PLUGIN_NAME,
        "description": "Forwards OpenClaw gateway daemon-presence signals to pixtuoid.",
        "configSchema": { "type": "object", "additionalProperties": false, "properties": {} },
        "activation": { "onStartup": true },
    });
    let package = json!({
        "name": PLUGIN_ID,
        "version": "0.0.0",
        "type": "module",
        "private": true,
        "openclaw": { "extensions": ["./index.js"], "runtimeExtensions": ["./index.js"] },
    });
    let pretty =
        |v: &Value| -> Result<String> { Ok(format!("{}\n", serde_json::to_string_pretty(v)?)) };
    Ok(vec![
        (dir.join("index.js"), render_plugin(hook_path)?),
        (dir.join("openclaw.plugin.json"), pretty(&manifest)?),
        (dir.join("package.json"), pretty(&package)?),
    ])
}

fn render_plugin(hook_path: &str) -> Result<String> {
    crate::install::merge::bake_hook_path(PLUGIN_TEMPLATE, hook_path, "openclaw")
}

/// OpenClaw's config-include key
/// (<https://github.com/openclaw/openclaw/blob/v2026.12.20/src/config/includes.ts#L16>): its
/// presence means the EFFECTIVE `plugins` block may not be the one in this document.
const INCLUDE_KEY: &str = "$include";

/// The key upstream compares every `allow`, `deny` and `entries` id by
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/config-normalization-shared.ts#L173-L183>,
/// <https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/plugin-policy-id.ts#L11-L13>):
/// JS `trim()`, then `toLowerCase()`
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/packages/normalization-core/src/string-coerce.ts#L6-L18>,
/// <https://github.com/openclaw/openclaw/blob/v2026.11.3/packages/normalization-core/src/string-coerce.ts#L60-L63>),
/// whose locale-insensitive Unicode mapping
/// (<https://tc39.es/ecma262/2025/multipage/text-processing.html#sec-string.prototype.tolowercase>)
/// [`str::to_lowercase`] shares. `None` for a blank id, which upstream drops
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/config-normalization-shared.ts#L48-L55>).
pub(super) fn policy_id(id: &str) -> Option<String> {
    let id = js_trim(id);
    (!id.is_empty()).then(|| id.to_lowercase())
}

/// JS's `trim()`: Unicode's White_Space less U+0085, plus U+FEFF
/// (<https://tc39.es/ecma262/2025/multipage/text-processing.html#sec-trimstring>,
/// <https://tc39.es/ecma262/2025/multipage/ecmascript-language-lexical-grammar.html#sec-white-space>,
/// <https://www.unicode.org/Public/UCD/latest/ucd/PropList.txt>).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c == '\u{FEFF}' || (c.is_whitespace() && c != '\u{85}'))
}

/// Does upstream's discovery read this `plugins.load.paths` entry as `dir`? It
/// trims the entry, then resolves it, a leading `~` against the
/// [`effective_home`]
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/discovery.ts#L917-L922>,
/// <https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/discovery.ts#L856>),
/// so a hand-written `~/.openclaw/plugins/pixtuoid` is ours. A relative entry
/// resolves against the gateway's cwd, unknown here, so it names no absolute
/// `dir`. An entry that names `dir` only through the filesystem (a symlink, or
/// another letter case on a case-insensitive volume) loads it too, through
/// discovery's stat; only a filesystem read can tell, so it reads as foreign here.
fn names_plugin_dir(entry: &str, dir: &Path) -> bool {
    io::expand_tilde(Path::new(js_trim(entry)), effective_home().as_deref()) == dir
}

/// Does upstream read this id as OUR plugin?
fn is_plugin_id(id: &str) -> bool {
    policy_id(id).is_some_and(|id| id == PLUGIN_ID)
}

/// Does upstream enforce this allowlist? An empty one after [`policy_id`] is NO
/// restriction (the gate `merge_install` cites).
fn restricts(allow: &[Value]) -> bool {
    allow
        .iter()
        .filter_map(Value::as_str)
        .any(|id| policy_id(id).is_some())
}

/// Does upstream read this `allow` or `deny` list as naming us?
fn lists_us(ids: &[Value]) -> bool {
    ids.iter().filter_map(Value::as_str).any(is_plugin_id)
}

/// Does this allowlist keep us out: it [`restricts`], just not to us?
fn excludes_us(allow: &[Value]) -> bool {
    restricts(allow) && !lists_us(allow)
}

/// Upstream's `mergeDeep`
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/src/infra/deep-merge.ts#L21-L55>):
/// objects merge key by key, and anything else in `over` replaces what `base`
/// holds. Its prototype-key guard has nothing to guard in a serde map.
fn merge_deep(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (k, v) in over {
                merge_deep(base.entry(k).or_insert(Value::Null), v);
            }
        }
        (base, over) => *base = over,
    }
}

/// Does `v` carry an [`INCLUDE_KEY`] ANYWHERE, not just at the document root? A
/// root-only check would hand a clean bill to a config whose real `plugins` block
/// we never saw. Recursion depth is bounded by serde_json's own parse limit.
fn contains_include(v: &Value) -> bool {
    match v {
        Value::Object(m) => m.contains_key(INCLUDE_KEY) || m.values().any(contains_include),
        Value::Array(a) => a.iter().any(contains_include),
        _ => false,
    }
}

/// Parse `openclaw.json` for a MERGE — strict JSON only, with the honest reason.
///
/// OpenClaw reads its own config with **JSON5**
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/src/config/io.read-helpers.ts#L137-L146>),
/// so comments, trailing commas, single quotes and unquoted keys are all LEGAL on disk
/// even though OpenClaw's own writer emits strict JSON
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/src/config/io.write.ts#L310>).
/// Our read→merge→write round-trip re-serializes through
/// `serde_json`, which cannot represent any of that: parsing it would mean silently
/// DELETING the user's comments on their next `connect`. So a non-strict document
/// is refused instead of being rewritten, and the refusal names no OpenClaw command:
/// each one drops the comments too
/// (<https://github.com/openclaw/openclaw/blob/v2026.12.20/docs/cli/config.md?plain=1#L698>).
/// Pinned by `merge_refuses_a_json5_document_instead_of_dropping_its_comments`.
fn parse_for_merge(content: &str) -> Result<Value> {
    parse_json_or_empty(content).map_err(|e| {
        anyhow!(
            "openclaw.json is not strict JSON ({}). OpenClaw parses it as JSON5, so \
             comments/trailing commas/single quotes are legal there and pixtuoid will not \
             rewrite the file rather than drop them — make it strict JSON, then try again",
            e.root_cause()
        )
    })
}

fn obj_mut<'a>(v: &'a mut Value, key: &str) -> Result<&'a mut serde_json::Map<String, Value>> {
    let map = v.as_object_mut().ok_or_else(|| {
        anyhow!(merge::refusal(format_args!(
            "openclaw.json: `{key}` is not a JSON object"
        )))
    })?;
    Ok(map)
}

/// Merge our plugin registration into openclaw.json. `changed` is a semantic
/// (parsed) diff, so a same-state re-install is a no-op; `_hook_cmd` is unused
/// because the shim path lives in the plugin file, not the config.
pub(crate) fn merge_install(content: &str, _hook_cmd: &str) -> Result<MergeOutcome> {
    let dir = plugin_dir()?;
    let dir_str = dir
        .to_str()
        .ok_or_else(|| {
            anyhow!(
                "plugin dir path is non-UTF-8: {}",
                crate::display_path(&dir)
            )
        })?
        .to_string();
    let mut root = parse_for_merge(content)?;
    let before = root.clone();
    {
        let root_obj = obj_mut(&mut root, "root")?;
        let plugins = root_obj.entry("plugins").or_insert_with(|| json!({}));
        let plugins = obj_mut(plugins, "plugins")?;

        let load = plugins.entry("load").or_insert_with(|| json!({}));
        let load = obj_mut(load, "plugins.load")?;
        let paths = load.entry("paths").or_insert_with(|| json!([]));
        let paths = paths.as_array_mut().ok_or_else(|| {
            anyhow!(merge::refusal(
                "openclaw.json: `plugins.load.paths` is not an array"
            ))
        })?;
        if !paths
            .iter()
            .filter_map(Value::as_str)
            .any(|p| names_plugin_dir(p, &dir))
        {
            paths.push(json!(dir_str));
        }

        let entries = plugins.entry("entries").or_insert_with(|| json!({}));
        let entries = obj_mut(entries, "plugins.entries")?;
        // Every key naming us is our entry upstream, so fold them into one as its own
        // `plugins enable` does, keeping each setting: the other spellings first (it
        // sorts those by `localeCompare`, file order here), ours last
        // (https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/toggle-config.ts#L18-L35),
        // then the field we write.
        let mut entry = json!({});
        let spellings = entries
            .iter()
            .filter(|(k, _)| *k != PLUGIN_ID && is_plugin_id(k));
        for (_, v) in spellings.chain(entries.get_key_value(PLUGIN_ID)) {
            merge_deep(&mut entry, v.clone());
        }
        merge_deep(&mut entry, json!({ "enabled": true }));
        // An older pixtuoid granted its plugin the user's conversations, which no event
        // it registers now needs.
        if let Some(entry) = entry.as_object_mut()
            && let Some(hooks) = entry.get_mut("hooks").and_then(Value::as_object_mut)
            && hooks.shift_remove("allowConversationAccess").is_some()
        {
            prune_empty(entry, "hooks");
        }
        entries.retain(|k, _| k == PLUGIN_ID || !is_plugin_id(k));
        entries.insert(PLUGIN_ID.to_string(), entry);

        // Upstream disables a plugin on `allow.length > 0 && !explicitlyAllowed`
        // (https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/config-activation-shared.ts#L138-L140),
        // so a curated list omitting us never loads the plugin however enabled its
        // entry — while an EMPTY list is already NO restriction, with nothing to join.
        if let Some(allow) = plugins.get_mut("allow").and_then(Value::as_array_mut)
            && excludes_us(allow)
        {
            allow.push(json!(PLUGIN_ID));
        }
    }
    let changed = root != before;
    Ok(MergeOutcome {
        changed,
        content: emit_json(content, &root)?,
    })
}

/// Remove our registration. A foreign plugin's entries/paths survive.
pub(crate) fn merge_uninstall(content: &str) -> Result<MergeOutcome> {
    let dir = plugin_dir()?;
    let mut root = parse_for_merge(content)?;
    let before = root.clone();
    // `has_hooks` asks whether a dry-run uninstall CHANGES the parsed doc, so
    // pruning a pre-existing empty `plugins: {}` — a shape we never wrote — reports
    // hooks-installed to a user who never connected.
    let mut removed = false;
    if let Some(plugins) = root.get_mut("plugins").and_then(Value::as_object_mut) {
        if let Some(paths) = plugins
            .get_mut("load")
            .and_then(Value::as_object_mut)
            .and_then(|l| l.get_mut("paths"))
            .and_then(Value::as_array_mut)
        {
            let was = paths.len();
            paths.retain(|p| !p.as_str().is_some_and(|p| names_plugin_dir(p, &dir)));
            removed |= paths.len() != was;
        }
        if let Some(entries) = plugins.get_mut("entries").and_then(Value::as_object_mut) {
            let was = entries.len();
            // Every spelling, as each is our entry upstream.
            entries.retain(|k, _| !is_plugin_id(k));
            removed |= entries.len() != was;
        }
        if removed {
            // Ours go only when what is left still `restricts`: an uninstall never
            // flips a fail-closed key fail-OPEN. Or to undo a released join, which put
            // exactly `PLUGIN_ID` on any non-empty list (v0.23.0); else it stays as found.
            if let Some(allow) = plugins.get_mut("allow").and_then(Value::as_array_mut) {
                let (ours, kept): (Vec<Value>, Vec<Value>) = allow
                    .iter()
                    .cloned()
                    .partition(|v| v.as_str().is_some_and(is_plugin_id));
                if restricts(&kept) || (!kept.is_empty() && ours.iter().all(|v| v == PLUGIN_ID)) {
                    *allow = kept;
                }
            }
            // Prune containers now OURS-ONLY-AND-EMPTY so a disconnect leaves the
            // config as it found it; one holding anything else is never touched.
            prune_empty(plugins, "entries");
            if let Some(load) = plugins.get_mut("load").and_then(Value::as_object_mut) {
                prune_empty(load, "paths");
            }
            prune_empty(plugins, "load");
        }
    }
    if removed {
        prune_empty_root(&mut root, "plugins");
    }
    let changed = root != before;
    Ok(MergeOutcome {
        changed,
        content: emit_json(content, &root)?,
    })
}

/// The step a write that left `content` leaves a RUNNING gateway: its
/// [`restart_step`], else, when it wrote a plugin file that no config change
/// loads as new, the reload upstream names for "source or manifest edits", as
/// the gateway "reuses its current plugin inventory until startup or an
/// explicit owner update"
/// (<https://github.com/openclaw/openclaw/blob/v2026.11.3/docs/plugins/manage-plugins.md?plain=1#L302-L303>).
pub(crate) fn own_step(content: &str, changed: bool, plugin: PluginWrite) -> Option<&'static str> {
    // A config change hot-reloads `plugins` (`restart_step`'s cite), loading a
    // plugin it hasn't loaded yet
    // (https://github.com/openclaw/openclaw/blob/v2026.11.3/src/gateway/server-plugin-reload.ts#L442)
    // but never re-reading the files of one it already has (the doc's cite).
    let unloaded = plugin.replaced || (plugin.written && !changed);
    serde_json::from_str(content)
        .ok()
        .and_then(|root| restart_step(&root))
        .or(unloaded.then_some(
            "a RUNNING gateway loads this plugin only on `openclaw plugins reload pixtuoid`",
        ))
}

/// What a RUNNING gateway still needs before it applies `root`, the config.
fn restart_step(root: &Value) -> Option<&'static str> {
    // Upstream marks every `plugins` key we write `kind: "hot"`
    // (https://github.com/openclaw/openclaw/blob/v2026.11.3/src/gateway/config-reload-plan.ts#L242,
    // https://github.com/openclaw/openclaw/blob/v2026.11.3/src/gateway/config-reload-plan.ts#L303)
    // and reads every `gateway.reload.mode` but `off` as `hybrid`
    // (https://github.com/openclaw/openclaw/blob/v2026.11.3/src/gateway/config-reload-settings.ts#L8),
    // so only `off` leaves a RUNNING gateway without pixtuoid's config changes.
    (root["gateway"]["reload"]["mode"] == "off")
        .then_some("`gateway.reload.mode = \"off\"`: changes wait for `openclaw gateway restart`")
}

/// Install-schema check — the "silent-dead source" detector. The shim path lives
/// in the SEPARATE plugin `index.js`, NOT this config, so the shim ref is
/// `Unknown` and `verify_target` reads it from that file instead. A HARD
/// check is a config fact that keeps this plugin alone from loading: ONE enabled
/// entry, under any key [`is_plugin_id`] accepts, its `load.paths` dir
/// registration, and no `allow` or `deny` list that shuts it out. The user's own
/// `plugins.enabled = false` is a NOTE.
pub(crate) fn verify_schema(content: &str) -> crate::install::verify::SchemaParse {
    use crate::install::verify::{SchemaParse, ShimRef};
    let Ok(root) = serde_json::from_str::<Value>(content) else {
        // NOT "broken": OpenClaw may load a document our strict parser rejects, as
        // `parse_for_merge`'s doc cites.
        return SchemaParse {
            notes: vec![
                "openclaw.json is not strict JSON (OpenClaw reads it as JSON5), so pixtuoid \
                 cannot verify the plugin registration"
                    .into(),
            ],
            ..Default::default()
        };
    };
    let our_entries: Vec<&Value> = root["plugins"]["entries"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| is_plugin_id(k).then_some(v))
        .collect();
    let entry = match our_entries[..] {
        [entry] => entry,
        [] => {
            return SchemaParse::broken("the pixtuoid plugin entry is missing from openclaw.json");
        }
        // Upstream's loader folds them into one, a later key's fields winning
        // (https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/config-normalization-shared.ts#L142-L162);
        // a reconnect folds them into the single entry this check reads.
        _ => {
            return SchemaParse::broken(
                "openclaw.json `plugins.entries` names pixtuoid more than once",
            );
        }
    };
    let mut issues = Vec::new();
    let mut by_hand = Vec::new();
    let mut notes = Vec::new();
    if entry["enabled"] != json!(true) {
        issues.push("the pixtuoid openclaw plugin is installed but disabled".into());
    }
    // Gates the WHOLE plugin system upstream
    // (https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/config-activation-shared.ts#L92-L94),
    // and an ABSENT key means enabled
    // (https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/config-normalization-shared.ts#L175,
    // https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/default-enablement.ts#L1)
    // (`plugins enable` passes `plugins.enabled` through untouched,
    // https://github.com/openclaw/openclaw/blob/v2026.11.3/src/plugins/toggle-config.ts#L37-L57),
    // so only an EXPLICIT `false` is reportable — and as the user's own switch it is a NOTE.
    if root["plugins"]["enabled"] == json!(false) {
        notes.push(
            "openclaw.json `plugins.enabled = false` — OpenClaw loads NO plugin at all (your \
             own switch; pixtuoid leaves it untouched)"
                .into(),
        );
    }
    // A NOTE: the install is sound, just not applied.
    if let Some(step) = restart_step(&root) {
        notes.push(step.into());
    }
    // Both FAIL-CLOSED for us and invisible to the checks above. An EMPTY allow list
    // is NO restriction upstream (the gate `merge_install` cites), so it stays silent.
    if root["plugins"]["allow"]
        .as_array()
        .is_some_and(|allow| excludes_us(allow))
    {
        issues.push(
            "openclaw.json `plugins.allow` does not list pixtuoid — the allowlist is \
             fail-closed, so the plugin never loads"
                .into(),
        );
    }
    // The merge never edits the user's denylist.
    if root["plugins"]["deny"]
        .as_array()
        .is_some_and(|deny| lists_us(deny))
    {
        by_hand.push(
            "openclaw.json `plugins.deny` lists pixtuoid — the plugin is denied, so it never \
             loads; remove pixtuoid from it by hand"
                .into(),
        );
    }
    if contains_include(&root) {
        notes.push(format!(
            "openclaw.json uses `{INCLUDE_KEY}` — the effective plugins config may come from \
             an included file, which pixtuoid does not read"
        ));
    }
    // THIS state dir's plugin dir: `verify_beside` stats only that dir, so a path
    // a relocated state dir left behind would verify green while the gateway
    // loads nothing (dsh's mount check, for the same reason).
    let ours = plugin_dir();
    let registered = root["plugins"]["load"]["paths"]
        .as_array()
        .is_some_and(|paths| {
            paths
                .iter()
                .filter_map(Value::as_str)
                .any(|s| ours.as_deref().is_ok_and(|d| names_plugin_dir(s, d)))
        });
    if !registered {
        issues.push(
            "openclaw.json `load.paths` does not register this state dir's pixtuoid plugin dir"
                .into(),
        );
    }
    SchemaParse {
        issues,
        by_hand,
        notes,
        shim: ShimRef::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATE: &str = "/state/openclaw";

    /// Pins the state dir every config op derives `plugin_dir()` from, so no test
    /// reads the developer's own OpenClaw env or home.
    fn in_state_dir<R>(f: impl FnOnce() -> R) -> R {
        temp_env::with_vars(
            [
                ("OPENCLAW_STATE_DIR", Some(STATE)),
                ("OPENCLAW_HOME", None),
                ("OPENCLAW_CONFIG_PATH", None),
            ],
            f,
        )
    }

    #[test]
    fn verify_wants_this_state_dirs_plugin_path_not_any_pixtuoid_path() {
        in_state_dir(|| {
            let installed = merge_install("{}", "").unwrap();
            assert!(verify_schema(&installed.content).issues.is_empty());
            let mut moved: Value = serde_json::from_str(&installed.content).unwrap();
            moved["plugins"]["load"]["paths"] = json!(["/old/state/plugins/pixtuoid"]);
            assert_eq!(
                verify_schema(&moved.to_string()).issues,
                [
                    "openclaw.json `load.paths` does not register this state dir's pixtuoid plugin \
                  dir"
                ],
                "a path left by another state dir must not verify green"
            );
        });
    }

    #[test]
    fn openclaw_state_dir_override_wins_outright() {
        let p = resolve_openclaw_state_dir(
            Some("/custom/state".into()),
            None,
            Some("/ignored/home".into()),
        )
        .unwrap();
        assert_eq!(p, PathBuf::from("/custom/state"));
    }

    #[test]
    fn a_named_profile_has_a_state_dir_of_its_own() {
        let home = Path::new("/home/u");
        let longest = "a".repeat(64);
        let suffixed = format!(".openclaw-{longest}");
        for (profile, dir) in [
            ("work", ".openclaw-work"),
            (" Work_2 ", ".openclaw-Work_2"),
            (&longest, &suffixed),
            (&"a".repeat(65), ".openclaw"),
            ("", ".openclaw"),
            ("Default", ".openclaw"),
            ("-work", ".openclaw"),
            ("../work", ".openclaw"),
        ] {
            let state = temp_env::with_vars(
                [
                    ("HOME", Some(home.as_os_str())),
                    ("OPENCLAW_HOME", None),
                    ("OPENCLAW_STATE_DIR", None),
                    ("OPENCLAW_PROFILE", Some(std::ffi::OsStr::new(profile))),
                ],
                openclaw_state_dir,
            );
            assert_eq!(state.unwrap(), home.join(dir), "{profile:?}");
        }
        let state = temp_env::with_var("OPENCLAW_PROFILE", Some("work"), || {
            in_state_dir(openclaw_state_dir)
        });
        assert_eq!(state.unwrap(), Path::new(STATE));
    }

    #[test]
    fn effective_home_is_openclaw_home_then_os_home() {
        let os_home = Some(PathBuf::from(r"C:\Users\me"));
        assert_eq!(
            resolve_effective_home(Some(r"D:\claw".into()), os_home.clone()),
            Some(PathBuf::from(r"D:\claw"))
        );
        for unset in [None, Some("undefined".into()), Some(" null ".into())] {
            assert_eq!(
                resolve_effective_home(unset.clone(), os_home.clone()),
                os_home,
                "{unset:?}"
            );
        }
    }

    #[test]
    fn os_home_is_home_then_userprofile_then_os_homedir_skipping_js_nullish() {
        let s = |v: &str| Some(PathBuf::from(v));
        let unreached = || -> Option<PathBuf> { panic!("a set HOME or USERPROFILE decides") };
        assert_eq!(resolve_os_home(s("/h"), s("/up"), unreached), s("/h"));
        assert_eq!(resolve_os_home(None, s("/up"), unreached), s("/up"));
        assert_eq!(
            resolve_os_home(s("undefined"), s("/up"), unreached),
            s("/up")
        );
        assert_eq!(resolve_os_home(s("null"), None, || s("/os")), s("/os"));
        assert_eq!(
            resolve_os_home(None, s("undefined"), || s("undefined")),
            None
        );
        assert_eq!(resolve_os_home(None, None, || s("   ")), None);
    }

    #[test]
    fn os_home_trims_as_upstream_does() {
        temp_env::with_vars([("HOME", Some(" /srv/h ")), ("USERPROFILE", None)], || {
            assert_eq!(os_home(), Some(PathBuf::from("/srv/h")));
        });
    }

    #[test]
    fn only_openclaw_home_expands_against_the_os_home_and_the_rest_against_it() {
        temp_env::with_vars(
            [
                ("HOME", Some("/home/u")),
                ("USERPROFILE", None),
                ("OPENCLAW_HOME", Some("~/claw")),
                ("OPENCLAW_STATE_DIR", Some("~/state")),
                ("OPENCLAW_CONFIG_PATH", Some("~/oc.json")),
            ],
            || {
                let home = Path::new("/home/u").join("claw");
                assert_eq!(openclaw_state_dir().unwrap(), home.join("state"));
                assert_eq!(default_config_path().unwrap(), home.join("oc.json"));
            },
        );
    }

    #[test]
    fn a_load_path_is_ours_at_every_site_exactly_when_upstream_resolves_it_to_our_dir() {
        let os_home = Path::new("/home/u");
        let claw_home = Path::new("/srv/claw");
        let plugin_dir_in = |home: &Path| home.join(STATE_DIR).join("plugins").join(PLUGIN_ID);
        let mut wrong = Vec::new();
        for (openclaw_home, home, other) in [
            (None, os_home, claw_home),
            (Some(claw_home), claw_home, os_home),
        ] {
            let ours = plugin_dir_in(home);
            let ours = ours.to_str().unwrap();
            let rows = [
                (ours.to_string(), true),
                (format!("\u{FEFF} {ours}\t"), true),
                (format!("{ours}/"), true),
                ("~/.openclaw/plugins/pixtuoid".to_string(), true),
                (".openclaw/plugins/pixtuoid".to_string(), false),
                ("~u/.openclaw/plugins/pixtuoid".to_string(), false),
                (plugin_dir_in(other).to_str().unwrap().to_string(), false),
            ];
            temp_env::with_vars(
                [
                    ("HOME", Some(os_home)),
                    ("USERPROFILE", None),
                    ("OPENCLAW_HOME", openclaw_home),
                    ("OPENCLAW_STATE_DIR", None),
                    ("OPENCLAW_PROFILE", None),
                    ("OPENCLAW_CONFIG_PATH", None),
                ],
                || {
                    for (entry, is_ours) in rows {
                        let doc = json!({ "plugins": { "load": { "paths": [entry] } } });
                        let installed = merge_install(&doc.to_string(), "").unwrap();
                        let mut v: Value = serde_json::from_str(&installed.content).unwrap();
                        let appended = if is_ours { vec![] } else { vec![ours] };
                        if v["plugins"]["load"]["paths"]
                            != json!([vec![entry.as_str()], appended].concat())
                        {
                            wrong.push(("install", entry.clone()));
                        }

                        v["plugins"]["load"]["paths"] = json!([entry]);
                        let registered = !verify_schema(&v.to_string())
                            .issues
                            .iter()
                            .any(|i| i.contains("`load.paths`"));
                        if registered != is_ours {
                            wrong.push(("doctor", entry.clone()));
                        }

                        let removed = merge_uninstall(&v.to_string()).unwrap();
                        let v: Value = serde_json::from_str(&removed.content).unwrap();
                        let kept = if is_ours { Value::Null } else { json!([entry]) };
                        if v["plugins"]["load"]["paths"] != kept {
                            wrong.push(("uninstall", entry));
                        }
                    }
                },
            );
        }
        assert!(wrong.is_empty(), "sites misreading an entry: {wrong:#?}");
    }

    #[test]
    fn openclaw_state_dir_is_the_modern_dir_whatever_else_exists_beside_it() {
        let home = tempfile::tempdir().expect("temp home");
        std::fs::create_dir(home.path().join(".clawdbot")).expect("a leftover pre-rename dir");
        assert_eq!(
            resolve_openclaw_state_dir(None, None, Some(home.path().to_path_buf())).unwrap(),
            home.path().join(".openclaw"),
            "upstream's resolveStateDir never falls back to .clawdbot"
        );
    }

    #[test]
    fn the_config_is_the_override_else_openclaw_json_in_the_state_dir() {
        let home = tempfile::tempdir().expect("temp home");
        let state = home.path().join(".openclaw");
        std::fs::create_dir(&state).expect("state dir");
        std::fs::write(state.join("clawdbot.json"), "{}").expect("a pre-rename config file");
        let custom = home.path().join("custom").join("oc.json");
        let custom = custom.to_str().expect("utf-8 temp path");
        let home_str = home.path().to_str().expect("utf-8 temp path");
        temp_env::with_vars(
            [
                ("HOME", Some(home_str)),
                ("USERPROFILE", None),
                ("OPENCLAW_HOME", None),
                ("OPENCLAW_STATE_DIR", None),
                ("OPENCLAW_PROFILE", None),
                ("OPENCLAW_CONFIG_PATH", Some(custom)),
            ],
            || assert_eq!(default_config_path().unwrap(), PathBuf::from(custom)),
        );
        temp_env::with_vars(
            [
                ("HOME", Some(home_str)),
                ("USERPROFILE", None),
                ("OPENCLAW_HOME", None),
                ("OPENCLAW_STATE_DIR", None),
                ("OPENCLAW_PROFILE", None),
                ("OPENCLAW_CONFIG_PATH", None),
            ],
            || assert_eq!(default_config_path().unwrap(), state.join("openclaw.json")),
        );
    }

    #[test]
    fn detect_probes_the_dir_install_writes_to() {
        let home = tempfile::tempdir().expect("temp home");
        let state = home.path().join("claw");
        let state_str = state.to_str().expect("utf-8 temp path");
        let probe = || {
            temp_env::with_vars(
                [
                    ("OPENCLAW_STATE_DIR", Some(state_str)),
                    ("OPENCLAW_HOME", None),
                ],
                crate::install::target::OPENCLAW.presence_probe,
            )
        };
        assert!(!probe(), "no state dir yet");
        std::fs::create_dir(&state).expect("state dir");
        assert!(probe());
    }

    #[test]
    fn an_unresolved_home_names_exactly_what_this_platform_reads() {
        let read = ["OPENCLAW_STATE_DIR", "OPENCLAW_HOME", "HOME", "USERPROFILE"];
        assert_eq!(
            resolve_openclaw_state_dir(None, None, None)
                .unwrap_err()
                .to_string(),
            io::home_unset("OpenClaw's home", &read.join("/")).to_string()
        );
        io::assert_each_home_input_resolves_alone(&read, || openclaw_state_dir().ok());
    }

    /// The plugin's selftest holds what it registers to these consts
    /// (`plugin-contract.json`); each must decode.
    #[test]
    fn every_registered_openclaw_event_decodes_to_its_gateway() {
        use pixtuoid_core::source::openclaw::decode_openclaw_hook_payload;
        for ev in OPENCLAW_EVENTS {
            let payload =
                json!({ "type": ev, "gatewayPort": 18789, "runId": "r", "phase": "start" });
            let decoded = decode_openclaw_hook_payload(payload.as_object().unwrap()).unwrap();
            assert!(
                !decoded.updates.is_empty(),
                "decode_openclaw_hook_payload has no arm for registered event `{ev}`"
            );
            assert_eq!(
                decoded.instance.as_str(),
                "18789",
                "`{ev}` must resolve its sending gateway, not fall back"
            );
        }
    }

    #[test]
    fn install_renders_plugin_with_baked_shim_path_and_sentinel() {
        in_state_dir(|| {
            let arts = plugin_artifacts("/opt/bin/pixtuoid-hook").unwrap();
            assert_eq!(arts.len(), 3, "manifest + package.json + index.js");
            let index = &arts
                .iter()
                .find(|(p, _)| p.ends_with("index.js"))
                .unwrap()
                .1;
            assert!(
                index.contains(SENTINEL),
                "entry module carries the sentinel"
            );
            assert!(
                index.contains("\"/opt/bin/pixtuoid-hook\""),
                "shim path baked JSON-escaped"
            );
            assert!(
                !index.contains(crate::install::merge::HOOK_PLACEHOLDER),
                "placeholder replaced"
            );
            assert!(
                index.contains("--source"),
                "spawns the shim with --source openclaw"
            );
        });
    }

    #[test]
    fn rendered_hook_binding_round_trips_escaped_paths() {
        for path in [
            r"C:\Program Files\Pixtuoid\pixtuoid-hook.exe",
            r#"/tmp/"quoted"/pixtuoid-hook"#,
        ] {
            let rendered = render_plugin(path).unwrap();
            let binding = rendered
                .lines()
                .find(|line| line.starts_with("const HOOK_PATH = "))
                .unwrap();
            let encoded = binding
                .strip_prefix("const HOOK_PATH = ")
                .unwrap()
                .strip_suffix(';')
                .unwrap();
            let expected_json = serde_json::to_string(path).unwrap();
            assert_eq!(binding, format!("const HOOK_PATH = {expected_json};"));
            assert_eq!(serde_json::from_str::<String>(encoded).unwrap(), path);
        }
    }

    #[test]
    fn merge_install_registers_the_plugin_dir_and_enables_it() {
        in_state_dir(|| {
            let out = merge_install("{}", "/opt/bin/pixtuoid-hook").unwrap();
            assert!(out.changed);
            let v: Value = serde_json::from_str(&out.content).unwrap();
            assert_eq!(
                v["plugins"]["entries"],
                json!({ PLUGIN_ID: { "enabled": true } })
            );
            let ours = Path::new(STATE).join("plugins").join(PLUGIN_ID);
            assert_eq!(
                v["plugins"]["load"]["paths"],
                json!([ours.to_str().unwrap()]),
                "load.paths points at the state dir's plugin dir"
            );
        });
    }

    #[test]
    fn merge_install_is_idempotent() {
        in_state_dir(|| {
            let a = merge_install("{}", "/x").unwrap();
            let b = merge_install(&a.content, "/x").unwrap();
            assert!(!b.changed, "re-install of the same state is a no-op");
        });
    }

    #[test]
    fn merge_install_preserves_foreign_config() {
        in_state_dir(|| {
            let foreign = r#"{"gateway":{"mode":"local"},"plugins":{"entries":{"anthropic":{"enabled":true}},"load":{"paths":["/some/other/plugin"]}}}"#;
            let out = merge_install(foreign, "/x").unwrap();
            let v: Value = serde_json::from_str(&out.content).unwrap();
            assert_eq!(v["gateway"]["mode"], json!("local"), "foreign keys survive");
            assert_eq!(v["plugins"]["entries"]["anthropic"]["enabled"], json!(true));
            let paths = v["plugins"]["load"]["paths"].as_array().unwrap();
            assert!(
                paths
                    .iter()
                    .any(|p| p.as_str() == Some("/some/other/plugin")),
                "foreign path kept"
            );
            assert_eq!(paths.len(), 2, "ours appended, foreign kept");
        });
    }

    #[test]
    fn include_is_detected_at_any_depth_and_only_when_present() {
        in_state_dir(|| {
            for clean in [
                json!({}),
                json!({"gateway": {"port": 18789}}),
                json!({"plugins": {"entries": {"pixtuoid": {"enabled": true}},
                               "load": {"paths": ["/o/plugins/pixtuoid"]}}}),
                json!({"notes": "$included by hand", "x": {"include": "y"}}),
            ] {
                assert!(
                    !contains_include(&clean),
                    "no {INCLUDE_KEY} here — must not be flagged: {clean}"
                );
            }

            for dirty in [
                json!({INCLUDE_KEY: "./base.json"}),
                json!({"plugins": {INCLUDE_KEY: "./plugins.json"}}),
                json!({"plugins": {"load": {"paths": [{INCLUDE_KEY: "./p.json"}]}}}),
                json!({"a": [[{"deep": {INCLUDE_KEY: "./d.json"}}]]}),
            ] {
                assert!(
                    contains_include(&dirty),
                    "an {INCLUDE_KEY} anywhere means our verdict may not describe what the \
                 gateway loads: {dirty}"
                );
            }

            let sound = merge_install("{}", "").unwrap().content;
            assert!(
                !verify_schema(&sound)
                    .notes
                    .iter()
                    .any(|n| n.contains(INCLUDE_KEY)),
                "a config we just wrote has no {INCLUDE_KEY} to report"
            );
            let mut with_include: Value = serde_json::from_str(&sound).unwrap();
            with_include["plugins"][INCLUDE_KEY] = json!("./more.json");
            let v = verify_schema(&with_include.to_string());
            assert!(
                v.notes.iter().any(|n| n.contains(INCLUDE_KEY)),
                "the note must surface — got {:?}",
                v.notes
            );
            assert!(
                v.issues.is_empty() && v.by_hand.is_empty(),
                "…but an include is not itself broken, so never a HARD issue — got {:?}",
                v
            );
        });
    }

    #[test]
    fn removing_only_our_load_path_still_counts_as_ours() {
        in_state_dir(|| {
            // A full install, then hand-drop the entry so ONLY the path identifies us.
            let installed = merge_install(r#"{"plugins":{"allow":["anthropic"]}}"#, "").unwrap();
            let mut v: Value = serde_json::from_str(&installed.content).unwrap();
            v["plugins"]["entries"]
                .as_object_mut()
                .expect("install wrote an entries map")
                .remove(PLUGIN_ID);
            assert!(
                v["plugins"]["load"]["paths"]
                    .as_array()
                    .expect("install wrote a paths array")
                    .iter()
                    .any(|p| p.as_str() == plugin_dir().unwrap().to_str()),
                "precondition: our path is what is left identifying us"
            );

            let out = merge_uninstall(&v.to_string()).unwrap();
            assert!(out.changed, "our path was removed — that IS a change");
            let after: Value = serde_json::from_str(&out.content).unwrap();
            assert!(
                !after["plugins"]["load"]["paths"]
                    .as_array()
                    .map(|a| a
                        .iter()
                        .any(|p| p.as_str() == plugin_dir().unwrap().to_str()))
                    .unwrap_or(false),
                "our path is gone: {after}"
            );
            assert_eq!(
                after["plugins"]["allow"],
                json!(["anthropic"]),
                "and the allow JOIN is undone symmetrically, leaving the user's own id"
            );
        });
    }

    #[test]
    fn install_joins_a_curated_allowlist_but_never_an_empty_one() {
        in_state_dir(|| {
            let curated = merge_install(r#"{"plugins":{"allow":["anthropic"]}}"#, "").unwrap();
            let v: Value = serde_json::from_str(&curated.content).unwrap();
            let allow = v["plugins"]["allow"].as_array().unwrap();
            assert!(
                allow.iter().any(|x| x == "pixtuoid") && allow.iter().any(|x| x == "anthropic"),
                "join the allowlist without evicting the user's own ids: {allow:?}"
            );
            let again = merge_install(&curated.content, "").unwrap();
            assert!(!again.changed, "a re-install is a semantic no-op");

            let cased = merge_install(r#"{"plugins":{"allow":["Pixtuoid"]}}"#, "").unwrap();
            let v: Value = serde_json::from_str(&cased.content).unwrap();
            assert_eq!(
                v["plugins"]["allow"],
                json!(["Pixtuoid"]),
                "upstream lowercases ids, so a case-variant already admits us — no duplicate"
            );
            assert!(
                verify_schema(&cased.content).issues.is_empty(),
                "…and the list is sound as it stands"
            );
            // Whitespace IS trimmed upstream (`policy_id` cites it), so a padded entry
            // is already us.
            let padded = merge_install(r#"{"plugins":{"allow":[" pixtuoid "]}}"#, "").unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&padded.content).unwrap()["plugins"]["allow"],
                json!([" pixtuoid "]),
                "a padded form of our id is already us — no duplicate"
            );

            // Upstream drops a blank id, so `[" "]` is as empty as `[]`.
            for unrestricted in [json!([]), json!([" "])] {
                let input = json!({ "plugins": { "allow": unrestricted } }).to_string();
                let empty = merge_install(&input, "").unwrap();
                let v: Value = serde_json::from_str(&empty.content).unwrap();
                assert_eq!(
                    v["plugins"]["allow"], unrestricted,
                    "an empty allowlist must not be written into"
                );
                let verdict = verify_schema(&empty.content);
                assert!(
                    verdict.issues.is_empty() && verdict.by_hand.is_empty(),
                    "an empty allowlist permits every plugin — not a break: {:?}",
                    verdict
                );
                assert!(
                    !verdict.notes.iter().any(|n| n.contains("`plugins.allow`")),
                    "…and not worth a note either: {:?}",
                    verdict.notes
                );
            }
        });
    }

    #[test]
    fn a_policy_id_is_js_trim_then_lowercase() {
        for ours in [
            "pixtuoid",
            "PIXTUOID",
            " Pixtuoid\t",
            "\u{FEFF}pixtuoid\u{3000}",
        ] {
            assert_eq!(policy_id(ours).as_deref(), Some(PLUGIN_ID), "{ours:?}");
        }
        assert_eq!(
            policy_id("\u{85}pixtuoid").as_deref(),
            Some("\u{85}pixtuoid"),
            "NEL is Unicode White_Space but not ECMAScript white space"
        );
        for blank in ["", " \u{FEFF}\n"] {
            assert_eq!(policy_id(blank), None, "{blank:?}");
        }
    }

    #[test]
    fn every_entries_key_upstream_reads_as_our_id_is_ours() {
        in_state_dir(|| {
            let installed = merge_install(
                r#"{"plugins":{"entries":{"Pixtuoid":{"enabled":false},"anthropic":{"enabled":true}}}}"#,
                "",
            )
            .unwrap();
            let v: Value = serde_json::from_str(&installed.content).unwrap();
            assert_eq!(
                v["plugins"]["entries"],
                json!({
                    "anthropic": { "enabled": true },
                    PLUGIN_ID: { "enabled": true },
                }),
                "install leaves ONE entry upstream reads as ours, so none overrides it"
            );

            let mut cased = v.clone();
            let entries = cased["plugins"]["entries"].as_object_mut().unwrap();
            let ours = entries.shift_remove(PLUGIN_ID).unwrap();
            entries.insert("PixTuoid".into(), ours);
            let verdict = verify_schema(&cased.to_string());
            assert!(
                verdict.issues.is_empty() && verdict.by_hand.is_empty(),
                "a case-variant key IS our entry: {:?}",
                verdict
            );

            let mut shadowed = v.clone();
            shadowed["plugins"]["entries"]["PIXTUOID"] = json!({ "enabled": false });
            assert_eq!(
                verify_schema(&shadowed.to_string()).issues,
                ["openclaw.json `plugins.entries` names pixtuoid more than once"],
                "a second spelling overrides ours field by field upstream"
            );

            let removed = merge_uninstall(&shadowed.to_string()).unwrap();
            let v: Value = serde_json::from_str(&removed.content).unwrap();
            assert_eq!(
                v["plugins"]["entries"],
                json!({ "anthropic": { "enabled": true } }),
                "every spelling of our entry goes"
            );
        });
    }

    #[test]
    fn install_folds_every_spelling_into_ours_keeping_each_setting() {
        in_state_dir(|| {
            let input = json!({ "plugins": { "entries": {
                "pixtuoid": { "enabled": false, "config": { "mode": "ours" } },
                "Pixtuoid": {
                    "hooks": { "timeoutMs": 5000 },
                    "config": { "mode": "alias", "extra": 1 },
                },
            } } });
            let out = merge_install(&input.to_string(), "").unwrap();
            let v: Value = serde_json::from_str(&out.content).unwrap();
            assert_eq!(
                v["plugins"]["entries"],
                json!({ PLUGIN_ID: {
                    "enabled": true,
                    "hooks": { "timeoutMs": 5000 },
                    "config": { "mode": "ours", "extra": 1 },
                } }),
                "every spelling's settings survive, ours winning, then our own field"
            );
        });
    }

    #[test]
    fn connect_takes_back_the_grant_an_older_pixtuoid_wrote() {
        in_state_dir(|| {
            for (hooks, kept) in [
                (
                    json!({ "allowConversationAccess": true }),
                    json!({ "enabled": true }),
                ),
                (
                    json!({ "timeoutMs": 5000, "allowConversationAccess": true }),
                    json!({ "enabled": true, "hooks": { "timeoutMs": 5000 } }),
                ),
            ] {
                let connected = merge_install("{}", "").unwrap();
                let mut older: Value = serde_json::from_str(&connected.content).unwrap();
                older["plugins"]["entries"][PLUGIN_ID]["hooks"] = hooks;
                let out = merge_install(&older.to_string(), "").unwrap();
                let v: Value = serde_json::from_str(&out.content).unwrap();
                assert_eq!(v["plugins"]["entries"][PLUGIN_ID], kept);
            }
        });
    }

    /// A JSON5 config is no break alone, but a connect can't repair the rest of a
    /// broken install in it.
    #[test]
    fn a_broken_install_in_a_json5_config_is_repaired_by_hand() {
        in_state_dir(|| {
            let shim = std::env::current_exe().unwrap();
            let tmp = tempfile::TempDir::new().unwrap();
            // Absolute on every platform, unlike STATE on Windows: the preflight
            // refuses a relative plugin dir before the merge this test is about.
            let state = tempfile::TempDir::new().unwrap();
            let cfg = tmp.path().join("openclaw.json");
            let json5 = "{\n  // pixtuoid\n  \"plugins\": {},\n}\n";
            std::fs::write(&cfg, json5).unwrap();
            let primary = crate::install::installed_primary(
                &crate::install::target::OPENCLAW,
                Some(cfg.clone()),
            )
            .expect("a config naming us reads installed");
            let v = temp_env::with_vars(
                [
                    ("OPENCLAW_STATE_DIR", Some(state.path())),
                    (crate::install::io::HOOK_OVERRIDE_ENV, Some(shim.as_path())),
                ],
                || crate::install::verify_target(&crate::install::target::OPENCLAW, &primary),
            );
            let refusal = merge_install(json5, "").unwrap_err();
            assert_eq!(v.by_hand, [format!("a connect fails: {refusal}")]);
            assert_eq!(v.repair(), crate::install::verify::Repair::ByHand);
        });
    }

    #[test]
    fn verify_flags_every_fail_closed_switch_that_silently_stops_the_plugin() {
        in_state_dir(|| {
            let installed = merge_install("{}", "").unwrap();
            let with = |mutate: &dyn Fn(&mut Value)| {
                let mut v: Value = serde_json::from_str(&installed.content).unwrap();
                mutate(&mut v);
                verify_schema(&v.to_string())
            };

            // The merge never edits the denylist, so only the user can repair it.
            let verdict = with(&|v| v["plugins"]["deny"] = json!(["pixtuoid"]));
            assert!(verdict.issues.is_empty(), "{:?}", verdict.issues);
            assert_eq!(
                verdict.by_hand,
                [
                    "openclaw.json `plugins.deny` lists pixtuoid — the plugin is denied, so it \
                  never loads; remove pixtuoid from it by hand"
                ],
                "a denylist naming us is a HARD break"
            );
            let verdict = with(&|v| v["plugins"]["deny"] = json!([" Pixtuoid"]));
            assert_eq!(
                verdict.by_hand,
                [
                    "openclaw.json `plugins.deny` lists pixtuoid — the plugin is denied, so it \
                  never loads; remove pixtuoid from it by hand"
                ],
                "upstream trims and lowercases ids, so a variant in deny blocks us"
            );

            assert_eq!(
                with(&|v| v["plugins"]["entries"] = json!({})).issues,
                ["the pixtuoid plugin entry is missing from openclaw.json"]
            );

            let verdict = with(&|v| v["plugins"]["enabled"] = json!(false));
            assert!(
                verdict.issues.is_empty() && verdict.by_hand.is_empty(),
                "the user's global switch is not OUR break: {:?}",
                verdict
            );
            assert!(
                verdict
                    .notes
                    .iter()
                    .any(|n| n.contains("`plugins.enabled = false`")),
                "…but it IS why nothing loads: {:?}",
                verdict.notes
            );
            assert!(
                !verify_schema(&installed.content)
                    .notes
                    .iter()
                    .any(|n| n.contains("plugins.enabled")),
                "an absent key is the enabled default — never reported"
            );

            let verdict = with(&|v| v["gateway"] = json!({ "$include": "./gw.json" }));
            assert!(
                verdict.notes.iter().any(|n| n.contains("$include")),
                "an include under any key must be surfaced: {:?}",
                verdict.notes
            );
        });
    }

    #[test]
    fn verify_flags_an_allowlist_that_omits_us_and_notes_json5_and_include() {
        in_state_dir(|| {
            let installed = merge_install("{}", "").unwrap();
            assert!(verify_schema(&installed.content).issues.is_empty());

            let mut v: Value = serde_json::from_str(&installed.content).unwrap();
            v["plugins"]["allow"] = json!(["anthropic"]);
            let verdict = verify_schema(&v.to_string());
            assert!(
                verdict
                    .issues
                    .iter()
                    .any(|i| i.contains("`plugins.allow` does not list pixtuoid")),
                "a fail-closed allowlist must be a HARD issue: {:?}",
                verdict.issues
            );

            let json5 = "{\n  // the user's note\n  \"plugins\": {},\n}\n";
            let verdict = verify_schema(json5);
            assert!(
                verdict.issues.is_empty() && verdict.by_hand.is_empty(),
                "a JSON5 config is legal upstream — never a hard break: {:?}",
                verdict
            );
            assert!(
                verdict.notes.iter().any(|n| n.contains("JSON5")),
                "…but it must say why it could not be verified: {:?}",
                verdict.notes
            );

            let mut v: Value = serde_json::from_str(&installed.content).unwrap();
            v["$include"] = json!("./extra.json");
            let verdict = verify_schema(&v.to_string());
            assert!(
                verdict.notes.iter().any(|n| n.contains("$include")),
                "an include must be surfaced: {:?}",
                verdict.notes
            );
        });
    }

    #[test]
    fn a_reload_mode_that_never_applies_our_write_is_noted_but_not_a_break() {
        in_state_dir(|| {
            let installed = merge_install("{}", "").unwrap();
            let with_mode = |mode: &str| {
                let mut v: Value = serde_json::from_str(&installed.content).unwrap();
                v["gateway"] = json!({ "reload": { "mode": mode } });
                verify_schema(&v.to_string())
            };
            let verdict = with_mode("off");
            assert!(
                verdict.issues.is_empty() && verdict.by_hand.is_empty(),
                "the user's own reload switch is not OUR break: {:?}",
                verdict
            );
            assert!(
                verdict
                    .notes
                    .iter()
                    .any(|n| n.contains("gateway.reload.mode = \"off\"")),
                "must be surfaced as the reason nothing loaded yet: {:?}",
                verdict.notes
            );
            for mode in ["hot", "restart", "hybrid"] {
                assert!(
                    !with_mode(mode)
                        .notes
                        .iter()
                        .any(|n| n.contains("gateway.reload.mode")),
                    "{mode} applies our write on its own — it must stay silent"
                );
            }
            assert!(
                !verify_schema(&installed.content)
                    .notes
                    .iter()
                    .any(|n| n.contains("gateway.reload.mode")),
                "an absent reload mode is the hybrid default — never reported"
            );
        });
    }

    #[test]
    fn uninstall_prunes_its_own_husk_but_keeps_anything_foreign() {
        in_state_dir(|| {
            let installed = merge_install("{}", "").unwrap();
            let removed = merge_uninstall(&installed.content).unwrap();
            assert!(removed.changed);
            let v: Value = serde_json::from_str(&removed.content).unwrap();
            assert_eq!(v, json!({}), "no husk left behind, got {v}");

            let shared = merge_install(
                r#"{"plugins":{"entries":{"anthropic":{"enabled":true}}}}"#,
                "",
            )
            .unwrap();
            let removed = merge_uninstall(&shared.content).unwrap();
            let v: Value = serde_json::from_str(&removed.content).unwrap();
            assert_eq!(v["plugins"]["entries"]["anthropic"]["enabled"], json!(true));
            assert!(v["plugins"]["entries"].get("pixtuoid").is_none());
        });
    }

    #[test]
    fn uninstall_removes_our_entry_but_keeps_foreign_ones() {
        in_state_dir(|| {
            let installed = merge_install(
                r#"{"plugins":{"entries":{"anthropic":{"enabled":true}}}}"#,
                "/x",
            )
            .unwrap();
            let removed = merge_uninstall(&installed.content).unwrap();
            assert!(removed.changed);
            let v: Value = serde_json::from_str(&removed.content).unwrap();
            assert!(
                v["plugins"]["entries"].get("pixtuoid").is_none(),
                "our entry is gone"
            );
            assert_eq!(
                v["plugins"]["entries"]["anthropic"]["enabled"],
                json!(true),
                "a foreign plugin's entry survives"
            );
            // `load.paths` held ONLY ours, so the uninstall prunes the emptied array
            // (and its `load` container) — either shape satisfies "our path removed".
            let paths = v["plugins"]["load"]["paths"].as_array();
            assert!(
                paths.is_none_or(|ps| !ps
                    .iter()
                    .any(|p| p.as_str().is_some_and(|s| s.ends_with("plugins/pixtuoid")))),
                "our load.path removed, got {paths:?}"
            );
        });
    }

    /// Entries the user added after pixtuoid's keep their place: a plain `remove` on a
    /// `preserve_order` map swaps the last one into the hole.
    #[test]
    fn uninstall_keeps_the_order_of_the_users_entries() {
        in_state_dir(|| {
            let installed = merge_install(
                r#"{"plugins":{"entries":{"anthropic":{"enabled":true}}}}"#,
                "/x",
            )
            .unwrap();
            let mut v: Value = serde_json::from_str(&installed.content).unwrap();
            let entries = v["plugins"]["entries"].as_object_mut().unwrap();
            entries.insert("b".into(), json!({}));
            entries.insert("c".into(), json!({}));
            let removed = merge_uninstall(&v.to_string()).unwrap();
            let v: Value = serde_json::from_str(&removed.content).unwrap();
            let keys: Vec<_> = v["plugins"]["entries"]
                .as_object()
                .unwrap()
                .keys()
                .collect();
            assert_eq!(keys, ["anthropic", "b", "c"]);
        });
    }

    #[test]
    fn a_crlf_config_stays_crlf() {
        in_state_dir(|| {
            let installed = merge_install("{\r\n  \"gateway\": {}\r\n}\r\n", "/x").unwrap();
            let removed = merge_uninstall(&installed.content).unwrap();
            for out in [installed.content, removed.content] {
                assert!(
                    out.ends_with("\r\n") && !out.replace("\r\n", "").contains('\n'),
                    "{out:?}"
                );
            }
        });
    }

    #[test]
    fn uninstall_keeps_a_foreign_load_path() {
        in_state_dir(|| {
            let installed = merge_install(
                r#"{"plugins":{"load":{"paths":["/some/other/plugin"]}}}"#,
                "/x",
            )
            .unwrap();
            let removed = merge_uninstall(&installed.content).unwrap();
            let v: Value = serde_json::from_str(&removed.content).unwrap();
            assert_eq!(
                v,
                json!({"plugins": {"load": {"paths": ["/some/other/plugin"]}}})
            );
        });
    }

    #[test]
    fn uninstall_of_unmanaged_config_is_a_no_op() {
        in_state_dir(|| {
            // `changed` IS the `has_hooks` signal, so any shape we did not write must
            // report false — including the empty containers our own prune produces.
            for unmanaged in [
                "{}",
                "",
                r#"{"gateway":{"mode":"local"}}"#,
                r#"{"plugins":{}}"#,
                r#"{"plugins":{"entries":{}}}"#,
                r#"{"plugins":{"load":{"paths":[]}}}"#,
                r#"{"plugins":{"allow":[]}}"#,
                r#"{"plugins":{"entries":{"anthropic":{"enabled":true}}}}"#,
            ] {
                assert!(
                    !merge_uninstall(unmanaged).unwrap().changed,
                    "uninstall must be a no-op on a config we never wrote: {unmanaged}"
                );
            }
        });
    }

    #[test]
    fn uninstall_undoes_the_allowlist_join_without_ever_emptying_it() {
        in_state_dir(|| {
            let joined = merge_install(r#"{"plugins":{"allow":["anthropic"]}}"#, "").unwrap();
            let v: Value = serde_json::from_str(&merge_uninstall(&joined.content).unwrap().content)
                .expect("valid json");
            assert_eq!(
                v["plugins"]["allow"],
                json!(["anthropic"]),
                "the user's own allowlist must come back exactly as we found it, got {v}"
            );
            assert!(v["plugins"]["entries"].get("pixtuoid").is_none());

            let lone = merge_install(r#"{"plugins":{"allow":["pixtuoid"]}}"#, "").unwrap();
            let v: Value = serde_json::from_str(&merge_uninstall(&lone.content).unwrap().content)
                .expect("valid json");
            assert_eq!(
                v["plugins"]["allow"],
                json!(["pixtuoid"]),
                "the last member must survive — emptying it widens the allowlist, got {v}"
            );

            let cased =
                merge_install(r#"{"plugins":{"allow":["anthropic","Pixtuoid"]}}"#, "").unwrap();
            let v: Value = serde_json::from_str(&merge_uninstall(&cased.content).unwrap().content)
                .expect("valid json");
            assert_eq!(
                v["plugins"]["allow"],
                json!(["anthropic"]),
                "a case-variant IS our id upstream, so it is un-joined with it, got {v}"
            );
        });
    }

    /// v0.23.0 joined exactly `PLUGIN_ID` onto any non-empty allowlist, so an
    /// upgrader can hold `[" ", "pixtuoid"]`, which upstream reads as only us.
    #[test]
    fn uninstall_undoes_a_released_join_onto_a_list_that_restricted_nothing() {
        in_state_dir(|| {
            let connected: Value =
                serde_json::from_str(&merge_install("{}", "").unwrap().content).unwrap();
            let uninstalled = |allow: Value| {
                let mut v = connected.clone();
                v["plugins"]["allow"] = allow;
                let out = merge_uninstall(&v.to_string()).unwrap();
                serde_json::from_str::<Value>(&out.content).unwrap()["plugins"]["allow"].clone()
            };
            assert_eq!(
                uninstalled(json!([" ", "pixtuoid"])),
                json!([" "]),
                "the list v0.23.0 joined comes back as it found it"
            );
            assert_eq!(
                uninstalled(json!([" ", "Pixtuoid"])),
                json!([" ", "Pixtuoid"]),
                "no version joined this spelling, so it is the user's only restriction"
            );
        });
    }

    #[test]
    fn uninstall_never_empties_the_allowlist_even_when_every_entry_is_ours() {
        in_state_dir(|| {
            for input in [
                r#"{"plugins":{"allow":["pixtuoid"," PIXTUOID "]}}"#,
                r#"{"plugins":{"allow":["pixtuoid","pixtuoid"]}}"#,
                r#"{"plugins":{"allow":["pixtuoid"]}}"#,
            ] {
                let installed = merge_install(input, "").unwrap();
                let out = merge_uninstall(&installed.content).unwrap();
                let v: Value = serde_json::from_str(&out.content).unwrap();
                assert!(
                    v["plugins"]["allow"]
                        .as_array()
                        .is_some_and(|a| restricts(a)),
                    "uninstall emptied a curated allowlist (fail-OPEN) for {input}: {v}"
                );
            }
        });
    }

    #[test]
    fn merge_refuses_a_json5_document_instead_of_dropping_its_comments() {
        in_state_dir(|| {
            // VALID JSON5 that serde_json cannot represent: a comment plus a trailing
            // comma.
            let json5 = "{\n  // my gateway notes — DO NOT LOSE\n  \"gateway\": { \"port\": 19789 },\n  \"plugins\": {},\n}\n";
            for err in [
                merge_install(json5, "/x").unwrap_err(),
                merge_uninstall(json5).unwrap_err(),
            ] {
                let msg = err.to_string();
                assert!(
                    msg.contains("not strict JSON")
                        && msg.ends_with("make it strict JSON, then try again"),
                    "the refusal must name the reason AND the step that works: {msg}"
                );
            }
        });
    }

    #[test]
    fn install_then_uninstall_round_trips() {
        in_state_dir(|| {
            let installed = merge_install("{}", "/x").unwrap();
            let removed = merge_uninstall(&installed.content).unwrap();
            let v: Value = serde_json::from_str(&removed.content).unwrap();
            assert!(v["plugins"]["entries"].get("pixtuoid").is_none());
        });
    }

    #[test]
    fn empty_content_is_treated_as_empty_document() {
        in_state_dir(|| {
            let out = merge_install("", "/x").unwrap();
            assert!(out.changed);
            assert!(serde_json::from_str::<Value>(&out.content).is_ok());
        });
    }

    #[test]
    fn hook_command_returns_absolute_path() {
        assert_eq!(
            hook_command(Path::new("/opt/bin/pixtuoid-hook"), false).unwrap(),
            "/opt/bin/pixtuoid-hook"
        );
    }
}
