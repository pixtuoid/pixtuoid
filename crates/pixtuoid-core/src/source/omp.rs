//! Oh My Pi (`omp`, <https://omp.sh/>) source. HYBRID: the durable authority is the
//! session transcript (`<sessions-root>/<encoded-cwd>/<ts>_<uuid>.jsonl`), read
//! by one `JsonlWatcher` per root: `omp_sessions_dir` owns every axis of the
//! primary root, `omp_profile_sessions_dirs` adds every other profile's.
//! Subagents persist as SEPARATE nested files (`<parent-stem>/<taskId>.jsonl`),
//! parent-linked by path. omp has no shell-hook seam — its hooks are in-process
//! TS extension modules — so the hook plane is a pixtuoid-owned bridge
//! extension (`pixtuoid/src/install/omp_extension.ts`, auto-discovered from the
//! agent dir's `extensions/`) whose payloads `decode_omp_hook_payload` claims
//! (#951). It forwards what the transcript can never carry: pre-persist
//! presence, empty-session shutdown, and the process's own `_pid`. Both
//! transports key on the sessionFile stem chain
//! ([`omp_id_from_path`]), so they mint ONE AgentId per session, as grok's do;
//! under `omp --no-extensions`, or with the bridge broken, the transcript alone
//! carries the session. Wire shape: upstream
//! [`session/`](https://github.com/can1357/oh-my-pi/tree/v19.3.0/packages/coding-agent/src/session)
//! (transcript) and
//! [`extensibility/`](https://github.com/can1357/oh-my-pi/tree/v19.3.0/packages/coding-agent/src/extensibility)
//! (extension events).

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use crate::source::decoder::DecodeResult as Result;
use serde_json::Value;

use crate::AgentId;
use crate::source::decoder::Hook;
use crate::source::decoder::{
    HeadVerdict, MAX_DECODED_FIELD_CHARS, PathKind, ellipsize, extract_top_level_cwd,
    first_non_blank_str, generic_tool_display, non_empty, required,
};
use crate::source::registry::{
    ChildEndInference, Envelope, FocusChannel, HookDecoding, Hyphen, SessionField, SourceCaps,
    SourceDescriptor, SourceKind, Transcript,
};
use crate::source::{AgentEvent, CopyId, RequestKeys, Resolution, ToolDetail};

#[cfg(feature = "native")]
mod native;
#[cfg(feature = "native")]
pub use native::OmpSource;

/// The Oh My Pi (omp) source's registry name (its `SourceDescriptor.name`).
pub const SOURCE_NAME: &str = "omp";

pub(crate) const DESCRIPTOR: SourceDescriptor = SourceDescriptor {
    name: SOURCE_NAME,
    display_name: "Oh My Pi",
    label_prefix: "om",
    verified_version: "19.3.0",
    version_probe: Some(&["omp", "--version"]),
    version_hyphen: Hyphen::Prerelease,
    home_env: Some("PI_CODING_AGENT_DIR"),
    kind: SourceKind::Agent {
        transcript: Some(Transcript {
            line_decoder: decode_omp_line,
            // The nested stem CHAIN, so a subagent task id can't collide across
            // sessions.
            id_from_path: omp_id_from_path,
            classifier: classify_path,
            head_filter: Some(omp_head),
            meta_file: None,
            cwd_extractor: extract_top_level_cwd,
            parent_extractor: None,
            #[cfg(feature = "native")]
            native: native::TRANSCRIPT,
        }),
        hook: Some(HookDecoding::ClaimsAll {
            envelope: ENVELOPE,
            decode: decode_omp_hook_payload,
            cross_fired: None,
        }),
        caps: SourceCaps {
            // The `session_exit` entry and the bridge's `session_shutdown` ride
            // every clean teardown, a SIGINT/SIGTERM/SIGHUP's included
            // (`packages/coding-agent/src/modes/session-teardown.ts:1-7`, `:55-60`
            // at `v19.2.1`). SIGKILL: `HookPidWatch` ends a bridge-stamped session; one
            // the bridge never stamped rides the open-fd probe, which enumerates
            // nothing off macOS/Linux (`fd_probe`).
            exits_can_go_unseen: true,
            // A user message and a text reply decode to no life (the `MESSAGE`
            // arm), and the bridge's `session_start` fires only at a start or a
            // `--resume` (`omp/fixtures/resume-hermetic`), so only a tool call's
            // line re-registers a swept session.
            re_registers_each_turn: false,
            // The `task` dispatch emits a toolCall/toolResult pair on the parent
            // AND the child persists its own parent-linked transcript
            // (`omp/fixtures/subagent-hermetic`).
            delegations_are_hook_silent: false,
            child_end_inference: ChildEndInference::TaskDrain,
            child_hooks_unnamed: false,
            brackets_turns: false,
        },
        // The bridge extension runs IN-PROCESS (`docs/extension-loading.md:356`
        // at `v19.2.1`), so its stamped `process.pid` IS omp's own —
        // PluginStamp trust. The router stamps the kernel start marker; the
        // click-time compare refuses a recycled pid (#527). The flip also
        // puts omp on `HookPidWatch` (prompt exits) and makes a bridge-only,
        // never-persisted session focusable from birth. Stamp-less shapes —
        // `--no-extensions`, a session predating the bridge install — still
        // focus through its `NATIVE` focus probe, which `resolve_pid` reads
        // with no channel gate.
        focus: FocusChannel::PluginStamp,
    },
    #[cfg(feature = "native")]
    native: native::NATIVE,
};

/// An advisor's transcript shares a session's artifacts directory with its
/// subagents', and omp's own sub-session scan leaves it out by name: an advisor
/// reviews the session, it is no subagent of it (`isAdvisorTranscriptName` in
/// `advisor/transcript-recorder.ts:29-35`, read at `session/sub-sessions.ts:101-106`,
/// v18.20.2).
pub(crate) fn classify_path(path: &Path) -> PathKind {
    let advisor = (path.file_name().and_then(|s| s.to_str()))
        .is_some_and(|name| name.starts_with("__advisor."));
    if advisor {
        PathKind::Ignored
    } else {
        PathKind::Session
    }
}

/// omp's loader takes a file as a session only when its first record, past the
/// optional title slot on line 1 and any malformed line, is a `session` header
/// with a string `id` (`parseSessionContent` and `isValidSessionHeader`,
/// `session/session-loader.ts:147-181` at v18.20.2); its sub-session scan drops
/// any other (`session/sub-sessions.ts:111-131`). The change journal beside each
/// session's subagents holds only edit and commit records
/// (<https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/commit/selective/journal.ts#L2-L8>),
/// so it is refused (#2087), as is a later sidecar with no session header; one omp
/// writes as a session and leaves out by name, as the advisor's, needs a name
/// rule. A prefix with no parseable record decides nothing: the record that does
/// may lie past it.
pub(crate) fn omp_head(head: &[u8]) -> HeadVerdict {
    use crate::source::admit::{lines, whole};
    let parse = |line: std::result::Result<&str, std::str::Utf8Error>| {
        line.ok()
            .and_then(|l| serde_json::from_str::<Value>(l).ok())
    };
    let mut records = lines(whole(head)).map(parse).peekable();
    if records
        .peek()
        .is_some_and(|first| first.as_ref().is_some_and(|v| v["type"] == TITLE))
    {
        records.next();
    }
    match records.flatten().next() {
        Some(v) if v["type"] == SESSION && v["id"].is_string() => HeadVerdict::Admits,
        Some(_) => HeadVerdict::Refuses,
        None => HeadVerdict::Undecided,
    }
}

/// omp's SESSIONS root — deliberately NOT
/// `omp_agent_dir().join("sessions")`, because the XDG redirect FLATTENS the
/// `agent/` segment away (`$XDG_DATA_HOME/omp/sessions`,
/// <https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L442-L447>).
/// Every directory var is read through the `.env` overlay first
/// (`with_omp_dotenv`): upstream applies those files and then REBUILDS this
/// resolver, so a var set only in `~/.env` moves the sessions dir and process env
/// alone would watch an empty directory.
#[cfg(feature = "native")]
pub(crate) fn omp_sessions_dir() -> Option<PathBuf> {
    let env = overlaid_env();
    resolve_omp_sessions_dir(
        &env,
        cfg!(any(target_os = "linux", target_os = "macos")),
        &|p| p.exists(),
    )
}

/// omp's ACTIVE agent directory, the root its extension loader scans (its
/// `EXTENSIONS_SUBDIR` child). Same `.env` overlay as
/// `omp_sessions_dir`, same profile/override precedence, but NO XDG
/// flatten: upstream's
/// [`getAgentDir()`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L652-L655)
/// returns `dirs.agentDir` un-redirected (XDG applies only per category, in
/// [`agentSubdir`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L471-L482)),
/// so a migrated-XDG user's extensions still load from here. Exported for the
/// install target — a second resolver copy is the #880 drift class.
pub fn omp_agent_dir() -> Option<PathBuf> {
    let env = overlaid_env();
    resolve_omp_agent_dir(&env)
}

/// The subdirectory omp's loader scans for extension modules: upstream joins
/// it onto each config dir
/// (<https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/discovery/builtin.ts#L510-L513>).
pub(crate) const EXTENSIONS_SUBDIR: &str = "extensions";

/// Where the bridge extension installs: [`omp_agent_dir`] +
/// `EXTENSIONS_SUBDIR` (private: the name still greps; rustdoc denies links
/// to non-public items).
pub fn omp_extensions_dir() -> Option<PathBuf> {
    Some(omp_agent_dir()?.join(EXTENSIONS_SUBDIR))
}

/// The process env under the `.env` overlay. The read is deliberately
/// UNBOUNDED, unlike `source/`'s per-refresh probe reads: a cap could truncate
/// a key upstream's own
/// [`parseEnvFile`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/env.ts#L267-L270)
/// honors.
fn overlaid_env() -> OmpEnv {
    with_omp_dotenv(
        &OmpEnv::from_process(),
        &|p| {
            // Lossy, as upstream's `readFileSync(…, "utf-8")` decodes under Bun
            // (https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/bun_core/string/immutable.rs#L2674-L2692),
            // so a stray non-UTF-8 byte hides none of the file's keys.
            std::fs::read(p)
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        },
        EnvNameCase::HOST,
    )
}

/// The process environment omp's resolver reads, injected so every arm — the
/// Windows one, the XDG one, the profile ones — unit-tests on any host.
#[derive(Clone)]
struct OmpEnv {
    home: Option<PathBuf>,
    config_dir_name: Option<String>,
    omp_profile: Option<String>,
    pi_profile: Option<String>,
    /// `PI_PROFILE` as the OVERRIDE resolver sees it, which is not always what
    /// profile SELECTION sees: upstream freezes
    /// [`activeProfile`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L503)
    /// at module load, but
    /// [`resolveActiveAgentDirOverride`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L512-L516)
    /// re-reads `PI_PROFILE` LIVE — after the `.env` overlay. Equal to `pi_profile` until
    /// `with_omp_dotenv` runs.
    pi_profile_live: Option<String>,
    /// PATH-valued, so `PathBuf` — a `String` here would drop a legal non-UTF-8
    /// override at the read. The four above are NAMES, not paths.
    agent_dir: Option<PathBuf>,
    xdg_data_home: Option<PathBuf>,
}

impl OmpEnv {
    fn from_process() -> Self {
        let var = crate::platform::text_env;
        Self {
            home: crate::platform::user_home_opt(),
            config_dir_name: var("PI_CONFIG_DIR"),
            omp_profile: var("OMP_PROFILE"),
            pi_profile: var("PI_PROFILE"),
            pi_profile_live: var("PI_PROFILE"),
            agent_dir: crate::platform::path_env("PI_CODING_AGENT_DIR"),
            xdg_data_home: crate::platform::path_env("XDG_DATA_HOME"),
        }
    }
}

/// Node's [`path.join`](https://nodejs.org/docs/v26.14.0/api/path.html#pathjoinpaths) for the ONE
/// place the difference bites: a ROOTED second segment, which Node appends while
/// Rust's [`Path::join`] lets it REPLACE the base — and omp joins `PI_CONFIG_DIR`
/// under a home it never escapes upstream
/// ([`getBaseConfigRoot`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L115-L118)).
/// The PREFIX matters as much, and only on Windows: `C:\srv\omp` stays bound to
/// `<home>\srv\omp`, not Node's literal, uncreatable `<home>\C:\srv\omp`.
fn node_join(base: &Path, segment: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for c in Path::new(segment).components() {
        match c {
            std::path::Component::Prefix(_) | std::path::Component::RootDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// [`normalizeProfileName`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L56-L81):
/// trimmed; empty or `"default"` is the implicit default profile. An invalid name
/// THROWS upstream: the module-load resolver catches it and keeps the default
/// ([`readProfileFromEnvSafe`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L99-L113)),
/// then the CLI exits on it
/// ([`runCli`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/cli.ts#L466-L506)),
/// so no omp writes under one, and it is `None` here.
fn normalize_profile_name(raw: Option<&str>) -> Option<String> {
    let n = raw?.trim();
    if n.is_empty() || n == "default" {
        return None;
    }
    // `^[a-z0-9][a-z0-9._-]{0,63}$`, plus the "." / ".." / trailing-dot bans.
    let ok_len = (1..=64).contains(&n.chars().count());
    let mut chars = n.chars();
    let head_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let tail_ok =
        chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if !ok_len || !head_ok || !tail_ok || n.ends_with('.') {
        return None;
    }
    // Windows reserved device basenames, extension included, case-insensitive.
    let stem = n.split('.').next().unwrap_or(n).to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    (!reserved).then(|| n.to_string())
}

/// [`resolveProfileEnv`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L83-L93):
/// `OMP_PROFILE` wins whenever PRESENT — an empty value selects the default profile
/// rather than falling through to `PI_PROFILE`.
fn resolve_profile(env: &OmpEnv) -> Option<String> {
    match env.omp_profile.as_deref() {
        Some(omp) => normalize_profile_name(Some(omp)),
        None => normalize_profile_name(env.pi_profile.as_deref()),
    }
}

/// The fixed path segments of a profile's tree, named once —
/// [`dirs.ts`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L120-L135)
/// joins these literals, and a silent rename upstream is the drift class
/// `EXTENSIONS_SUBDIR` already guards its own segment against.
const PROFILES_SUBDIR: &str = "profiles";
/// The agent-dir segment under a config root (flattened away by the XDG arm).
const AGENT_SUBDIR: &str = "agent";

/// [`getProfileConfigRoot`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L115-L123)
/// — `<home>/<PI_CONFIG_DIR|.omp>[/profiles/<profile>]`.
fn omp_config_root(env: &OmpEnv, profile: Option<&str>) -> Option<PathBuf> {
    let name = env
        .config_dir_name
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(".omp");
    // omp cannot start without a home: it reads `os.homedir()` at load, which
    // throws there (`packages/utils/src/dirs.ts:527` @ v18.19.0, Bun v1.4.4
    // `src/runtime/node/node_os.rs:637-645`).
    let root = node_join(env.home.as_deref()?, name);
    Some(match profile {
        Some(p) => root.join(PROFILES_SUBDIR).join(p),
        None => root,
    })
}

/// [`DirResolver`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L376-L383)'s
/// `agentDir`, plus the `isDefault` flag the XDG arm gates on.
/// Precedence: a named profile derives its own agent dir and IGNORES the override;
/// otherwise `PI_CODING_AGENT_DIR` wins, except when it equals the
/// `PI_PROFILE`-derived dir —
/// [`resolvePreProfileAgentDir`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L485-L501)
/// drops that value, since a parent's `setProfile` exported it rather than the user
/// choosing it.
fn resolve_omp_agent_dir_parts(env: &OmpEnv) -> Option<(PathBuf, bool, Option<String>)> {
    let profile = resolve_profile(env);
    let default_agent = omp_config_root(env, profile.as_deref())?.join(AGENT_SUBDIR);
    if profile.is_some() {
        return Some((default_agent, true, profile));
    }
    let override_dir = env.agent_dir.clone().filter(|v| {
        let derived = normalize_profile_name(env.pi_profile_live.as_deref())
            .and_then(|p| omp_config_root(env, Some(&p)))
            .map(|r| r.join(AGENT_SUBDIR));
        derived.is_none_or(|d| *v != d)
    });
    match override_dir {
        Some(v) => Some((
            crate::platform::warn_if_relative_override("PI_CODING_AGENT_DIR", v),
            false,
            profile,
        )),
        None => Some((default_agent, true, profile)),
    }
}

fn resolve_omp_agent_dir(env: &OmpEnv) -> Option<PathBuf> {
    resolve_omp_agent_dir_parts(env).map(|(d, _, _)| d)
}

/// [`getSessionsDir()`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L1069-L1071)
/// = `agentSubdir(undefined, "sessions", "data")`.
#[cfg(feature = "native")]
fn resolve_omp_sessions_dir(
    env: &OmpEnv,
    xdg_platform: bool,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let (agent_dir, is_default, profile) = resolve_omp_agent_dir_parts(env)?;
    let xdg = (xdg_platform && is_default)
        .then(|| xdg_app_root(env.xdg_data_home.as_deref(), profile.as_deref(), exists))
        .flatten();
    // The flatten lives here: with XDG the base REPLACES `<…>/agent`, it does
    // not sit under it.
    Some(xdg.unwrap_or(agent_dir).join("sessions"))
}

/// Sessions dirs of every OTHER profile — the roots the primary
/// [`omp_sessions_dir`] resolution does not cover. Enumerated from the
/// `profiles/` child of the base config root, each derived with the SAME
/// precedence as the selected profile (its own `agent` dir; the XDG arm
/// flattens `agent/` away where its candidate exists). The env-selected
/// profile is excluded: its dir IS the primary root. Sorted so the watcher
/// set is deterministic. Only the SELECTED profile's `.env` files overlay the
/// env (upstream freezes the resolver per process the same way:
/// <https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/env.ts#L289-L293>),
/// so another profile's own `.env` relocations are unseen here.
#[cfg(feature = "native")]
pub(crate) fn omp_profile_sessions_dirs() -> Vec<PathBuf> {
    let env = overlaid_env();
    omp_profile_sessions_dirs_resolved(
        &env,
        cfg!(any(target_os = "linux", target_os = "macos")),
        &|p| p.exists(),
        &|profiles| {
            let Ok(entries) = std::fs::read_dir(profiles) else {
                return Vec::new();
            };
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        },
    )
}

/// The dir [`omp_profile_sessions_dirs`] enumerates, so each new entry in it
/// is a new profile.
#[cfg(feature = "native")]
pub(crate) fn omp_profiles_dir() -> Option<PathBuf> {
    let env = overlaid_env();
    profiles_dir(&env)
}

#[cfg(feature = "native")]
fn profiles_dir(env: &OmpEnv) -> Option<PathBuf> {
    Some(omp_config_root(env, None)?.join(PROFILES_SUBDIR))
}

#[cfg(feature = "native")]
fn omp_profile_sessions_dirs_resolved(
    env: &OmpEnv,
    xdg_platform: bool,
    exists: &dyn Fn(&Path) -> bool,
    list_profiles: &dyn Fn(&Path) -> Vec<String>,
) -> Vec<PathBuf> {
    let (Some(profiles), Some(primary)) = (
        profiles_dir(env),
        resolve_omp_sessions_dir(env, xdg_platform, exists),
    ) else {
        return Vec::new();
    };
    // Through the same validator omp applies: a dir failing its name regex (or
    // a stray `default`) is one omp can never select, so watching it would
    // follow a root omp never writes.
    let mut names: Vec<String> = list_profiles(&profiles)
        .iter()
        .filter_map(|n| normalize_profile_name(Some(n)))
        .collect();
    names.sort();
    names
        .iter()
        .filter_map(|p| {
            let agent = omp_config_root(env, Some(p))?.join(AGENT_SUBDIR);
            let xdg = xdg_platform
                .then(|| xdg_app_root(env.xdg_data_home.as_deref(), Some(p), exists))
                .flatten();
            Some(xdg.unwrap_or(agent).join("sessions"))
        })
        .filter(|d| *d != primary)
        .collect()
}

/// [`resolveIf`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L400-L419):
/// `$XDG_DATA_HOME/omp` (or its `profiles/<name>` child) when that
/// directory EXISTS — the existence gate is what keeps a not-yet-migrated user on
/// the home-rooted layout. Linux and macOS only, and only for a DEFAULT agent dir.
/// The file's own
/// [header](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L7-L11)
/// claims there is no existence check; its code calls `fs.existsSync`.
#[cfg(feature = "native")]
fn xdg_app_root(
    xdg_data_home: Option<&Path>,
    profile: Option<&str>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let app_root = node_join(xdg_data_home?, "omp");
    let candidate = match profile {
        Some(p) => app_root.join(PROFILES_SUBDIR).join(p),
        None => app_root,
    };
    exists(&candidate).then_some(candidate)
}

/// Overlay omp's `.env` files onto `env` as upstream does: located with the
/// resolver frozen at module load (hence the PRE-overlay `env`,
/// <https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/env.ts#L289-L293>),
/// then the resolver is REBUILT from the merged env
/// (<https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/env.ts#L394-L399>).
/// Shell wins over every file, the first file to define a key wins
/// (<https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/env.ts#L383-L392>),
/// and profile SELECTION is deliberately NOT overlaid — upstream reuses the frozen
/// profile (<https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L544-L559>).
/// Upstream's `$CWD/.env` is the FIRST and strongest of its four files (that
/// first-wins loop iterates project→agent→config→home, and Bun autoloads the cwd
/// dotenv before the resolver freezes:
/// <https://bun.com/docs/runtime/environment-variables#setting-environment-variables>),
/// unreachable out-of-process because pixtuoid never knows which directory
/// omp was launched from.
fn with_omp_dotenv(
    env: &OmpEnv,
    read: &dyn Fn(&Path) -> Option<String>,
    names: EnvNameCase,
) -> OmpEnv {
    let agent_dir = resolve_omp_agent_dir_parts(env).map(|(dir, _, _)| dir);
    let config_root = omp_config_root(env, resolve_profile(env).as_deref());
    let files = [
        agent_dir.map(|d| d.join(".env")),
        config_root.map(|r| r.join(".env")),
        env.home.as_deref().map(|h| h.join(".env")),
    ];

    let mut out = env.clone();
    for (key, value) in files
        .into_iter()
        .flatten()
        .filter_map(|p| read(&p))
        .flat_map(|text| parse_omp_env_file(&text, names))
    {
        // The falsy fill test (`!Bun.env[key]`) splits by kind: a NAME keeps whatever
        // the shell had, while `path_env` already resolved a blank PATH to `None`.
        match &*names.fold(&key) {
            "PI_CONFIG_DIR" => fill_name(&mut out.config_dir_name, value),
            "PI_PROFILE" => fill_name(&mut out.pi_profile_live, value),
            "PI_CODING_AGENT_DIR" => fill_path(&mut out.agent_dir, value),
            "XDG_DATA_HOME" => fill_path(&mut out.xdg_data_home, value),
            _ => {}
        }
    }
    out
}

/// Fill a NAME slot the shell left unset or empty (upstream's
/// [falsy test](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/env.ts#L387),
/// for which a whitespace-only value is set).
fn fill_name(slot: &mut Option<String>, value: String) {
    if slot.as_deref().is_none_or(str::is_empty) {
        *slot = Some(value);
    }
}

/// Fill a PATH slot the shell left unset. `platform::path_env` already mapped a
/// blank value to `None`: a whitespace-only one is truthy upstream, but it
/// [resolves](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L382)
/// against omp's cwd, which pixtuoid never knows.
fn fill_path(slot: &mut Option<PathBuf>, value: String) {
    if slot.is_none() && !value.trim().is_empty() {
        *slot = Some(PathBuf::from(value));
    }
}

/// Upstream [`parseEnvFile`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/env.ts#L262-L287):
/// the runtime's dotenv grammar, then only names [`is_valid_env_name`] admits and
/// NUL-free values
/// ([`isSafeEnvValue`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/env.ts#L34-L36)).
/// The `OMP_<X>` → `PI_<X>` aliasing runs AFTER the whole file is read because
/// upstream lets it OVERRIDE an explicit `PI_` key. The pairs keep the object's
/// order: on Windows two of its keys can name one var, and the overlay's first
/// fill wins.
fn parse_omp_env_file(text: &str, names: EnvNameCase) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = DotenvParser::parse(text, names)
        .into_iter()
        .filter(|(k, v)| is_valid_env_name(k) && !v.contains('\0'))
        .collect();
    let aliases: Vec<_> = out
        .iter()
        .filter_map(|(k, v)| Some((format!("PI_{}", k.strip_prefix("OMP_")?), v.clone())))
        .collect();
    // A JS property write: exact-case on every host, in place or appended.
    for (key, value) in aliases {
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => *v = value,
            None => out.push((key, value)),
        }
    }
    out
}

/// How env var names compare. Windows' are case-insensitive, and Bun follows
/// it both in its dotenv
/// [map](https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/dotenv/env_loader.rs#L1310-L1317)
/// and in `process.env`, which
/// [`Bun.env` is](https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/jsc/bindings/BunObject.cpp#L104-L111)
/// ([its proxy upper-cases every key](https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/js/builtins/ProcessObjectInternals.ts#L483-L519)).
#[derive(Clone, Copy)]
enum EnvNameCase {
    Exact,
    /// ASCII is enough: every name compared passed Bun's ASCII key charset.
    AsciiCaseInsensitive,
}

impl EnvNameCase {
    const HOST: Self = if cfg!(windows) {
        Self::AsciiCaseInsensitive
    } else {
        Self::Exact
    };

    /// The form two names that compare equal share.
    fn fold(self, name: &str) -> Cow<'_, str> {
        match self {
            Self::Exact => Cow::Borrowed(name),
            Self::AsciiCaseInsensitive => Cow::Owned(name.to_ascii_uppercase()),
        }
    }
}

/// Bun's `WHITESPACE_CHARS`: ASCII only, so a value keeps the NBSP `str::trim`
/// would drop.
const DOTENV_WHITESPACE: [char; 6] = ['\t', '\u{b}', '\u{c}', ' ', '\n', '\r'];

/// The grammar of upstream's `parseEnv` (`node:util`), which under the Bun its
/// [`engines`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/package.json#L57-L59)
/// requires is Bun's dotenv
/// [`Parser`](https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/dotenv/env_loader.rs#L948-L1300),
/// run [without `$VAR` expansion](https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/runtime/node/node_util_binding.rs#L144-L146).
/// A quoted value may span lines, so one cursor walks the whole file; each
/// method is its namesake there.
struct DotenvParser<'a> {
    rest: &'a str,
}

impl<'a> DotenvParser<'a> {
    /// Every assignment in `src` in first-seen order; a later duplicate, as
    /// `names` compares them, replaces the value but keeps the first spelling.
    fn parse(src: &'a str, names: EnvNameCase) -> Vec<(String, String)> {
        // `parse_bytes` drops the UTF-8 BOM Notepad writes.
        let mut p = Self {
            rest: src.strip_prefix('\u{feff}').unwrap_or(src),
        };
        let mut out: Vec<(String, String)> = Vec::new();
        while !p.rest.is_empty() {
            match p.parse_key(true) {
                Some(key) => {
                    let value = p.parse_value();
                    match out
                        .iter_mut()
                        .find(|(k, _)| names.fold(k) == names.fold(key))
                    {
                        Some((_, v)) => *v = value,
                        None => out.push((key.to_owned(), value)),
                    }
                }
                None => p.skip_line(),
            }
        }
        out
    }

    fn skip_line(&mut self) {
        self.rest = self
            .rest
            .split_once(['\n', '\r'])
            .map_or("", |(_, next)| next);
    }

    fn skip_whitespaces(&mut self) {
        self.rest = self.rest.trim_start_matches(DOTENV_WHITESPACE);
    }

    /// A key and its `=` or `: `, consumed; on `None` nothing past the leading
    /// whitespace is.
    fn parse_key(&mut self, check_export: bool) -> Option<&'a str> {
        if check_export {
            self.skip_whitespaces();
        }
        let start = self.rest;
        let len = start
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
            .unwrap_or(start.len());
        if len > 0 {
            let (key, after) = start.split_at(len);
            self.rest = after;
            self.skip_whitespaces();
            // Bun also requires whitespace after `export`, which the word ending
            // already implies: nothing that directly follows it can start a key.
            if check_export
                && key == "export"
                && let Some(key) = self.parse_key(false)
            {
                return Some(key);
            }
            if let Some(value) = self.rest.strip_prefix('=') {
                self.rest = value;
                return Some(key);
            }
            if let Some(value) = self
                .rest
                .strip_prefix(':')
                .and_then(|r| r.strip_prefix(DOTENV_WHITESPACE))
            {
                self.rest = value;
                return Some(key);
            }
        }
        self.rest = start;
        None
    }

    /// The text up to the first unescaped twin of the opening `quote`, the rest
    /// of that line dropped; `None` when nothing closes it.
    fn parse_quoted(&mut self, quote: char) -> Option<String> {
        let body = self.rest.strip_prefix(quote)?;
        let mut chars = body.char_indices();
        while let Some((i, c)) = chars.next() {
            if c == '\\' {
                chars.next();
            } else if c == quote {
                self.rest = chars.as_str();
                self.skip_line();
                return Some(unescape_dotenv_quoted(&body[..i], quote));
            }
        }
        None
    }

    fn parse_value(&mut self) -> String {
        let start = self.rest;
        self.skip_whitespaces();
        if let Some(quote @ ('`' | '"' | '\'')) = self.rest.chars().next()
            && let Some(value) = self.parse_quoted(quote)
        {
            return value;
        }
        // Read from BEFORE the whitespace, so a quote nothing closes stays text
        // and an unquoted value never starts on a later line.
        let end = start.find(['#', '\r', '\n']).unwrap_or(start.len());
        self.rest = &start[end..];
        start[..end].trim_matches(DOTENV_WHITESPACE).to_owned()
    }
}

/// Bun's in-quote rewrite: a raw CR or CRLF becomes LF, and only inside double
/// quotes do `\n` and `\r` become LF and CR; every other escape stays as written.
fn unescape_dotenv_quoted(body: &str, quote: char) -> String {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quote == '"' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                other => {
                    out.push('\\');
                    out.extend(other);
                }
            },
            '\r' => {
                chars.next_if_eq(&'\n');
                out.push('\n');
            }
            c => out.push(c),
        }
    }
    out
}

/// Upstream [`isValidEnvName`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/env.ts#L11-L20):
/// the strict POSIX shell-identifier shape, so a dotenv key that no shell could
/// export never reaches the resolver.
fn is_valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Does a path component look like a ROOT session file stem
/// ([`${fileSafeTimestamp}_${uuid}`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/session/session-manager.ts#L2277-L2279))?
/// Subagent stems are task ids (`Alpha`,
/// `GoodWolf`) and never date-shaped. The `T` check is case-insensitive: on
/// Windows the per-line decoder receives the `normalize_path_key`'d path
/// (LOWERCASED), so requiring an upper-case `T` breaks the whole stem chain.
fn looks_like_session_stem(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() > 20
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10].eq_ignore_ascii_case(&b'T')
        && s.contains('_')
}

/// The stem chain from the root session down to this transcript, e.g.
/// `["<ts>_<uuid>", "Alpha", "Child"]` for `…/<ts>_<uuid>/Alpha/Child.jsonl`; a
/// root transcript is `[stem]`. PURE and case-preserving, so the fixture-fed
/// conformance goldens stay platform-invariant — the Windows case-fold belongs at
/// the WATCHER seam (`walk.rs`, and the probe's own boundary), never here.
fn stem_chain(path: &Path) -> Vec<String> {
    let own = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let mut chain = vec![own];
    let mut cur = path.parent();
    while let Some(dir) = cur {
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            break;
        };
        if looks_like_session_stem(name) {
            chain.push(name.to_string());
            break;
        }
        // Bound the climb at omp's layout boundaries: above the watched root a
        // date-shaped dir (`~/backups/2026-…_snap/`) would fake a subagent chain.
        if name == "sessions" || name.starts_with('-') {
            break;
        }
        // A task-id dir is indistinguishable from a foreign one until the root stem
        // shows up above it, so collect speculatively and discard below.
        chain.push(name.to_string());
        cur = dir.parent();
    }
    if chain.last().is_some_and(|top| looks_like_session_stem(top)) {
        chain.reverse();
        chain
    } else {
        chain.truncate(1);
        chain
    }
}

/// AgentId key: the root stem for a root transcript; the `/`-joined stem chain for
/// a (nested) subagent, so `Alpha` under two different sessions never collides.
/// Also the `session_id` [`decode_omp_line`] mints, so its `SessionStart` and the
/// watcher's first-sight one agree on one key.
pub fn omp_id_from_path(path: &Path) -> String {
    stem_chain(path).join("/")
}

/// The parent's key (the chain minus the last segment); `None` for a root. The
/// `task` tool persists each child as a SEPARATE file
/// `<parent-path-minus-.jsonl>/<taskId>.jsonl`, recursively — the linkage is that
/// PATH NESTING, never a header field (a child header carries no `parentSession`).
pub(crate) fn omp_parent_key_from_path(path: &Path) -> Option<String> {
    let chain = stem_chain(path);
    (chain.len() > 1).then(|| chain[..chain.len() - 1].join("/"))
}

/// The header entry (line 2; line 1 is a fixed-width `title` slot
/// ([`serializeTitleSlot`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/session/session-title-slot.ts#L111-L122))
/// that omp rewrites IN PLACE at offset 0
/// ([`updateSessionTitle`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/session/session-storage.ts#L1069-L1086)),
/// which the tail cursor sits past, so it is never re-read). omp appends, but some
/// writes rewrite the file whole at its path, e.g. a tool-output prune
/// ([`rewriteEntries`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/session/session-manager.ts#L3931-L3939))
/// or the next write after a load migration
/// ([`#rewriteRequired`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/session/session-manager.ts#L1119-L1122));
/// the path-keyed cursor re-reads such a file from the top only when it ends before
/// the cursor. A fork or a move
/// ([`fork`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/session/session-manager.ts#L2683-L2699),
/// [`moveTo`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/session/session-manager.ts#L2732-L2744))
/// writes a new path, a new transcript whose copies [`entry_copy`] counts once.
const SESSION: &str = "session";

/// A turn entry. `role:"assistant"` content carries `toolCall` blocks
/// (`{id,name,arguments}`); `role:"toolResult"` closes one by `toolCallId`. Its
/// `usage.input` EXCLUDES the cache share (`totalTokens` = input + output +
/// cacheRead + cacheWrite), so fresh spend is input + cacheWrite + output — cache
/// READS are re-served context, not new spend.
const MESSAGE: &str = "message";

/// A model call outside the conversation, its `usage` a turn's shape: a
/// session title since 18.18.4, a judgment, a cache-warm refresh. omp's own
/// totals count it beside the turns, and none appears as a turn too
/// (`docs/session.md:214-220`,
/// `packages/coding-agent/src/session/session-stats.ts:72-93` at v18.18.8;
/// <https://github.com/can1357/oh-my-pi/pull/18491>).
const MODEL_USAGE: &str = "model_usage";

/// The `custom` entry. Its `customType:"tool_execution_start"` duplicates
/// each toolCall right before execution and is deliberately NOT decoded — the same
/// `tool_use_id` would double-count `tool_call_count`.
const CUSTOM: &str = "custom";

/// A `--thinking` pin change, forwarded RAW: the dossier shows the wire's own
/// word, so translating would be a second vocabulary to
/// keep in sync. Its `configured` field is the user's PIN, not the turn's level.
const THINKING_LEVEL_CHANGE: &str = "thinking_level_change";
const TITLE: &str = "title";
const TITLE_CHANGE: &str = "title_change";
/// The title payload key read by both first-sight and live carriers. It happens
/// to match the `title` entry type today; keep the authorities separate so one
/// upstream rename cannot silently rewrite both surfaces.
const TITLE_FIELD: &str = "title";

/// The `customType` marking a clean teardown — the ONLY structural end omp writes.
/// The guard falls through to `_ => vec![]`: rename it upstream and no omp
/// TRANSCRIPT ever ends cleanly, with no breadcrumb. Appended on every clean
/// teardown, SIGINT/SIGTERM included; its reason/kind is
/// ignored, because every kind ("normal"|"signal"|"fatal"|"process_exit") IS an
/// end. Skipped when the session never produced an assistant message (the
/// bridge's `session_shutdown` ends that one outright), and SIGKILL writes
/// nothing — with the bridge `HookPidWatch` catches it; without, the
/// stale-sweep.
const SESSION_EXIT: &str = "session_exit";

/// The `customType`s of an approval wait and its outcome, flushed to the file
/// before the extension event fires and before the prompt opens
/// (`session/tool-approval-records.ts:5-6`, `:38-39`,
/// `extensibility/extensions/wrapper.ts:416-450` at v19.1.0). A session with no
/// file (`--no-session`, `session/session-manager.ts:2137-2144`) records none,
/// and so shows no wait.
const TOOL_APPROVAL_REQUESTED: &str = "tool_approval_requested";
const TOOL_APPROVAL_RESOLVED: &str = "tool_approval_resolved";

/// The turn role carrying tool calls. Its `model` is read BARE, never the
/// provider-prefixed `model_change` form, so the dossier shows the
/// vocabulary CC/codex/copilot emit. `model_change` itself stays undecoded: every
/// assistant message re-stamps the bare `model` anyway — one turn's lag.
const ROLE_ASSISTANT: &str = "assistant";

const ROLE_TOOL_RESULT: &str = "toolResult";

/// The assistant-content block a tool call arrives in. Its `id` is a REQUIRED
/// pairing key on a block we decode, so an absent one is upstream drift rather than
/// a line we ignore — breadcrumb, then drop. An unkeyable `toolResult` is the same
/// case: it could never close its Start, leaking Running forever.
const BLOCK_TOOL_CALL: &str = "toolCall";

/// The tool that BLOCKS on human input: its `ToolUseStart` makes the ask's own
/// tool_use_id a member of the reducer's action request, so the answer's
/// `toolResult` resolves the Wait. The request takes as its member the call
/// shown when it is raised, so ask pairs are appended LAST: each ask's [`AgentEvent::UserActionRequest`]
/// directly follows its own start, never a sibling's.
const TOOL_ASK: &str = "ask";

/// The tool-call block's intent as omp resolved it: the model's `i` trimmed of
/// trailing dots, none for a tool whose own schema owns `i`, else the one its
/// tool derives, written before the block is persisted
/// (`packages/agent/src/agent-loop.ts:3167-3184`, `:2401`, `:2434` at `v18.18.8`).
const INTENT_FIELD: &str = "intent";

/// The tool-call `block`'s resolved intent, `None` when absent or blank.
fn omp_intent(block: &Value) -> Option<&str> {
    block
        .get(INTENT_FIELD)?
        .as_str()
        .and_then(crate::source::decoder::non_blank)
}

/// `prefix·<text>` at the label cap — the ONE place omp assembles a
/// content-derived label, shared by the subagent-stem deriver and the session
/// title, so neither can bypass the bound that keeps an untrusted string out of
/// the painter and the headless summary. The prefix is read from the registry,
/// never hardcoded (invariant #3).
fn omp_label(source: &str, text: &str) -> String {
    let prefix = crate::source::decoder::label_prefix_for(source);
    crate::state::SlotLabel::join(prefix, &ellipsize(text, MAX_DECODED_FIELD_CHARS))
}

/// omp label: a NESTED transcript is a subagent, and its file STEM is the
/// human-authored `tasks[].name` the parent dispatched it under (`Alpha`,
/// `OmpWireFormat`) — which the default deriver throws away. omp subagents run
/// IN-PROCESS, so a child's `session` header repeats the parent's `cwd`
/// verbatim: `prefix·<cwd-basename>` renders a whole delegation fan-out as N
/// identical labels, separated only by the disambiguation suffix. A ROOT keeps
/// the shared cwd derivation as its FLOOR — superseded by the session title,
/// which reaches first sight through [`omp_head_title`] and the live stream
/// through the decoder's `title_change` arm.
// The watcher wiring is `native`, and the registry conformance test is the only
// other caller.
#[cfg(any(feature = "native", test))]
pub(crate) fn omp_derive_label(path: &Path, source: &str, cwd: &Path) -> String {
    if omp_parent_key_from_path(path).is_some()
        && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
    {
        return omp_label(source, stem);
    }
    crate::source::decoder::derive_prefixed_label(source, cwd)
}

/// The session title off ONE head line, for the first-sight label. omp writes
/// the title into a fixed-width line-1 slot precisely so it is readable without
/// the transcript — which is what makes it the right carrier here: when the
/// backlog is skipped (an oversized root, a revival's tail-only read) the
/// decoder's `title` arm never runs, and the label would fall back to the cwd
/// basename every concurrent session in a repo shares.
///
/// EMPTY is not a title: omp writes the slot at birth and fills it later, and
/// leaves SUBAGENT titles empty forever — `None` keeps the stem/cwd deriver.
// Same gate as `omp_derive_label`: the only non-test caller is the `native`
// watcher wiring.
#[cfg(any(feature = "native", test))]
pub(crate) fn omp_head_title(v: &Value) -> Option<String> {
    let obj = v.as_object()?;
    matches!(obj.get("type").and_then(|t| t.as_str()), Some(TITLE)).then_some(())?;
    non_empty(obj, TITLE_FIELD).map(|title| omp_label(SOURCE_NAME, title))
}
/// The entry's id and timestamp, then `tail`: unique across omp's
/// transcripts, which an entry id alone is not (8 hex chars, checked against
/// its own session: `session-migrations.ts:4-11` at v18.16.0), and kept by a
/// fork, which copies each entry whole (`session-manager.ts:2486-2512`,
/// `:4225-4261` at v18.16.0). omp's own stats key on the same pair
/// (`packages/stats/src/db.ts:898-913` at v18.15.0).
fn entry_copy(entry: &serde_json::Map<String, Value>, tail: &str) -> Option<String> {
    let id = non_empty(entry, "id")?;
    let stamp = non_empty(entry, "timestamp")?;
    Some(format!("{id}@{stamp}{tail}"))
}

/// The fresh spend (see [`MESSAGE`]) of the `usage` its `entry` carries, a
/// turn's or a side call's.
fn omp_usage(
    acting: AgentId,
    entry: &serde_json::Map<String, Value>,
    usage: Option<&Value>,
) -> Option<AgentEvent> {
    let usage = usage?.as_object()?;
    let field = |k: &str| usage.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
    let fresh = field("input")
        .saturating_add(field("cacheWrite"))
        .saturating_add(field("output"));
    (fresh > 0).then(|| AgentEvent::Usage {
        agent_id: acting,
        fresh_tokens: fresh,
        // A prune or compaction rewrites the file whole with each entry's own id
        // (https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/session/session-manager.ts#L1792-L1817),
        // so an entry read twice counts once.
        reading_id: non_empty(entry, "id").map(str::to_owned),
        copy_id: entry_copy(entry, "").map(CopyId::new),
    })
}

/// Decode one omp session JSONL line into zero or more `AgentEvent`s.
/// Unknown entry types / roles and malformed shapes return `vec![]` — the
/// upstream loader is itself lenient
/// ([`parseJsonlLenient`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/session/session-loader.ts#L165-L173)).
pub fn decode_omp_line(transcript_path: &str, source: &str, v: Value) -> Vec<AgentEvent> {
    let path = Path::new(transcript_path);
    let acting = AgentId::from_parts(source, &omp_id_from_path(path));
    let Some(obj) = v.as_object() else {
        return vec![];
    };
    let kind = obj.get("type").and_then(|s| s.as_str()).unwrap_or("");

    match kind {
        SESSION => {
            let cwd = required(source, SESSION, "cwd", |k| obj.get(k)?.as_str()).unwrap_or("");
            let parent_id = omp_parent_key_from_path(path).map(|k| AgentId::from_parts(source, &k));
            vec![AgentEvent::SessionStart {
                agent_id: acting,
                source: source.to_string(),
                session_id: omp_id_from_path(path),
                cwd: PathBuf::from(cwd),
                parent_id,
            }]
        }
        MESSAGE => {
            let Some(msg) = obj.get("message") else {
                return vec![];
            };
            match msg.get("role").and_then(|r| r.as_str()) {
                Some(ROLE_ASSISTANT) => {
                    let mut out: Vec<AgentEvent> = AgentEvent::model_info(
                        acting,
                        msg.get("model").and_then(|m| m.as_str()),
                        None,
                    )
                    .into_iter()
                    .collect();
                    out.extend(omp_usage(acting, obj, msg.get("usage")));
                    let Some(blocks) = msg.get("content").and_then(|c| c.as_array()) else {
                        return out;
                    };
                    for (index, b) in blocks.iter().enumerate().filter(|(_, b)| {
                        b.get("type").and_then(|t| t.as_str()) == Some(BLOCK_TOOL_CALL)
                    }) {
                        let Some(id) =
                            required(source, BLOCK_TOOL_CALL, "id", |k| b.get(k)?.as_str())
                        else {
                            continue;
                        };
                        let name =
                            required(source, BLOCK_TOOL_CALL, "name", |k| b.get(k)?.as_str())
                                .unwrap_or("");
                        out.push(AgentEvent::ToolUseStart {
                            agent_id: acting,
                            tool_use_id: Some(id.to_string()),
                            detail: Some(omp_tool_detail(name, b.get("arguments"), omp_intent(b))),
                            // The provider mints the call's id, and a local model's
                            // need not be unique.
                            copy_id: entry_copy(obj, &format!("#{index}")).map(CopyId::new),
                        });
                        if name == TOOL_ASK {
                            out.push(AgentEvent::user_action_request(
                                acting,
                                Some(omp_ask_reason(omp_intent(b))),
                                RequestKeys {
                                    tool_use_id: Some(id.to_string()),
                                    ..RequestKeys::default()
                                },
                            ));
                        }
                    }
                    out
                }
                Some(ROLE_TOOL_RESULT) => {
                    let Some(tool_call_id) =
                        required(source, ROLE_TOOL_RESULT, "toolCallId", |k| {
                            msg.get(k)?.as_str()
                        })
                    else {
                        return vec![];
                    };
                    vec![AgentEvent::ToolUseEnd {
                        agent_id: acting,
                        tool_use_id: Some(tool_call_id.to_string()),
                    }]
                }
                // user / developer / bashExecution / … — not sprite-visible.
                _ => vec![],
            }
        }
        MODEL_USAGE => omp_usage(acting, obj, obj.get("usage"))
            .into_iter()
            .collect(),
        CUSTOM => match obj.get("customType").and_then(|c| c.as_str()) {
            Some(SESSION_EXIT) => vec![AgentEvent::SessionEnd {
                agent_id: acting,
                as_child: omp_parent_key_from_path(path).is_some(),
            }],
            Some(record @ (TOOL_APPROVAL_REQUESTED | TOOL_APPROVAL_RESOLVED)) => {
                omp_approval(acting, source, record, obj)
                    .into_iter()
                    .collect()
            }
            _ => vec![],
        },
        THINKING_LEVEL_CHANGE => AgentEvent::model_info(
            acting,
            None,
            obj.get("thinkingLevel").and_then(|l| l.as_str()),
        )
        .into_iter()
        .collect(),
        // The only human-readable name a ROOT transcript has. An unguarded Rename
        // would blank it and wipe every subagent's dispatch-name label — the empty
        // slot's WHY is on `omp_head_title`.
        TITLE | TITLE_CHANGE => match non_empty(obj, TITLE_FIELD) {
            Some(title) => vec![AgentEvent::Rename {
                agent_id: acting,
                label: omp_label(source, title),
            }],
            None => vec![],
        },
        // Not sprite-visible (`model_change` among them — see `ROLE_ASSISTANT`).
        _ => vec![],
    }
}

/// omp's tool-detail dispatch. The subagent dispatch is the `task` tool,
/// detected by NAME only: `arguments` are model-authored, so a hallucinated
/// `subagent_type` key must not flip an ordinary tool to Delegating.
fn omp_tool_detail(tool: &str, args: Option<&Value>, intent: Option<&str>) -> ToolDetail {
    if tool == "task" {
        return ToolDetail::Task;
    }
    // The intent sits LAST, below every concrete target — a path beats a
    // paraphrase of that path. It earns its place on the tools with no keyed
    // target at all (`edit`, `todo`, `job`, `hub`, …).
    const KEYS: &[&str] = &["command", "path", "pattern", "query"];
    let target = args.and_then(|a| first_non_blank_str(a, KEYS));
    generic_tool_display(tool, target.or(intent))
}

/// The [`AgentEvent::UserActionRequest`] reason for an `ask` round: the call's
/// intent, else the bare tool name. The question itself sits in one HTML form
/// (`packages/coding-agent/src/tools/ask.ts:61-63` at `v18.18.8`), which the
/// intent paraphrases.
fn omp_ask_reason(intent: Option<&str>) -> String {
    intent.map_or_else(
        || TOOL_ASK.to_owned(),
        |i| ellipsize(i, MAX_DECODED_FIELD_CHARS),
    )
}

/// The event an approval `record` `entry` carries for the call its `data`
/// names: the wait, then its resume or its end (`data`'s shape:
/// `session/tool-approval-records.ts:9-26` at v19.1.0). The call id, the tool
/// name and `approved` are REQUIRED there, so any missing where it is read is
/// drift.
fn omp_approval(
    acting: AgentId,
    source: &str,
    record: &str,
    entry: &serde_json::Map<String, Value>,
) -> Option<AgentEvent> {
    let (data, call) = required(source, record, "toolCallId", |k| {
        let data = entry.get("data")?.as_object()?;
        Some((data, data.get(k)?.as_str()?))
    })?;
    let tool = || required(source, record, "toolName", |k| data.get(k)?.as_str()).unwrap_or("");
    if record == TOOL_APPROVAL_REQUESTED {
        return Some(AgentEvent::user_action_request(
            acting,
            Some(omp_approval_reason(data, tool())),
            RequestKeys {
                tool_use_id: Some(call.to_owned()),
                // Unique in its session, as `entry_copy` cites, so in its call.
                request_id: non_empty(entry, "id").map(str::to_owned),
                parent_tool_use_id: non_empty(data, "parentToolCallId").map(str::to_owned),
                ..RequestKeys::default()
            },
        ));
    }
    let end = || AgentEvent::ToolUseEnd {
        agent_id: acting,
        tool_use_id: Some(call.to_owned()),
    };
    Some(
        match required(source, record, "approved", |k| data.get(k)?.as_bool()) {
            // The resume. copilot's approve-emits-nothing shape doesn't fit omp:
            // the call's block precedes the request, so only this can lift the
            // wait.
            Some(true) => {
                // An ask's form opens only once approved, so the wait its block
                // raised lasts until its toolResult; this resume would lift it.
                if tool() == TOOL_ASK {
                    return None;
                }
                AgentEvent::UserActionResolved {
                    agent_id: acting,
                    by: Resolution::Approved(call.to_owned()),
                }
            }
            // A denial lifts the wait now; the isError toolResult that follows
            // ends nothing more.
            Some(false) => end(),
            // Still an outcome, so the wait lifts.
            None => end(),
        },
    )
}

/// The [`AgentEvent::UserActionRequest`] reason for an approval request: its
/// `reason` when it says anything (a plain bash gate records none), else the
/// tool name, else the literal gate.
fn omp_approval_reason(data: &serde_json::Map<String, Value>, tool: &str) -> String {
    match non_empty(data, "reason") {
        Some(r) => ellipsize(r, MAX_DECODED_FIELD_CHARS),
        None if !tool.is_empty() => ellipsize(tool, MAX_DECODED_FIELD_CHARS),
        None => "approval".to_string(),
    }
}

// --- extension-bridge hook payloads (#951) ---------------------------------

/// The bridge extension's lifecycle event names, verbatim from omp's
/// extension API
/// (<https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/extensibility/shared-events.ts#L29-L119>),
/// forwarded by `install/omp_extension.ts`.
const HOOK_SESSION_START: &str = "session_start";
const HOOK_SESSION_SWITCH: &str = "session_switch";
const HOOK_SESSION_BRANCH: &str = "session_branch";
const HOOK_SESSION_SHUTDOWN: &str = "session_shutdown";

/// The hook event types this decoder turns into events, pinned to the dispatch arms by
/// `every_exported_set_is_exactly_its_dispatch_arms` and to the TS
/// extension's registrations by its selftest, through `the_plugin_contract_is_the_committed_file`.
#[cfg(any(test, feature = "harness"))]
#[doc(hidden)]
pub const DECODED_HOOK_EVENTS: &[&str] = &[
    HOOK_SESSION_START,
    HOOK_SESSION_SWITCH,
    HOOK_SESSION_BRANCH,
    HOOK_SESSION_SHUTDOWN,
];

/// Where the bridge extension's payload (`install/omp_extension.ts`) names its
/// event and session. Its session is `sessionId`, which omp always has
/// (`getSessionId(): string`,
/// `packages/coding-agent/src/session/session-manager.ts:3353` at `v19.2.1`);
/// a `sessionFile`, when there is one, keys it instead
/// ([`decode_omp_hook_payload`]).
const ENVELOPE: Envelope = Envelope {
    event_field: "type",
    session_field: SessionField {
        within: None,
        field: "sessionId",
    },
};

/// The file a session persists to, `None` before omp allocates one
/// ([`getSessionFile(): string | undefined`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/session/session-manager.ts#L3418-L3420)).
const SESSION_FILE: &str = "sessionFile";

/// Decode one bridge-extension payload (already routed here by
/// `_pixtuoid_source == "omp"`). An unknown `type` is a stale installed
/// extension's, the drift `verify_schema` reports.
///
/// Identity: `sessionFile` (the ALLOCATED path — omp exposes it before the
/// lazy persist materializes the JSONL, `session-manager.ts:3365-3368`) through
/// the watcher's own `normalize_path_key` fold then [`omp_id_from_path`], so
/// both transports mint ONE AgentId per session, nested task children
/// included. `sessionId` (the bare header UUID, a keyspace no stem can collide
/// with — stems carry the date shape and `_`, `omp/fixtures/tool-run-hermetic`)
/// covers `--no-session` ("Don't save the session": `docs/cli-reference.md:80`
/// at `v19.2.1`), where no transcript will ever exist to coalesce with.
///
/// A switch/branch means this omp process now drives the CURRENT file: the
/// previous one gets its End without waiting for the stale sweep, and the
/// upstream `reason` (`"new" | "resume" | "fork"`,
/// `packages/coding-agent/src/extensibility/shared-events.ts:38`, `:47` at
/// `v19.2.1`) is deliberately dropped — the End+Start pair keys on
/// `previousSessionFile` alone, identically for all three.
///
/// The start/switch/branch arms trail an [`AgentEvent::Identity`]: the router
/// stamps pids onto Identity events only, and the focus stamp must arm from
/// BIRTH to cover a bridge-only (never-persisted) session — the exit watch
/// needs no help, `SessionStart` is already a bind target.
///
/// # Errors
///
/// If the payload names neither `sessionFile` nor `sessionId`.
pub(crate) fn decode_omp_hook_payload(hook: &Hook<'_>) -> Result<Option<Vec<AgentEvent>>> {
    let (obj, ty) = (hook.obj, hook.event);
    let (key, parent_key) = omp_hook_session_key(hook)?;
    let agent_id = AgentId::from_parts(SOURCE_NAME, &key);
    let cwd = || {
        obj.get("cwd")
            .and_then(|c| c.as_str())
            .map(std::path::PathBuf::from)
    };
    let session_start = || AgentEvent::SessionStart {
        agent_id,
        source: SOURCE_NAME.to_string(),
        session_id: key.clone(),
        cwd: cwd().unwrap_or_default(),
        parent_id: parent_key
            .as_deref()
            .map(|p| AgentId::from_parts(SOURCE_NAME, p)),
    };
    let identity = || AgentEvent::identity(agent_id, SOURCE_NAME, key.clone(), cwd());

    Ok(Some(match ty {
        // The trailing `identity()` is the focus-pid carrier (the declaration
        // doc owns the story).
        HOOK_SESSION_START => vec![session_start(), identity()],
        // previous == current is a branch within its own file (`branch(entryId)`
        // moves only the leaf: `docs/session.md:594` at `v19.2.1`) — an End+Start
        // pair there would walk the sprite out for its own branch.
        HOOK_SESSION_SWITCH | HOOK_SESSION_BRANCH => {
            let mut evs = Vec::new();
            if let Some(prev) = non_empty(obj, "previousSessionFile") {
                let prev_key = omp_id_from_path(Path::new(&crate::id::normalize_path_key(prev)));
                if prev_key != key {
                    evs.push(AgentEvent::SessionEnd {
                        agent_id: AgentId::from_parts(SOURCE_NAME, &prev_key),
                        as_child: omp_parent_key_from_path(Path::new(
                            &crate::id::normalize_path_key(prev),
                        ))
                        .is_some(),
                    });
                }
            }
            evs.push(session_start());
            evs.push(identity());
            evs
        }
        HOOK_SESSION_SHUTDOWN => vec![AgentEvent::SessionEnd {
            agent_id,
            as_child: parent_key.is_some(),
        }],
        _ => return Ok(None),
    }))
}

/// The session key (and parent key) for one hook payload: the folded
/// `sessionFile` stem chain, else the bare `sessionId` UUID.
fn omp_hook_session_key(hook: &Hook<'_>) -> Result<(String, Option<String>)> {
    if let Some(file) = non_empty(hook.obj, SESSION_FILE) {
        let folded = crate::id::normalize_path_key(file);
        return Ok((
            omp_id_from_path(Path::new(&folded)),
            omp_parent_key_from_path(Path::new(&folded)),
        ));
    }
    Ok((hook.session()?.to_string(), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fork copies each entry whole, and an 8-hex entry id is unique only in
    /// its own session (`docs/session-operations-export-share-fork-resume.md:396`,
    /// `docs/session.md:118` at `v19.2.1`), so a copy is named by the entry's id
    /// and stamp.
    #[test]
    fn an_entry_names_its_copies_by_id_and_stamp() {
        let line = json!({
            "type": "message",
            "id": "a1b2c3d4",
            "timestamp": "2026-11-03T04:00:02.641Z",
            "message": {
                "role": "assistant",
                "usage": {"input": 5, "output": 1},
                "content": [
                    {"type": "text", "text": "ok"},
                    {"type": "toolCall", "id": "call_0", "name": "read", "arguments": {}},
                ],
            },
        });
        let copies: Vec<_> = decode_omp_line(ROOT, SOURCE_NAME, line.clone())
            .into_iter()
            .filter_map(|e| match e {
                AgentEvent::Usage { copy_id, .. } | AgentEvent::ToolUseStart { copy_id, .. } => {
                    Some(copy_id)
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            copies,
            [
                Some(CopyId::new("a1b2c3d4@2026-11-03T04:00:02.641Z")),
                Some(CopyId::new("a1b2c3d4@2026-11-03T04:00:02.641Z#1")),
            ]
        );
        let mut stampless = line;
        stampless["timestamp"] = json!("");
        assert!(
            decode_omp_line(ROOT, SOURCE_NAME, stampless)
                .iter()
                .all(|e| !matches!(
                    e,
                    AgentEvent::Usage {
                        copy_id: Some(_),
                        ..
                    }
                )),
            "no stamp, no copy id"
        );
    }
    use crate::source::decoder::test_decode;
    use serde_json::json;

    const ROOT: &str = "/home/u/.omp/agent/sessions/-dev-proj/2026-07-09T08-00-00-000Z_0197f0aa-0000-7000-8000-000000000001.jsonl";
    const ROOT_KEY: &str = "2026-07-09T08-00-00-000Z_0197f0aa-0000-7000-8000-000000000001";
    const CHILD: &str = "/home/u/.omp/agent/sessions/-dev-proj/2026-07-09T08-00-00-000Z_0197f0aa-0000-7000-8000-000000000001/Alpha.jsonl";
    const GRANDCHILD: &str = "/home/u/.omp/agent/sessions/-dev-proj/2026-07-09T08-00-00-000Z_0197f0aa-0000-7000-8000-000000000001/Alpha/GoodWolf.jsonl";

    /// Each entry type reaches a real arm. Guarded arms get the payload each
    /// needs to emit; a bare guarded type falls through like any unread type.
    #[test]
    fn each_entry_type_reaches_an_arm() {
        let drive = |ty: &str| {
            let line = match ty {
                CUSTOM => json!({"type": ty, "id": "x", "parentId": null,
                                 "timestamp": "t", "customType": "session_exit"}),
                MESSAGE => json!({"type": ty, "id": "x", "parentId": null, "timestamp": "t",
                                  "message": {"role": "assistant", "timestamp": 1,
                                              "model": "anthropic/claude-opus-4-5"}}),
                THINKING_LEVEL_CHANGE => json!({"type": ty, "id": "x", "parentId": null,
                                                "timestamp": "t", "thinkingLevel": "high"}),
                TITLE | TITLE_CHANGE => json!({"type": ty, "id": "x", "parentId": null,
                                               "timestamp": "t", "title": "Named session"}),
                MODEL_USAGE => json!({"type": ty, "id": "x", "parentId": null,
                                      "timestamp": "t", "usage": {"output": 1}}),
                _ => json!({"type": ty, "version": 3, "id": "x", "timestamp": "t",
                            "cwd": "/home/u/proj"}),
            };
            let mut evs = 0;
            let logs = crate::test_capture::capture_logs(|| {
                evs = decode_omp_line(ROOT, SOURCE_NAME, line).len();
            });
            evs > 0 || logs.contains(crate::source::drift::TARGET)
        };
        for ty in [
            SESSION,
            MESSAGE,
            CUSTOM,
            THINKING_LEVEL_CHANGE,
            TITLE,
            TITLE_CHANGE,
            MODEL_USAGE,
        ] {
            assert!(drive(ty), "{ty} must reach a real arm");
        }
        assert!(!drive("checkpoint"), "an unread entry type reaches neither");
    }

    /// A side call's spend reads as a turn's, named by its own entry, so a
    /// re-read of it counts once.
    #[test]
    fn a_side_calls_usage_reads_its_fresh_spend_under_its_entry() {
        let line = json!({"type": MODEL_USAGE, "id": "c8cd345b", "parentId": "1675707c",
                          "timestamp": "2026-11-11T15:38:10.475Z", "purpose": "title",
                          "api": "openai-completions", "provider": "aimock", "model": "gpt-4.1",
                          "usage": {"input": 3716, "output": 32, "cacheRead": 7,
                                    "cacheWrite": 5, "totalTokens": 3760},
                          "stopReason": "stop"});
        assert_eq!(
            decode_omp_line(ROOT, SOURCE_NAME, line),
            [AgentEvent::Usage {
                agent_id: root(),
                fresh_tokens: 3716 + 5 + 32,
                reading_id: Some("c8cd345b".to_owned()),
                copy_id: Some(CopyId::new("c8cd345b@2026-11-11T15:38:10.475Z")),
            }]
        );
    }

    /// The length gate is EXCLUSIVE: `<19-char ts>_` is the longest stem that still
    /// carries no uuid. A subagent task id can never reach the date shape, so the
    /// `_` separator is what makes a stem a root. The `T` check stays
    /// case-insensitive for the lowercased Windows key.
    #[test]
    fn a_root_stem_needs_both_the_date_shape_and_the_uuid_separator() {
        assert!(!looks_like_session_stem("2026-07-16T12-00-05_"));
        assert!(looks_like_session_stem("2026-07-16T12-00-05_abc"));
        assert!(!looks_like_session_stem("2026-07-16T12-00-05-999999"));
        assert!(looks_like_session_stem("2026-07-16t12-00-05_abc"));
    }

    fn root() -> AgentId {
        AgentId::from_parts(SOURCE_NAME, ROOT_KEY)
    }
    fn decode_at(path: &str, line: &str) -> Vec<AgentEvent> {
        decode_omp_line(path, SOURCE_NAME, serde_json::from_str(line).unwrap())
    }
    fn decode(line: &str) -> Vec<AgentEvent> {
        decode_at(ROOT, line)
    }

    /// Tool results persist verbatim in the transcript, so `session_exit` quoted
    /// in one is content.
    #[test]
    fn an_end_marker_in_a_tool_result_ends_nothing() {
        let line = r#"{"type":"message","message":{"role":"toolResult","toolCallId":"t1","content":[{"type":"text","text":"grep hit: \"customType\":\"session_exit\""}]}}"#;
        let ends = decode(line)
            .into_iter()
            .any(|e| matches!(e, AgentEvent::SessionEnd { .. }));
        assert!(!ends);
    }

    #[test]
    fn id_from_path_is_the_stem_for_a_root_and_the_chain_for_subagents() {
        assert_eq!(omp_id_from_path(Path::new(ROOT)), ROOT_KEY);
        assert_eq!(
            omp_id_from_path(Path::new(CHILD)),
            format!("{ROOT_KEY}/Alpha")
        );
        assert_eq!(
            omp_id_from_path(Path::new(GRANDCHILD)),
            format!("{ROOT_KEY}/Alpha/GoodWolf")
        );
    }

    #[test]
    fn parent_key_links_each_level_to_the_one_above() {
        assert_eq!(omp_parent_key_from_path(Path::new(ROOT)), None);
        assert_eq!(
            omp_parent_key_from_path(Path::new(CHILD)).as_deref(),
            Some(ROOT_KEY)
        );
        assert_eq!(
            omp_parent_key_from_path(Path::new(GRANDCHILD)),
            Some(format!("{ROOT_KEY}/Alpha"))
        );
    }

    #[test]
    fn only_a_session_header_after_the_title_slot_opens_a_transcript() {
        let slot = r#"{"type":"title","v":1,"title":"","updatedAt":"2026-11-15T15:03:28.516Z","pad":"  "}"#;
        let header = r#"{"type":"session","version":3,"id":"01a1dfbc-1804-7305-8a93-79095dc0a8e3","cwd":"/p"}"#;
        let journal = r#"{"type":"call","agent":"Main","tool":"bash","start":1,"label":"cat NOTE.txt","end":2}"#;
        let rows: &[(String, HeadVerdict)] = &[
            (format!("{slot}\n{header}\n"), HeadVerdict::Admits),
            (format!("{header}\n"), HeadVerdict::Admits),
            (format!("not json\n{header}\n"), HeadVerdict::Admits),
            (format!("{journal}\n"), HeadVerdict::Refuses),
            (format!("{slot}\n{journal}\n"), HeadVerdict::Refuses),
            (
                r#"{"type":"session","id":7}"#.to_owned() + "\n",
                HeadVerdict::Refuses,
            ),
            ("not json\n".to_owned(), HeadVerdict::Undecided),
            (format!("{slot}\n"), HeadVerdict::Undecided),
            (format!("{slot}\n{header}"), HeadVerdict::Undecided),
            (String::new(), HeadVerdict::Undecided),
        ];
        for (head, want) in rows {
            assert_eq!(omp_head(head.as_bytes()), *want, "{head:?}");
        }
    }

    #[test]
    fn same_task_id_under_two_sessions_keys_distinctly() {
        let other = "/home/u/.omp/agent/sessions/-dev-proj/2026-07-09T09-00-00-000Z_0197f0bb-0000-7000-8000-000000000002/Alpha.jsonl";
        assert_ne!(
            omp_id_from_path(Path::new(CHILD)),
            omp_id_from_path(Path::new(other))
        );
    }

    #[test]
    fn stem_chain_survives_the_windows_case_fold() {
        let folded = "c:/users/u/.omp/agent/sessions/-dev-proj/2026-07-09t08-00-00-000z_0197f0aa-0000-7000-8000-000000000001/alpha.jsonl";
        assert_eq!(
            omp_id_from_path(Path::new(folded)),
            "2026-07-09t08-00-00-000z_0197f0aa-0000-7000-8000-000000000001/alpha",
            "a lowercased timestamp must still read as a session stem"
        );
        assert_eq!(
            omp_parent_key_from_path(Path::new(folded)).as_deref(),
            Some("2026-07-09t08-00-00-000z_0197f0aa-0000-7000-8000-000000000001"),
            "the parent link must survive the fold"
        );
    }

    #[test]
    fn date_shaped_dirs_above_the_sessions_root_do_not_misclassify() {
        let p = format!(
            "/home/u/backups/2026-01-01T00-00-00-000Z_snap/agent/sessions/-dev-proj/{stem}.jsonl",
            stem = ROOT_KEY
        );
        assert_eq!(omp_id_from_path(Path::new(&p)), ROOT_KEY);
        assert_eq!(omp_parent_key_from_path(Path::new(&p)), None);
    }

    /// omp subagents run IN-PROCESS and inherit the parent's `cwd`, so the
    /// default cwd-basename deriver renders a fan-out as N identical labels.
    #[test]
    fn subagent_labels_come_from_the_task_name_not_the_shared_cwd() {
        let cwd = Path::new("/home/u/proj");
        let child = format!("/home/u/.omp/agent/sessions/-dev-proj/{ROOT_KEY}/OmpWireFormat.jsonl");
        assert_eq!(
            omp_derive_label(Path::new(&child), SOURCE_NAME, cwd),
            "om·OmpWireFormat",
            "a subagent is named by the task it was dispatched under"
        );
        // Siblings sharing that cwd must NOT collapse onto one label.
        let sibling =
            format!("/home/u/.omp/agent/sessions/-dev-proj/{ROOT_KEY}/OmpConfigDirs.jsonl");
        assert_ne!(
            omp_derive_label(Path::new(&sibling), SOURCE_NAME, cwd),
            omp_derive_label(Path::new(&child), SOURCE_NAME, cwd)
        );
        // A ROOT's own stem is a timestamp+uuid, so the cwd stays the better name.
        assert_eq!(
            omp_derive_label(Path::new(ROOT), SOURCE_NAME, cwd),
            "om·proj"
        );
        // The stem is MODEL-authored, so it rides the same cap as every other
        // content-derived label.
        let long = "N".repeat(MAX_DECODED_FIELD_CHARS * 4);
        let capped = omp_derive_label(
            Path::new(&format!(
                "/home/u/.omp/agent/sessions/-dev-proj/{ROOT_KEY}/{long}.jsonl"
            )),
            SOURCE_NAME,
            cwd,
        );
        assert_eq!(
            capped.chars().count(),
            "om·".chars().count() + MAX_DECODED_FIELD_CHARS + 1
        );
        assert!(capped.ends_with('…'));
    }

    /// Byte-real (omp 17.2.9): the line-1 slot and the appended rename carry
    /// the same `title` field, and concurrent sessions in ONE repo are the case
    /// that makes this matter — they all share a cwd basename.
    #[test]
    fn a_non_empty_session_title_renames_the_slot_and_an_empty_one_never_does() {
        let slot = r#"{"type":"title","v":1,"title":"Raise PR for working branch","source":"auto","updatedAt":"t","pad":"   "}"#;
        match &decode(slot)[..] {
            [AgentEvent::Rename { agent_id, label }] => {
                assert_eq!(*agent_id, root());
                assert_eq!(label, "om·Raise PR for working branch");
            }
            other => panic!("expected one Rename, got {other:?}"),
        }
        let changed = r#"{"type":"title_change","id":"x","parentId":"p","timestamp":"t","title":"Implement auto-refresh","source":"auto","previousTitle":"Auto-detect changes","trigger":"auto"}"#;
        match &decode(changed)[..] {
            [AgentEvent::Rename { label, .. }] => assert_eq!(label, "om·Implement auto-refresh"),
            other => panic!("expected one Rename, got {other:?}"),
        }
        // The slot exists from birth and omp leaves SUBAGENT titles empty
        // forever — renaming to a blank would wipe the deriver's label.
        for blank in [
            r#"{"type":"title","v":1,"title":"","source":null,"updatedAt":"t","pad":"   "}"#,
            r#"{"type":"title","v":1,"source":"auto","updatedAt":"t","pad":"   "}"#,
            r#"{"type":"title_change","id":"x","parentId":null,"timestamp":"t","title":null}"#,
        ] {
            assert!(decode(blank).is_empty(), "expected no events for {blank}");
        }
        // Auto-generated from model output, so it rides the label cap.
        let long = "T".repeat(MAX_DECODED_FIELD_CHARS * 3);
        let line =
            format!(r#"{{"type":"title_change","id":"x","timestamp":"t","title":"{long}"}}"#);
        match &decode(&line)[..] {
            [AgentEvent::Rename { label, .. }] => {
                assert_eq!(
                    label.chars().count(),
                    "om·".chars().count() + MAX_DECODED_FIELD_CHARS + 1
                );
                assert!(label.ends_with('…'));
            }
            other => panic!("expected one Rename, got {other:?}"),
        }
    }

    /// The first-sight carrier of the same title. Most root transcripts are
    /// already past `MAX_PENDING_BYTES` when first seen, and that path decodes
    /// NOTHING — so without this the decoder's `title` arm never runs for the
    /// common case and the root keeps the shared cwd basename.
    #[test]
    fn head_title_names_a_root_at_first_sight_but_never_on_an_empty_slot() {
        let head = |s: &str| omp_head_title(&serde_json::from_str(s).unwrap());
        assert_eq!(
            head(r#"{"type":"title","v":1,"title":"Raise PR for working branch","pad":"   "}"#),
            Some("om·Raise PR for working branch".to_string())
        );
        // Empty/missing slot, and the OTHER entry types that carry a `title`
        // key: only the line-1 slot is the head carrier, and a subagent's slot
        // stays empty forever — either would clobber a better label.
        for none in [
            r#"{"type":"title","v":1,"title":"","pad":"   "}"#,
            r#"{"type":"title","v":1,"pad":"   "}"#,
            r#"{"type":"title_change","id":"x","title":"Implement auto-refresh"}"#,
            r#"{"type":"session","version":3,"cwd":"/home/u/proj"}"#,
            r#"["not an object"]"#,
        ] {
            assert_eq!(head(none), None, "expected no head title for {none}");
        }
        // Model-authored, so it rides the same cap as every decoded field.
        let long = "T".repeat(MAX_DECODED_FIELD_CHARS * 3);
        let capped = head(&format!(r#"{{"type":"title","v":1,"title":"{long}"}}"#)).unwrap();
        assert_eq!(
            capped.chars().count(),
            "om·".chars().count() + MAX_DECODED_FIELD_CHARS + 1
        );
        assert!(capped.ends_with('…'));
    }

    #[test]
    fn both_title_readers_use_the_title_field() {
        fn title_entry(kind: &str, field: &str) -> Value {
            let mut obj = serde_json::Map::new();
            obj.insert("type".to_string(), Value::String(kind.to_string()));
            obj.insert(
                field.to_string(),
                Value::String("Name this session".to_string()),
            );
            Value::Object(obj)
        }

        let field = TITLE_FIELD;
        assert_eq!(
            omp_head_title(&title_entry(TITLE, field)).as_deref(),
            Some("om·Name this session")
        );
        assert!(matches!(
            decode_omp_line(ROOT, SOURCE_NAME, title_entry(TITLE_CHANGE, field))
                .as_slice(),
            [AgentEvent::Rename { label, .. }] if label == "om·Name this session"
        ));

        let renamed = "renamedTitle";
        assert!(omp_head_title(&title_entry(TITLE, renamed)).is_none());
        assert!(decode_omp_line(ROOT, SOURCE_NAME, title_entry(TITLE_CHANGE, renamed)).is_empty());
    }

    #[test]
    fn subagent_header_registers_child_parented_to_the_root() {
        let line = r#"{"type":"session","version":3,"id":"0197f0cc-0000-7000-8000-000000000003","timestamp":"2026-07-09T08:01:00.000Z","cwd":"/home/u/proj"}"#;
        match &decode_at(CHILD, line)[..] {
            [
                AgentEvent::SessionStart {
                    agent_id,
                    parent_id,
                    ..
                },
            ] => {
                assert_eq!(
                    *agent_id,
                    AgentId::from_parts(SOURCE_NAME, &format!("{ROOT_KEY}/Alpha"))
                );
                assert_eq!(*parent_id, Some(root()));
            }
            other => panic!("expected one parented SessionStart, got {other:?}"),
        }
    }

    /// Every message-level name reaches a real arm. Each is an equality guard
    /// whose miss is SILENT — a renamed role decodes the turn to nothing, a
    /// renamed block type finds no tool calls, a renamed `ask` strands the RequiresAction
    /// gate.
    #[test]
    fn each_message_level_name_reaches_an_arm() {
        let turn = |role: &str, block: &str, tool: &str| {
            decode_omp_line(
                ROOT,
                SOURCE_NAME,
                json!({"type": "message", "id": "m1", "parentId": null, "timestamp": "t",
                       "message": {"role": role, "timestamp": 1,
                                   "content": [{"type": block, "id": "t1", "name": tool}]}}),
            )
            .len()
        };
        let good = turn(ROLE_ASSISTANT, BLOCK_TOOL_CALL, TOOL_ASK);
        assert!(good > 0, "the message vocabulary decodes a turn");
        for (role, block, tool, what) in [
            ("pxd", BLOCK_TOOL_CALL, TOOL_ASK, "role"),
            (ROLE_ASSISTANT, "pxd", TOOL_ASK, "block type"),
        ] {
            assert!(
                turn(role, block, tool) < good,
                "a renamed {what} must decode to less, not the same",
            );
        }

        // The ask arm's OWN probe: an ask-named call must gate a UserActionRequest, and a
        // renamed ask must not — start-only, never the gate.
        let waits = |tool: &str| {
            decode_omp_line(
                ROOT,
                SOURCE_NAME,
                json!({"type": "message", "id": "m2", "parentId": null, "timestamp": "t",
                       "message": {"role": ROLE_ASSISTANT, "timestamp": 1,
                                   "content": [{"type": BLOCK_TOOL_CALL, "id": "t2",
                                                "name": tool}]}}),
            )
            .iter()
            .any(|e| matches!(e, AgentEvent::UserActionRequest { .. }))
        };
        assert!(waits(TOOL_ASK), "an ask call must gate a UserActionRequest");
        assert!(
            !waits("pxd_renamed_ask"),
            "a renamed ask must not gate a UserActionRequest"
        );
    }

    #[test]
    fn session_exit_in_a_subagent_file_ends_the_child_as_child() {
        let line = r#"{"type":"custom","id":"a1b2c3d4","parentId":null,"timestamp":"t","customType":"session_exit","data":{"reason":"task complete","kind":"normal","recordedAt":"t"}}"#;
        match &decode_at(CHILD, line)[..] {
            [AgentEvent::SessionEnd { agent_id, as_child }] => {
                assert_eq!(
                    *agent_id,
                    AgentId::from_parts(SOURCE_NAME, &format!("{ROOT_KEY}/Alpha"))
                );
                assert!(*as_child);
            }
            other => panic!("expected child SessionEnd, got {other:?}"),
        }
    }

    #[test]
    fn assistant_usage_becomes_a_fresh_token_observation() {
        let line = r#"{"type":"message","id":"m1","parentId":null,"timestamp":"t","message":{"role":"assistant","content":[],"usage":{"input":122,"output":1491,"cacheRead":1000,"cacheWrite":1000,"totalTokens":3613},"timestamp":1720512000000}}"#;
        let evs = decode(line);
        assert!(
            evs.iter().any(|e| matches!(
                e,
                AgentEvent::Usage {
                    fresh_tokens: 2613,
                    ..
                }
            )),
            "expected fresh=2613 (cacheRead excluded), got {evs:?}"
        );
        let line = r#"{"type":"message","id":"m2","parentId":null,"timestamp":"t","message":{"role":"assistant","content":[],"usage":{"input":0,"output":0,"cacheRead":500,"cacheWrite":0,"totalTokens":500},"timestamp":1720512000000}}"#;
        assert!(
            !decode(line)
                .iter()
                .any(|e| matches!(e, AgentEvent::Usage { .. })),
            "cache-read-only reading must be silent"
        );
    }

    /// omp resolves each call's intent onto the persisted `toolCall` block, and
    /// its `edit`/`todo` tools carry NO path-like argument, so they would
    /// render as a bare verb without it as the last-resort target.
    #[test]
    fn intent_is_the_last_resort_target_and_never_outranks_a_concrete_one() {
        let display_of = |args: Value, intent: Option<&str>| {
            let mut call =
                json!({"type": "toolCall", "id": "t1", "name": "edit", "arguments": args});
            if let Some(intent) = intent {
                call["intent"] = json!(intent);
            }
            let line = json!({"type": "message", "id": "m1", "parentId": null, "timestamp": "t",
                              "message": {"role": "assistant", "content": [call], "timestamp": 1}});
            match &decode(&line.to_string())[..] {
                [
                    AgentEvent::ToolUseStart {
                        detail: Some(ToolDetail::Generic { display }),
                        ..
                    },
                ] => display.clone(),
                other => panic!("expected one ToolUseStart, got {other:?}"),
            }
        };
        let intent = Some("Adding the palette color");
        assert_eq!(
            display_of(json!({"input": "…"}), intent),
            "edit: Adding the palette color",
            "a keyless tool falls back to its intent"
        );
        assert_eq!(
            display_of(json!({"path": "src/burn.rs"}), intent),
            "edit: src/burn.rs",
            "a CONCRETE target outranks the paraphrase"
        );
        assert_eq!(
            display_of(json!({"input": "…"}), None),
            "edit",
            "no target and no intent stays a bare verb"
        );
        assert_eq!(
            display_of(json!({"i": "Adding the palette color", "input": "…"}), None),
            "edit",
            "an `i` omp resolved to no intent (one its tool's schema owns) is none"
        );
        // The intent rides the same target cap as every other key, so a
        // model that writes an essay can't blow out the sprite's detail line.
        let long = "T".repeat(200);
        let capped = display_of(json!({}), Some(&long));
        let target = capped.strip_prefix("edit: ").expect("has a target suffix");
        assert_eq!(
            target.chars().count(),
            crate::source::decoder::MAX_TOOL_TARGET_CHARS + 1
        );
        assert!(target.ends_with('…'));
    }

    #[test]
    fn assistant_message_surfaces_model_info() {
        let line = r#"{"type":"message","id":"m1","parentId":null,"timestamp":"t","message":{"role":"assistant","provider":"kimi-code","model":"kimi-for-coding","content":[{"type":"toolCall","id":"t1","name":"bash","arguments":{"command":"ls"}}],"timestamp":1}}"#;
        match &decode(line)[..] {
            [
                AgentEvent::ModelInfo {
                    agent_id,
                    model: Some(model),
                    effort: None,
                },
                AgentEvent::ToolUseStart { .. },
            ] => {
                assert_eq!(*agent_id, root());
                assert_eq!(model.as_str(), "kimi-for-coding");
            }
            other => panic!("expected ModelInfo then ToolUseStart, got {other:?}"),
        }
        let text_only = r#"{"type":"message","id":"m2","parentId":null,"timestamp":"t","message":{"role":"assistant","provider":"anthropic","model":"claude-fable-5","content":[{"type":"text","text":"done"}],"timestamp":2}}"#;
        match &decode(text_only)[..] {
            [AgentEvent::ModelInfo { model: Some(m), .. }] => {
                assert_eq!(m.as_str(), "claude-fable-5");
            }
            other => panic!("expected one ModelInfo, got {other:?}"),
        }
        let empty = r#"{"type":"message","id":"m3","timestamp":"t","message":{"role":"assistant","model":"","content":[],"timestamp":3}}"#;
        assert!(decode(empty).is_empty());
    }

    /// Byte-real shape, anchored by the recorded `omp/fixtures/tool-run-hermetic`:
    /// `configured` is the user's PIN and is `null` whenever the pin is "auto",
    /// while `thinkingLevel` is what the turn actually ran at — only the latter
    /// is an effort observation.
    #[test]
    fn thinking_level_change_is_an_effort_observation_that_spares_the_model() {
        let line = r#"{"type":"thinking_level_change","id":"3576fccd","parentId":"db62fa97","timestamp":"2026-06-23T12:22:24.469Z","thinkingLevel":"xhigh","configured":null}"#;
        match &decode(line)[..] {
            [
                AgentEvent::ModelInfo {
                    agent_id,
                    model: None,
                    effort: Some(effort),
                },
            ] => {
                assert_eq!(*agent_id, root());
                assert_eq!(effort.as_str(), "xhigh");
            }
            other => panic!("expected one model-free ModelInfo, got {other:?}"),
        }
        // A pin the user set to a DIFFERENT level must not leak in — the
        // running level wins.
        let pinned = r#"{"type":"thinking_level_change","id":"a","parentId":null,"timestamp":"t","thinkingLevel":"max","configured":"xhigh"}"#;
        match &decode(pinned)[..] {
            [
                AgentEvent::ModelInfo {
                    effort: Some(e), ..
                },
            ] => assert_eq!(e.as_str(), "max"),
            other => panic!("expected the RUNNING level, got {other:?}"),
        }
        // Absent/blank stays silent rather than stamping an empty effort, which
        // would blank an already-observed one for a whole TTL.
        for quiet in [
            r#"{"type":"thinking_level_change","id":"a","parentId":null,"timestamp":"t","configured":"max"}"#,
            r#"{"type":"thinking_level_change","id":"a","parentId":null,"timestamp":"t","thinkingLevel":""}"#,
            r#"{"type":"thinking_level_change","id":"a","parentId":null,"timestamp":"t","thinkingLevel":3}"#,
        ] {
            assert!(decode(quiet).is_empty(), "expected no events for {quiet}");
        }
    }

    #[test]
    fn task_dispatch_is_delegating() {
        let line = r#"{"type":"message","id":"m3","parentId":null,"timestamp":"t","message":{"role":"assistant","content":[{"type":"toolCall","id":"t3","name":"task","arguments":{"task":"fix the flaky test","id":"Alpha"}}],"timestamp":1}}"#;
        match &decode(line)[..] {
            [
                AgentEvent::ToolUseStart {
                    detail: Some(d), ..
                },
            ] => assert!(d.is_task(), "task tool must be Delegating, got {d:?}"),
            other => panic!("expected Delegating ToolUseStart, got {other:?}"),
        }
    }

    #[test]
    fn spoofed_subagent_type_arg_does_not_make_a_task() {
        let line = r#"{"type":"message","id":"m4","parentId":null,"timestamp":"t","message":{"role":"assistant","content":[{"type":"toolCall","id":"t4","name":"read","arguments":{"path":"x.rs","subagent_type":null}}],"timestamp":1}}"#;
        match &decode(line)[..] {
            [
                AgentEvent::ToolUseStart {
                    detail: Some(d), ..
                },
            ] => assert!(
                !d.is_task(),
                "a spoofed subagent_type arg must stay Generic, got {d:?}"
            ),
            other => panic!("expected Generic ToolUseStart, got {other:?}"),
        }
    }

    #[test]
    fn ask_call_starts_activity_then_waits_on_its_intent() {
        let line = r#"{"type":"message","id":"m7","parentId":null,"timestamp":"t","message":{"role":"assistant","content":[{"type":"toolCall","id":"tool_ASK1","name":"ask","arguments":{"i":"Resolving packages/ui collision.","html":"<form><p>packages/ui already exists.</p><label><input type=\"radio\" name=\"ui\" value=\"replace\" checked> Replace</label><label><input type=\"radio\" name=\"ui\" value=\"merge\"> Merge</label></form>"},"intent":"Resolving packages/ui collision"}],"timestamp":1}}"#;
        match &decode(line)[..] {
            [
                AgentEvent::ToolUseStart {
                    agent_id,
                    tool_use_id,
                    ..
                },
                AgentEvent::UserActionRequest {
                    agent_id: wid,
                    reason,
                    tool_use_id: asked,
                    ..
                },
            ] => {
                assert_eq!(*agent_id, root());
                assert_eq!(*wid, root());
                assert_eq!(tool_use_id.as_deref(), Some("tool_ASK1"));
                assert_eq!(asked, tool_use_id, "the question names its own call");
                assert_eq!(
                    reason.as_deref(),
                    Some("Resolving packages/ui collision"),
                    "omp's resolved intent, not the raw `i`"
                );
            }
            other => panic!("expected ToolUseStart then UserActionRequest, got {other:?}"),
        }
        // No intent omp resolved, or a blank one.
        for (arguments, intent) in [
            (json!(null), None),
            (json!({"i": "Asking"}), None),
            (json!({"html": "<form/>"}), Some(json!(""))),
            (json!({"html": "<form/>"}), Some(json!("  "))),
        ] {
            let mut call = json!({"type": "toolCall", "id": "tool_ASK3", "name": "ask"});
            if !arguments.is_null() {
                call["arguments"] = arguments.clone();
            }
            if let Some(intent) = &intent {
                call["intent"] = intent.clone();
            }
            let line = json!({"type": "message", "id": "m9", "parentId": null, "timestamp": "t",
                              "message": {"role": "assistant", "content": [call], "timestamp": 1}});
            match &decode(&line.to_string())[..] {
                [_, AgentEvent::UserActionRequest { reason, .. }] => {
                    assert_eq!(reason.as_deref(), Some("ask"), "{arguments} {intent:?}")
                }
                other => panic!("expected Start+UserActionRequest, got {other:?}"),
            }
        }
    }

    #[test]
    fn an_ask_among_parallel_calls_names_its_own() {
        let line = r#"{"type":"message","id":"mB","parentId":null,"timestamp":"t","message":{"role":"assistant","content":[{"type":"toolCall","id":"tool_ASK5","name":"ask","arguments":{},"intent":"Confirming scope"},{"type":"toolCall","id":"t7","name":"bash","arguments":{"command":"cargo check"}}],"timestamp":1}}"#;
        match &decode(line)[..] {
            [
                AgentEvent::ToolUseStart {
                    tool_use_id: ask, ..
                },
                AgentEvent::UserActionRequest {
                    tool_use_id: asked, ..
                },
                AgentEvent::ToolUseStart {
                    tool_use_id: bash, ..
                },
            ] => {
                assert_eq!(ask.as_deref(), Some("tool_ASK5"));
                assert_eq!(asked, ask);
                assert_eq!(bash.as_deref(), Some("t7"));
            }
            other => panic!(
                "expected the ask's Start+UserActionRequest, then bash's Start, got {other:?}"
            ),
        }
    }

    #[test]
    fn tool_call_without_id_is_dropped_and_without_name_still_starts() {
        let no_id = r#"{"type":"message","id":"m5","parentId":null,"timestamp":"t","message":{"role":"assistant","content":[{"type":"toolCall","name":"bash","arguments":{}}],"timestamp":1}}"#;
        let out = crate::test_capture::capture_logs(|| {
            assert!(decode(no_id).is_empty(), "un-keyable toolCall → no event");
        });
        let fields = [("event", BLOCK_TOOL_CALL), ("field", "id")];
        assert!(
            crate::source::drift::breadcrumbed(
                &out,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &fields
            ),
            "no id breadcrumb: {fields:?}\n{out}"
        );
        let no_name = r#"{"type":"message","id":"m6","parentId":null,"timestamp":"t","message":{"role":"assistant","content":[{"type":"toolCall","id":"t6","arguments":{}}],"timestamp":1}}"#;
        let out = crate::test_capture::capture_logs(|| match &decode(no_name)[..] {
            [
                AgentEvent::ToolUseStart {
                    tool_use_id,
                    detail: Some(d),
                    ..
                },
            ] => {
                assert_eq!(tool_use_id.as_deref(), Some("t6"));
                assert!(!d.is_task());
            }
            other => panic!("expected one ToolUseStart, got {other:?}"),
        });
        let fields = [("event", BLOCK_TOOL_CALL), ("field", "name")];
        assert!(
            crate::source::drift::breadcrumbed(
                &out,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &fields
            ),
            "no name breadcrumb: {fields:?}\n{out}"
        );
    }

    #[test]
    fn toolresult_without_id_drops_with_a_drift_breadcrumb() {
        let no_id = r#"{"type":"message","id":"m7","parentId":null,"timestamp":"t","message":{"role":"toolResult","toolName":"read","content":[],"timestamp":1}}"#;
        let out = crate::test_capture::capture_logs(|| {
            assert!(decode(no_id).is_empty(), "un-keyable toolResult → no event");
        });
        let fields = [("event", ROLE_TOOL_RESULT), ("field", "toolCallId")];
        assert!(
            crate::source::drift::breadcrumbed(
                &out,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &fields
            ),
            "no toolResult breadcrumb: {fields:?}\n{out}"
        );
    }

    #[test]
    fn tool_execution_start_custom_entry_is_deliberately_ignored() {
        let line = r#"{"type":"custom","id":"c1","parentId":null,"timestamp":"t","customType":"tool_execution_start","data":{"toolCallId":"toolu_01AAA","toolName":"read","startedAt":"t"}}"#;
        assert!(decode(line).is_empty());
    }

    /// The `record` line `scenario` recorded whose `data` `picks`: read from
    /// the capture, as a copy would drift on its re-record.
    fn recorded(scenario: &str, record: &str, picks: impl Fn(&Value) -> bool) -> String {
        let root = crate::harness::sources_root();
        let dir = crate::harness::fixtures_dir(&root, SOURCE_NAME).join(scenario);
        let transcript =
            crate::harness::transcript_in(SOURCE_NAME, &dir).expect("one recorded transcript");
        std::fs::read_to_string(&transcript)
            .expect("a recorded transcript")
            .lines()
            .find(|l| {
                let v: Value = serde_json::from_str(l).expect("a recorded line is JSON");
                v["customType"] == record && picks(&v["data"])
            })
            .unwrap_or_else(|| panic!("{scenario} recorded no {record}"))
            .to_owned()
    }

    /// `omp/fixtures/approve-hermetic`'s request.
    fn approval_requested() -> String {
        recorded("approve-hermetic", TOOL_APPROVAL_REQUESTED, |_| true)
    }

    /// `omp/fixtures/approve-hermetic`'s approval.
    fn approval_approved() -> String {
        recorded("approve-hermetic", TOOL_APPROVAL_RESOLVED, |d| {
            d["approved"] == true
        })
    }

    /// `omp/fixtures/permission-hermetic`'s headless denial.
    fn approval_denied() -> String {
        recorded("permission-hermetic", TOOL_APPROVAL_RESOLVED, |d| {
            d["approved"] == false
        })
    }

    /// The string `line`'s record's `data` holds at `key`.
    fn data_str(line: &str, key: &str) -> String {
        let v: Value = serde_json::from_str(line).unwrap();
        v["data"][key].as_str().unwrap().to_owned()
    }

    /// `line` with its record's `data` edited by `edit`.
    fn with_data(line: &str, edit: impl FnOnce(&mut serde_json::Map<String, Value>)) -> String {
        let mut v: Value = serde_json::from_str(line).unwrap();
        edit(v["data"].as_object_mut().unwrap());
        v.to_string()
    }

    #[test]
    fn an_approval_request_waits_on_the_call_it_names() {
        let requested = approval_requested();
        match &decode(&requested)[..] {
            [
                AgentEvent::UserActionRequest {
                    agent_id,
                    reason,
                    tool_use_id,
                    ..
                },
            ] => {
                assert_eq!(*agent_id, root());
                assert_eq!(
                    reason.as_deref(),
                    Some(data_str(&requested, "toolName").as_str()),
                    "no reason: the tool names it"
                );
                assert_eq!(
                    tool_use_id.as_deref(),
                    Some(data_str(&requested, "toolCallId").as_str())
                );
            }
            other => panic!("expected one UserActionRequest, got {other:?}"),
        }
        let reasoned = with_data(&requested, |d| {
            d.insert("reason".into(), json!("outside workspace"));
        });
        match &decode(&reasoned)[..] {
            [AgentEvent::UserActionRequest { reason, .. }] => {
                assert_eq!(reason.as_deref(), Some("outside workspace"))
            }
            other => panic!("expected one UserActionRequest, got {other:?}"),
        }
        let nameless = with_data(&requested, |d| {
            d.remove("toolName");
        });
        let out = crate::test_capture::capture_logs(|| match &decode(&nameless)[..] {
            [AgentEvent::UserActionRequest { reason, .. }] => {
                assert_eq!(reason.as_deref(), Some("approval"))
            }
            other => panic!("expected one UserActionRequest, got {other:?}"),
        });
        assert!(
            crate::source::drift::breadcrumbed(
                &out,
                SOURCE_NAME,
                crate::source::drift::DriftKind::MissingField,
                &[("field", "toolName")]
            ),
            "{out}"
        );
    }

    #[test]
    fn a_request_carries_its_own_id_and_the_call_that_dispatched_its_call() {
        // The request of the call `nested-approve`'s eval cell made.
        let nested = recorded("nested-approve-hermetic", TOOL_APPROVAL_REQUESTED, |d| {
            d["parentToolCallId"].is_string()
        });
        let v: Value = serde_json::from_str(&nested).unwrap();
        match &decode(&nested)[..] {
            [
                AgentEvent::UserActionRequest {
                    request_id,
                    parent_tool_use_id,
                    ..
                },
            ] => {
                assert_eq!(request_id.as_deref(), v["id"].as_str());
                assert_eq!(
                    parent_tool_use_id.as_deref(),
                    v["data"]["parentToolCallId"].as_str()
                );
            }
            other => panic!("expected one UserActionRequest, got {other:?}"),
        }
    }

    #[test]
    fn an_approved_record_resumes_its_call_and_a_denial_ends_it() {
        let (approved, denied) = (approval_approved(), approval_denied());
        assert_eq!(
            decode(&approved),
            [AgentEvent::UserActionResolved {
                agent_id: root(),
                by: Resolution::Approved(data_str(&approved, "toolCallId")),
            }]
        );
        assert_eq!(
            decode(&denied),
            [AgentEvent::ToolUseEnd {
                agent_id: root(),
                tool_use_id: Some(data_str(&denied, "toolCallId")),
            }]
        );
        // Only the resume reads the name, to tell an ask, so only its absence
        // there is drift; an outcome without its verdict still ends the call.
        for (line, field, drift) in [
            (&approved, "toolName", true),
            (&denied, "toolName", false),
            (&approved, "approved", true),
        ] {
            let missing = with_data(line, |d| {
                d.remove(field);
            });
            let mut evs = Vec::new();
            let out = crate::test_capture::capture_logs(|| {
                evs = decode(&missing);
            });
            if drift {
                assert!(
                    crate::source::drift::breadcrumbed(
                        &out,
                        SOURCE_NAME,
                        crate::source::drift::DriftKind::MissingField,
                        &[("field", field)]
                    ),
                    "{field}: {line}\n{out}"
                );
            } else {
                assert!(
                    !out.contains(crate::source::drift::TARGET),
                    "{field}: {line}\n{out}"
                );
            }
            match (field, &evs[..]) {
                ("approved", [AgentEvent::ToolUseEnd { .. }]) | ("toolName", [_]) => {}
                other => panic!("{field}: {line}: {other:?}"),
            }
        }
    }

    #[test]
    fn an_approved_ask_keeps_its_own_wait_and_a_denied_one_ends() {
        let ask = |line: String| {
            with_data(&line, |d| {
                d.insert("toolName".into(), json!(TOOL_ASK));
            })
        };
        assert!(
            decode(&ask(approval_approved())).is_empty(),
            "an approved ask's form still waits on its answer"
        );
        assert!(matches!(
            &decode(&ask(approval_denied()))[..],
            [AgentEvent::ToolUseEnd { .. }]
        ));
    }

    #[test]
    fn an_approval_record_naming_no_call_drops_with_a_drift_breadcrumb() {
        for line in [approval_requested(), approval_approved()] {
            let callless = with_data(&line, |d| {
                d.remove("toolCallId");
            });
            let out = crate::test_capture::capture_logs(|| {
                assert!(decode(&callless).is_empty());
            });
            assert!(
                crate::source::drift::breadcrumbed(
                    &out,
                    SOURCE_NAME,
                    crate::source::drift::DriftKind::MissingField,
                    &[("field", "toolCallId")]
                ),
                "{out}"
            );
        }
    }

    #[test]
    fn non_lifecycle_entries_and_malformed_lines_are_ignored_not_panicked() {
        for line in [
            // Titles decode to a Rename only when NON-empty; the birth-state
            // empty slot is the non-lifecycle case (owned in full by
            // `a_non_empty_session_title_renames_the_slot_and_an_empty_one_never_does`).
            r#"{"type":"title","v":1,"title":"","source":null,"updatedAt":"t","pad":"   "}"#,
            r#"{"type":"model_change","id":"x","parentId":null,"timestamp":"t","model":"anthropic/claude-opus-4-5"}"#,
            r#"{"type":"compaction","id":"x","parentId":null,"timestamp":"t","summary":"…","firstKeptEntryId":"y","tokensBefore":1}"#,
            r#"{"type":"session_init","id":"x","parentId":null,"timestamp":"t","systemPrompt":"…","task":"…","tools":[]}"#,
            r#"{"type":"message","id":"x","parentId":null,"timestamp":"t","message":{"role":"user","content":"hi","timestamp":1}}"#,
            r#"{"type":"message","id":"x","parentId":null,"timestamp":"t","message":{"role":"bashExecution","command":"ls","output":"","exitCode":0,"timestamp":1}}"#,
            r#"{"type":"message","id":"x","parentId":null,"timestamp":"t"}"#,
            r#"{"type":"custom","id":"x","parentId":null,"timestamp":"t","customType":"memory_write","data":{}}"#,
        ] {
            assert!(decode(line).is_empty(), "expected no events for {line}");
        }
        assert!(decode_omp_line(ROOT, SOURCE_NAME, json!("not an object")).is_empty());
        assert!(decode_omp_line(ROOT, SOURCE_NAME, json!(["array"])).is_empty());
    }

    #[test]
    fn no_entry_type_breadcrumbs_however_new() {
        for line in [
            r#"{"type":"quantum_entry","id":"x","parentId":null,"timestamp":"t"}"#,
            r#"{"type":"title","v":1,"title":"","source":null,"updatedAt":"t","pad":"   "}"#,
            r#"{"type":"model_change","id":"x","parentId":null,"timestamp":"t","model":"m"}"#,
            r#"{"type":"compaction","id":"x","parentId":null,"timestamp":"t","summary":"…"}"#,
            r#"{"type":"custom","id":"x","parentId":null,"timestamp":"t","customType":"memory_write","data":{}}"#,
            r#"{"type":"thinking_level_change","id":"x","parentId":null,"timestamp":"t"}"#,
            r#"{"type":"credential_pin","id":"x","parentId":null,"timestamp":"t","provider":"anthropic","hash":"h"}"#,
            r#"{"type":"reset_boundary","id":"x","parentId":null,"timestamp":"t"}"#,
        ] {
            let quiet = crate::test_capture::capture_logs(|| {
                assert!(decode(line).is_empty());
            });
            assert!(
                !quiet.contains(crate::source::drift::TARGET),
                "an entry we read nothing from must stay out of the drift log:\n{quiet}"
            );
        }
    }

    #[test]
    fn session_header_without_cwd_registers_with_empty_cwd() {
        let line = r#"{"type":"session","version":3,"id":"0197","timestamp":"t"}"#;
        match &decode(line)[..] {
            [AgentEvent::SessionStart { cwd, .. }] => {
                assert_eq!(cwd, Path::new(""), "missing cwd → empty path fallback");
            }
            other => panic!("expected one SessionStart, got {other:?}"),
        }
    }

    /// `PI_CONFIG_DIR` is user-controlled, so the invariant is that NO value escapes
    /// home. Its TEETH are Windows-CI-only, and deliberately so: the drive-letter
    /// escape exists only there (`C:\\srv` parses as Prefix+RootDir and replaces the
    /// base), while on Unix that string is one ordinary component that never could —
    /// so a green macOS run does NOT prove this (the `windows-test` class).
    #[test]
    fn node_join_never_lets_a_rooted_segment_escape_the_base() {
        let base = Path::new("/home/u");
        for hostile in [
            "/srv/omp",
            r"C:\srv\omp",
            r"C:srv",
            r"\srv",
            r"\\?\C:\srv",
            "plain",
        ] {
            let got = node_join(base, hostile);
            assert!(
                got.starts_with(base),
                "{hostile:?} escaped the base: {got:?}"
            );
        }
    }

    /// Every arm injected, so the XDG and Windows-reserved-name branches run on
    /// any host.
    #[test]
    fn omp_sessions_dir_mirrors_every_axis_of_the_upstream_resolver() {
        let base = |f: &dyn Fn(&mut OmpEnv)| {
            let mut e = OmpEnv {
                home: Some("/home/u".into()),
                config_dir_name: None,
                omp_profile: None,
                pi_profile: None,
                pi_profile_live: None,
                agent_dir: None,
                xdg_data_home: None,
            };
            f(&mut e);
            // `from_process` reads both from the same var; they diverge only
            // after the `.env` overlay, which these axis cases don't exercise.
            if e.pi_profile_live.is_none() {
                e.pi_profile_live.clone_from(&e.pi_profile);
            }
            e
        };
        let never = |_: &Path| false;
        let sessions = |e: &OmpEnv| resolve_omp_sessions_dir(e, true, &never).expect("a home");

        assert_eq!(
            sessions(&base(&|_| {})),
            PathBuf::from("/home/u/.omp/agent/sessions")
        );

        // PI_CONFIG_DIR is a NAME under home...
        assert_eq!(
            sessions(&base(&|e| e.config_dir_name = Some(".myomp".into()))),
            PathBuf::from("/home/u/.myomp/agent/sessions")
        );
        // ...and an ABSOLUTE value does NOT escape home, because upstream joins
        // it Node-style (`node_join`). Rust's own `Path::join` would return
        // `/srv/omp/...`.
        assert_eq!(
            sessions(&base(&|e| e.config_dir_name = Some("/srv/omp".into()))),
            PathBuf::from("/home/u/srv/omp/agent/sessions"),
            "an absolute PI_CONFIG_DIR must stay bound under home"
        );

        // Profiles.
        assert_eq!(
            sessions(&base(&|e| e.omp_profile = Some("work".into()))),
            PathBuf::from("/home/u/.omp/profiles/work/agent/sessions")
        );
        assert_eq!(
            sessions(&base(&|e| e.pi_profile = Some("work".into()))),
            PathBuf::from("/home/u/.omp/profiles/work/agent/sessions"),
            "PI_PROFILE is the legacy fallback when OMP_PROFILE is ABSENT"
        );
        assert_eq!(
            sessions(&base(&|e| {
                e.omp_profile = Some(String::new());
                e.pi_profile = Some("work".into());
            })),
            PathBuf::from("/home/u/.omp/agent/sessions"),
            "an EMPTY OMP_PROFILE explicitly selects default — it does not fall through"
        );
        for bad in ["CON", "com1.txt", "Work", "..", "trailing.", "-lead"] {
            assert_eq!(
                sessions(&base(&|e| e.omp_profile = Some(bad.into()))),
                PathBuf::from("/home/u/.omp/agent/sessions"),
                "invalid profile {bad:?} degrades to default, it does not build a path"
            );
        }

        // PI_CODING_AGENT_DIR, and the profile-derived drop rule.
        assert_eq!(
            sessions(&base(&|e| e.agent_dir = Some("/custom/agent".into()))),
            PathBuf::from("/custom/agent/sessions")
        );
        assert_eq!(
            sessions(&base(&|e| {
                e.omp_profile = Some("work".into());
                e.agent_dir = Some("/custom/agent".into());
            })),
            PathBuf::from("/home/u/.omp/profiles/work/agent/sessions"),
            "a named profile derives its own agent dir; the override is ignored"
        );
        assert_eq!(
            sessions(&base(&|e| {
                e.omp_profile = Some(String::new());
                e.pi_profile = Some("work".into());
                e.agent_dir = Some("/home/u/.omp/profiles/work/agent".into());
            })),
            PathBuf::from("/home/u/.omp/agent/sessions"),
            "a PI_PROFILE-derived override is DROPPED, not adopted as the default baseline"
        );
    }

    /// Write the bridge to a flattened path and omp never loads it while
    /// verify reads healthy (#951); `omp_agent_dir` owns the mechanism.
    #[test]
    fn the_agent_dir_ignores_xdg_where_the_sessions_dir_flattens() {
        let env = OmpEnv {
            home: Some("/home/u".into()),
            config_dir_name: None,
            omp_profile: None,
            pi_profile: None,
            pi_profile_live: None,
            agent_dir: None,
            xdg_data_home: Some("/xdg".into()),
        };
        assert_eq!(
            resolve_omp_sessions_dir(&env, true, &|p| p == Path::new("/xdg/omp")),
            Some(PathBuf::from("/xdg/omp/sessions")),
            "precondition: this env DOES flatten the sessions dir"
        );
        assert_eq!(
            resolve_omp_agent_dir(&env),
            Some(PathBuf::from("/home/u/.omp/agent"))
        );
        let overridden = OmpEnv {
            agent_dir: Some("/custom/agent".into()),
            ..env.clone()
        };
        assert_eq!(
            resolve_omp_agent_dir(&overridden),
            Some(PathBuf::from("/custom/agent")),
            "PI_CODING_AGENT_DIR moves the extensions root"
        );
        let profiled = OmpEnv {
            omp_profile: Some("work".into()),
            ..env
        };
        assert_eq!(
            resolve_omp_agent_dir(&profiled),
            Some(PathBuf::from("/home/u/.omp/profiles/work/agent")),
            "a named profile derives its own agent dir"
        );
    }

    #[test]
    fn with_no_home_no_omp_dir_resolves() {
        let env = OmpEnv {
            home: None,
            config_dir_name: None,
            omp_profile: None,
            pi_profile: None,
            pi_profile_live: None,
            agent_dir: Some("/custom/agent".into()),
            xdg_data_home: Some("/xdg".into()),
        };
        assert_eq!(resolve_omp_agent_dir(&env), None);
        assert_eq!(resolve_omp_sessions_dir(&env, true, &|_| true), None);
    }

    #[test]
    fn profile_enumeration_derives_each_profiles_sessions_dir() {
        let env = OmpEnv {
            home: Some("/home/u".into()),
            config_dir_name: None,
            omp_profile: None,
            pi_profile: None,
            pi_profile_live: None,
            agent_dir: None,
            xdg_data_home: Some("/xdg".into()),
        };
        let list = |p: &Path| {
            assert_eq!(
                p,
                Path::new("/home/u/.omp/profiles"),
                "enumerates the profiles dir"
            );
            vec!["play".to_string(), "work".to_string()]
        };
        // XDG exists only for `work`, so `work` gets the flattened shape and
        // `play` the standard profile agent shape.
        let exists = |p: &Path| p == Path::new("/xdg/omp/profiles/work");
        assert_eq!(
            omp_profile_sessions_dirs_resolved(&env, true, &exists, &list),
            vec![
                PathBuf::from("/home/u/.omp/profiles/play/agent/sessions"),
                PathBuf::from("/xdg/omp/profiles/work/sessions"),
            ]
        );
    }

    #[test]
    fn profile_enumeration_skips_the_selected_profile_and_survives_no_profiles_dir() {
        let mut env = OmpEnv {
            home: Some("/home/u".into()),
            config_dir_name: None,
            omp_profile: Some("work".into()),
            pi_profile: None,
            pi_profile_live: None,
            agent_dir: None,
            xdg_data_home: None,
        };
        let none = |_: &Path| false;
        // `work` is the PRIMARY root (env-selected); only `other` is extra.
        let list = |_: &Path| vec!["work".to_string(), "other".to_string()];
        assert_eq!(
            omp_profile_sessions_dirs_resolved(&env, false, &none, &list),
            vec![PathBuf::from("/home/u/.omp/profiles/other/agent/sessions")]
        );
        // Names omp's own validator refuses — a stray `default` dir, a case
        // violation — never become roots (the watcher would materialize them).
        let junk = |_: &Path| {
            vec![
                "default".to_string(),
                "Work".to_string(),
                "other".to_string(),
            ]
        };
        assert_eq!(
            omp_profile_sessions_dirs_resolved(&env, false, &none, &junk),
            vec![PathBuf::from("/home/u/.omp/profiles/other/agent/sessions")]
        );
        // No profiles dir at all -> nothing to add.
        let empty = |_: &Path| Vec::new();
        assert_eq!(
            omp_profile_sessions_dirs_resolved(&env, false, &none, &empty),
            Vec::<PathBuf>::new()
        );
        // An unresolvable home enumerates nothing rather than panicking.
        env.home = None;
        assert_eq!(
            omp_profile_sessions_dirs_resolved(&env, false, &none, &list),
            Vec::<PathBuf>::new()
        );
    }

    /// XDG changes the SHAPE, not the prefix: it replaces the base.
    #[test]
    fn omp_xdg_flattens_the_agent_segment_and_only_when_the_dir_exists() {
        let env = |xdg: Option<&str>, profile: Option<&str>, agent: Option<&str>| OmpEnv {
            home: Some("/home/u".into()),
            config_dir_name: None,
            omp_profile: profile.map(str::to_string),
            pi_profile: None,
            pi_profile_live: None,
            agent_dir: agent.map(PathBuf::from),
            xdg_data_home: xdg.map(PathBuf::from),
        };
        let exists = |want: &'static str| move |p: &Path| p == Path::new(want);
        let home_default = Some(PathBuf::from("/home/u/.omp/agent/sessions"));

        assert_eq!(
            resolve_omp_sessions_dir(&env(Some("/xdg"), None, None), true, &exists("/xdg/omp")),
            Some(PathBuf::from("/xdg/omp/sessions")),
            "the agent/ segment is FLATTENED, not prefixed"
        );
        assert_eq!(
            resolve_omp_sessions_dir(&env(Some("/xdg"), None, None), true, &|_| false),
            home_default,
            "an absent $XDG_DATA_HOME/omp keeps the home layout — the existence gate"
        );
        assert_eq!(
            resolve_omp_sessions_dir(&env(Some("/xdg"), None, None), false, &exists("/xdg/omp")),
            home_default,
            "XDG is linux/darwin only"
        );
        assert_eq!(
            resolve_omp_sessions_dir(
                &env(Some("/xdg"), None, Some("/custom/agent")),
                true,
                &exists("/xdg/omp")
            ),
            Some(PathBuf::from("/custom/agent/sessions")),
            "an agent-dir override makes isDefault false, which disables XDG"
        );
        assert_eq!(
            resolve_omp_sessions_dir(
                &env(Some("/xdg"), Some("work"), None),
                true,
                &exists("/xdg/omp/profiles/work")
            ),
            Some(PathBuf::from("/xdg/omp/profiles/work/sessions")),
            "a profile keys the XDG choice on the PROFILE path, never the app root"
        );
        assert_eq!(
            resolve_omp_sessions_dir(
                &env(Some("/xdg"), Some("work"), None),
                true,
                &exists("/xdg/omp")
            ),
            Some(PathBuf::from("/home/u/.omp/profiles/work/agent/sessions")),
            "the base app root existing is NOT enough for a named profile"
        );
        assert_eq!(
            resolve_omp_sessions_dir(&env(Some(""), None, None), true, &exists("/xdg/omp")),
            home_default,
            "a blank XDG_DATA_HOME never yields an ABSOLUTE xdg root, so the probe misses"
        );
    }

    /// [`dotenv_sessions_as`] with POSIX's exact-case env names.
    fn dotenv_sessions(
        vars: &[(&str, &str)],
        files: &[(&str, &str)],
        existing_xdg: Option<&str>,
    ) -> PathBuf {
        dotenv_sessions_as(EnvNameCase::Exact, vars, files, existing_xdg)
    }

    /// [`resolve_omp_sessions_dir`] with omp's `.env` overlay applied first.
    /// `files` maps an absolute `.env` path to its contents; a path absent from
    /// it does not exist, so the empty table is the no-files baseline.
    fn dotenv_sessions_as(
        names: EnvNameCase,
        vars: &[(&str, &str)],
        files: &[(&str, &str)],
        existing_xdg: Option<&str>,
    ) -> PathBuf {
        let get = |k: &str| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        };
        // Production reads PATH slots through `platform::path_env`, which maps a
        // blank to `None` — collapse here too, or the yields case tests a fiction.
        let get_path = |k: &str| get(k).filter(|v| !v.trim().is_empty()).map(PathBuf::from);
        let env = OmpEnv {
            home: Some("/home/u".into()),
            config_dir_name: get("PI_CONFIG_DIR"),
            omp_profile: get("OMP_PROFILE"),
            pi_profile: get("PI_PROFILE"),
            pi_profile_live: get("PI_PROFILE"),
            agent_dir: get_path("PI_CODING_AGENT_DIR"),
            xdg_data_home: get_path("XDG_DATA_HOME"),
        };
        let overlaid = with_omp_dotenv(
            &env,
            &|p| {
                files
                    .iter()
                    .find(|(n, _)| Path::new(n) == p)
                    .map(|(_, c)| (*c).to_owned())
            },
            names,
        );
        resolve_omp_sessions_dir(&overlaid, true, &|p| {
            existing_xdg.is_some_and(|x| p == Path::new(x))
        })
        .expect("a home")
    }

    /// The `.env` overlay's directory axes — `with_omp_dotenv` owns why a
    /// file-only var still moves this root. The PATH half of the falsy fill
    /// test is settled earlier, by `path_env` at the READ, and pinned end to
    /// end by `omp_sessions_dir_honors_non_empty_env_override`.
    #[test]
    fn a_dotenv_directory_var_moves_the_sessions_dir_the_way_omp_does() {
        const HOME_ENV: &str = "/home/u/.env";
        const CONFIG_ENV: &str = "/home/u/.omp/.env";
        const AGENT_ENV: &str = "/home/u/.omp/agent/.env";
        let default = Path::new("/home/u/.omp/agent/sessions");

        assert_eq!(
            dotenv_sessions(&[], &[], None),
            default,
            "no files, no change"
        );
        assert_eq!(
            dotenv_sessions(&[], &[(HOME_ENV, "PI_CODING_AGENT_DIR=/data/omp")], None),
            Path::new("/data/omp/sessions")
        );
        // The shell wins over every file — upstream fills only an unset key
        // (`with_omp_dotenv`)…
        assert_eq!(
            dotenv_sessions(
                &[("PI_CODING_AGENT_DIR", "/shell/agent")],
                &[(HOME_ENV, "PI_CODING_AGENT_DIR=/data/omp")],
                None
            ),
            Path::new("/shell/agent/sessions")
        );
        // …and its test is FALSY. A NAME var reaches the overlay with the blank
        // still on it, so an exported `PI_CONFIG_DIR=` must still yield here.
        assert_eq!(
            dotenv_sessions(
                &[("PI_CONFIG_DIR", "")],
                &[(HOME_ENV, "PI_CONFIG_DIR=.pi")],
                None
            ),
            Path::new("/home/u/.pi/agent/sessions"),
            "a set-but-empty NAME yields to a file, as upstream's falsy test does"
        );
        // Only `""` is falsy, so a whitespace-only NAME is set and keeps its value.
        assert_eq!(
            dotenv_sessions(
                &[("PI_CONFIG_DIR", " ")],
                &[(HOME_ENV, "PI_CONFIG_DIR=.pi")],
                None
            ),
            Path::new("/home/u/ /agent/sessions"),
            "a whitespace-only NAME is truthy upstream, so no file overrides it"
        );
        // The other direction: a blank value IN a file is not a definition, so it
        // never claims the first-to-define slot from a later file.
        assert_eq!(
            dotenv_sessions(
                &[],
                &[
                    (AGENT_ENV, "PI_CODING_AGENT_DIR="),
                    (HOME_ENV, "PI_CODING_AGENT_DIR=/from/home"),
                ],
                None
            ),
            Path::new("/from/home/sessions"),
            "a blank file value does not claim the key from a later file"
        );
        // Among files the FIRST to define a key wins: agent, config root, home.
        let all = [
            (AGENT_ENV, "PI_CODING_AGENT_DIR=/from/agent"),
            (CONFIG_ENV, "PI_CODING_AGENT_DIR=/from/config"),
            (HOME_ENV, "PI_CODING_AGENT_DIR=/from/home"),
        ];
        assert_eq!(
            dotenv_sessions(&[], &all, None),
            Path::new("/from/agent/sessions")
        );
        assert_eq!(
            dotenv_sessions(&[], &all[1..], None),
            Path::new("/from/config/sessions")
        );
        assert_eq!(
            dotenv_sessions(&[], &all[2..], None),
            Path::new("/from/home/sessions")
        );
        assert_eq!(
            dotenv_sessions(&[], &[(HOME_ENV, "PI_CONFIG_DIR=.pi")], None),
            Path::new("/home/u/.pi/agent/sessions")
        );
        assert_eq!(
            dotenv_sessions(
                &[],
                &[(HOME_ENV, "XDG_DATA_HOME=/home/u/.local/share")],
                Some("/home/u/.local/share/omp")
            ),
            Path::new("/home/u/.local/share/omp/sessions")
        );
        // Files are located with the PRE-overlay dirs, so a named profile's own
        // tree is where omp looks — upstream reads them before its rebuild too
        // (`with_omp_dotenv`).
        assert_eq!(
            dotenv_sessions(
                &[("OMP_PROFILE", "work")],
                &[(
                    "/home/u/.omp/profiles/work/agent/.env",
                    "XDG_DATA_HOME=/home/u/.local/share"
                )],
                Some("/home/u/.local/share/omp/profiles/work")
            ),
            Path::new("/home/u/.local/share/omp/profiles/work/sessions")
        );
    }

    /// The overlay is DIRECTORY vars only: upstream's
    /// [rebuild](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L544-L559)
    /// reuses the profile frozen at module load, so a file-borne profile moves
    /// nothing there and honoring one here would invent a tree omp never selected.
    #[test]
    fn a_dotenv_profile_is_ignored_because_upstream_freezes_the_profile() {
        assert_eq!(
            dotenv_sessions(
                &[],
                &[("/home/u/.env", "OMP_PROFILE=work\nPI_PROFILE=work")],
                None
            ),
            Path::new("/home/u/.omp/agent/sessions")
        );
    }

    /// The files are located from the PRE-overlay env, because upstream reads
    /// them with the resolver
    /// [`dirs.ts`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L518-L521)
    /// froze at module load and only THEN calls
    /// [`refreshDirsFromEnv()`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/env.ts#L394-L399).
    /// Recomputing the search from the merged env would
    /// read a `.env` omp never opened — so a home file that moves `PI_CONFIG_DIR`
    /// must NOT move where the config-root file is looked for.
    #[test]
    fn dotenv_files_are_located_before_the_overlay_can_move_them() {
        assert_eq!(
            dotenv_sessions(
                &[],
                &[
                    ("/home/u/.env", "PI_CONFIG_DIR=.other"),
                    ("/home/u/.omp/.env", "PI_CODING_AGENT_DIR=/from/pre"),
                    ("/home/u/.other/.env", "PI_CODING_AGENT_DIR=/from/post"),
                ],
                None
            ),
            Path::new("/from/pre/sessions"),
            "the pre-overlay config root is the one whose `.env` is read"
        );
    }

    /// …but `PI_PROFILE` still reaches the agent-dir DROP check, because upstream's
    /// [`resolveActiveAgentDirOverride`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L512-L516)
    /// re-reads it LIVE while
    /// [`activeProfile`](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/dirs.ts#L503)
    /// stays frozen. A `.env` carrying a parent's leftovers
    /// must therefore drop the override without moving the profile path.
    #[test]
    fn a_dotenv_pi_profile_still_drops_a_profile_derived_agent_dir() {
        const HOME_ENV: &str = "/home/u/.env";
        const LEFTOVERS: &str =
            "PI_PROFILE=work\nPI_CODING_AGENT_DIR=/home/u/.omp/profiles/work/agent";
        assert_eq!(
            dotenv_sessions(&[], &[(HOME_ENV, LEFTOVERS)], None),
            Path::new("/home/u/.omp/agent/sessions"),
            "an inherited profile-derived override is dropped, not honoured"
        );
        // The SELECTION half stays frozen: the profile path itself must not move.
        assert_eq!(
            dotenv_sessions(&[], &[(HOME_ENV, "PI_PROFILE=work")], None),
            Path::new("/home/u/.omp/agent/sessions")
        );
        // A GENUINE override still survives the same file.
        assert_eq!(
            dotenv_sessions(
                &[],
                &[(
                    HOME_ENV,
                    "PI_PROFILE=work\nPI_CODING_AGENT_DIR=/custom/agent"
                )],
                None
            ),
            Path::new("/custom/agent/sessions")
        );
        // And the shell's own PI_PROFILE still wins over the file's.
        assert_eq!(
            dotenv_sessions(&[("PI_PROFILE", "other")], &[(HOME_ENV, LEFTOVERS)], None),
            Path::new("/home/u/.omp/profiles/other/agent/sessions"),
            "a shell profile selects its own tree and the override is disabled"
        );
    }

    /// Upstream's
    /// [`OMP_<X>` → `PI_<X>` alias](https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/utils/src/env.ts#L279-L284),
    /// which OVERRIDES an explicit `PI_` key in the same file — hence the pass over
    /// the WHOLE file, not per line.
    #[test]
    fn a_dotenv_omp_prefixed_key_aliases_and_overrides_its_pi_twin() {
        assert_eq!(
            dotenv_sessions(
                &[],
                &[("/home/u/.env", "OMP_CODING_AGENT_DIR=/aliased")],
                None
            ),
            Path::new("/aliased/sessions")
        );
        assert_eq!(
            dotenv_sessions(
                &[],
                &[(
                    "/home/u/.env",
                    "PI_CODING_AGENT_DIR=/explicit\nOMP_CODING_AGENT_DIR=/aliased"
                )],
                None
            ),
            Path::new("/aliased/sessions")
        );
    }

    /// The [`EnvNameCase::AsciiCaseInsensitive`] arm, Windows', on any host.
    #[test]
    fn a_dotenv_key_names_its_var_in_any_case_on_windows() {
        use EnvNameCase::{AsciiCaseInsensitive as Windows, Exact as Posix};
        const HOME_ENV: &str = "/home/u/.env";
        let default = Path::new("/home/u/.omp/agent/sessions");
        let lower = [(HOME_ENV, "pi_coding_agent_dir=/data/omp")];
        assert_eq!(
            dotenv_sessions_as(Windows, &[], &lower, None),
            Path::new("/data/omp/sessions")
        );
        assert_eq!(dotenv_sessions_as(Posix, &[], &lower, None), default);
        // Bun's map keeps a name's first spelling and its last value.
        assert_eq!(
            parse_omp_env_file("PI_CODING_AGENT_DIR=/a\npi_coding_agent_dir=/b", Windows),
            [("PI_CODING_AGENT_DIR".to_owned(), "/b".to_owned())]
        );
        // The `OMP_` alias is an exact-case write: it replaces `PI_X` in place but
        // lands after a differently-cased `pi_x`, which the overlay meets first…
        assert_eq!(
            dotenv_sessions_as(
                Windows,
                &[],
                &[(
                    HOME_ENV,
                    "pi_coding_agent_dir=/explicit\nOMP_CODING_AGENT_DIR=/aliased"
                )],
                None
            ),
            Path::new("/explicit/sessions")
        );
        // …and only an upper-case `OMP_` prefix aliases.
        assert_eq!(
            dotenv_sessions_as(
                Windows,
                &[],
                &[(HOME_ENV, "omp_coding_agent_dir=/aliased")],
                None
            ),
            default
        );
    }

    /// Bun's grammar, which [`DotenvParser`] cites: a quote spans lines, so a
    /// per-line or `split('=')` reading gets it wrong in both directions.
    #[test]
    fn dotenv_parsing_matches_buns_parser() {
        let got = |text: &str| parse_omp_env_file(text, EnvNameCase::Exact);
        let kv = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect()
        };
        let a = |v: &str| kv(&[("A", v)]);

        assert_eq!(got("A=1"), a("1"));
        assert_eq!(got("  export  A = 1 "), a("1"));
        assert_eq!(got("A: 1"), a("1"));
        assert_eq!(got("A="), a(""));
        // `export` needs its separator, or it is simply part of the name.
        assert_eq!(got("exportA=1"), kv(&[("exportA", "1")]));
        // Bun admits `1BAD`, `A-B` and `A.B` as keys; `isValidEnvName` drops them.
        for skipped in [
            "", "   ", "# A=1", "NOEQUALS", "1BAD=x", "A-B=x", "A.B=x", "=x", "A:1", "A B=1",
        ] {
            assert_eq!(got(skipped), kv(&[]), "{skipped:?} sets nothing");
        }
        assert_eq!(
            got("=\"\nB=2\""),
            kv(&[("B", "2\"")]),
            "a line with no key is skipped whole, so its quote opens nothing"
        );
        // An unquoted value ends at ANY `#`, spaced or not.
        assert_eq!(got("A=hello # trailing"), a("hello"));
        assert_eq!(got("A=hello#nospace"), a("hello"));
        // Untrimmed, `.pi ` names a directory omp never created…
        assert_eq!(got("A=.pi  # note"), a(".pi"));
        assert_eq!(got("A=.pi   "), a(".pi"));
        // …but the trim is ASCII-only, so an NBSP is part of the name.
        assert_eq!(got("A=.pi\u{a0}"), a(".pi\u{a0}"));
        assert_eq!(got(r#"A="hello # keep""#), a("hello # keep"));
        assert_eq!(got("A='hello # keep'"), a("hello # keep"));
        assert_eq!(got("A=`hello # keep`"), a("hello # keep"));
        for empty in [r#"A="""#, "A=''", "A=``"] {
            assert_eq!(got(empty), a(""), "{empty:?} is an empty value");
        }
        // An escaped quote neither closes the value nor loses its slash.
        assert_eq!(got(r#"A="esc\"aped""#), a(r#"esc\"aped"#));
        assert_eq!(got(r"A='it\'s'"), a(r"it\'s"));
        // Multi-byte either side of the escape pins the quote scan's stepping.
        assert_eq!(got(r#"A="café\"ﬁn" # x"#), a(r#"café\"ﬁn"#));
        assert_eq!(got("A=café # x"), a("café"));
        // Only double quotes turn `\n`/`\r` into LF/CR; every quote folds a raw
        // CR or CRLF to LF.
        assert_eq!(got(r#"A="a\nb\rc""#), a("a\nb\rc"));
        assert_eq!(got(r"A='a\nb'"), a(r"a\nb"));
        assert_eq!(got(r"A=`a\nb`"), a(r"a\nb"));
        assert_eq!(got("A=\"a\r\nb\""), a("a\nb"));
        assert_eq!(got("A='a\rb'"), a("a\nb"));
        // A quote spans lines, and the rest of its closing line is dropped.
        assert_eq!(got("A=\"x\ny\"\nB=2"), kv(&[("A", "x\ny"), ("B", "2")]));
        assert_eq!(got("A=\"x\" junk\nB=2"), kv(&[("A", "x"), ("B", "2")]));
        assert_eq!(got(r#"A="x"B=2"#), a("x"));
        assert_eq!(
            got("A-B=\"\nC=1\n\"\nD=2"),
            kv(&[("D", "2")]),
            "a dropped key's quoted value still swallows the lines it spans"
        );
        // A quote nothing closes is plain text, the quote kept, to the line's end.
        assert_eq!(got("A=\"open\nB=2"), kv(&[("A", "\"open"), ("B", "2")]));
        assert_eq!(got(r#"A="x\"#), a(r#""x\"#));
        // The whitespace after `=` (or `: `) includes newlines, so a value may
        // open on the next line, but only a quoted one.
        assert_eq!(got("A=\n\"x\""), a("x"));
        assert_eq!(got("A=\nB=2"), kv(&[("A", ""), ("B", "2")]));
        assert_eq!(got("A:\nB=2"), a("B=2"));
        assert_eq!(got("A=1\r\nB=2\r\n"), kv(&[("A", "1"), ("B", "2")]));
        assert_eq!(got("A=1\rB=2"), kv(&[("A", "1"), ("B", "2")]));
        assert_eq!(got("A=1\nA=2"), a("2"), "a later duplicate wins");
        assert_eq!(
            got("\u{feff}A=1"),
            a("1"),
            "a UTF-8 BOM is not part of the key"
        );
        // `isSafeEnvValue`: a NUL would corrupt the C string of a real spawn.
        assert_eq!(got("A=a\0b"), kv(&[]));
    }

    /// Live-env twin of the injected matrix: proves the PRODUCTION fn reads
    /// the process env, not merely that the pure core computes from injected
    /// values.
    #[test]
    fn omp_sessions_dir_honors_non_empty_env_override() {
        let home = tempfile::tempdir().unwrap();
        let fallback = Some(home.path().join(".omp").join("agent").join("sessions"));
        let pinned = [
            ("OMP_PROFILE", None),
            ("PI_PROFILE", None),
            ("PI_CONFIG_DIR", None),
            ("XDG_DATA_HOME", None),
            ("HOME", Some(home.path().as_os_str())),
            ("USERPROFILE", Some(home.path().as_os_str())),
        ];
        temp_env::with_vars(pinned, || {
            temp_env::with_var("PI_CODING_AGENT_DIR", Some("/custom/agent"), || {
                assert_eq!(
                    omp_sessions_dir(),
                    Some(PathBuf::from("/custom/agent").join("sessions"))
                );
            });

            for blank in ["", "   "] {
                let dflt = temp_env::with_var("PI_CODING_AGENT_DIR", Some(blank), omp_sessions_dir);
                assert_eq!(dflt, fallback, "blank override {blank:?} → ~/.omp/agent");
            }

            temp_env::with_var_unset("PI_CODING_AGENT_DIR", || {
                assert_eq!(omp_sessions_dir(), fallback);
            });
        });
    }

    /// The PRODUCTION [`omp_sessions_dir`] under a temp home whose only `.env`
    /// holds `dotenv`, every var it reads unset; and that home's default root.
    fn live_sessions_dir(dotenv: &[u8]) -> (Option<PathBuf>, PathBuf) {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(".env"), dotenv).unwrap();
        let pinned = [
            ("OMP_PROFILE", None),
            ("PI_PROFILE", None),
            ("PI_CONFIG_DIR", None),
            ("PI_CODING_AGENT_DIR", None),
            ("XDG_DATA_HOME", None),
            ("HOME", Some(home.path().as_os_str())),
            ("USERPROFILE", Some(home.path().as_os_str())),
        ];
        let got = temp_env::with_vars(pinned, omp_sessions_dir);
        (got, home.path().join(".omp").join("agent").join("sessions"))
    }

    /// A byte that is not UTF-8 costs only its own text, as in upstream's read
    /// (`overlaid_env`), never the file's other keys.
    #[test]
    fn a_dotenv_that_is_not_utf8_still_moves_the_sessions_dir() {
        let (got, _) = live_sessions_dir(b"# caf\xe9\nPI_CODING_AGENT_DIR=/from/dotenv\n");
        assert_eq!(got, Some(PathBuf::from("/from/dotenv").join("sessions")));
    }

    /// Production compares names as its host does ([`EnvNameCase::HOST`]).
    #[test]
    fn a_lowercase_dotenv_key_moves_the_sessions_dir_only_on_windows() {
        let (got, default) = live_sessions_dir(b"pi_coding_agent_dir=/from/dotenv\n");
        let folded = PathBuf::from("/from/dotenv").join("sessions");
        assert_eq!(got, Some(if cfg!(windows) { folded } else { default }));
    }

    // -- extension-bridge hook payloads (#951) ------------------------------

    const HOOK_ROOT: &str = "/h/.omp/agent/sessions/-repo/2026-08-31T06-00-52-863Z_01a05668-057f-7559-8fed-f28ff062e3ca.jsonl";
    /// The RAW wire stem, for building inputs; expectations derive through
    /// [`hook_key`] instead — the decoder folds, so a literal expectation
    /// holds on Unix and reds only in `windows-test` (the #520 class).
    const HOOK_ROOT_KEY: &str = "2026-08-31T06-00-52-863Z_01a05668-057f-7559-8fed-f28ff062e3ca";

    /// A raw wire path's session key, through the decoder's own fold.
    fn hook_key(raw: &str) -> String {
        omp_id_from_path(Path::new(&crate::id::normalize_path_key(raw)))
    }

    /// The folded key as an AgentId, the shape every expectation compares.
    fn hook_id(raw: &str) -> AgentId {
        AgentId::from_parts("omp", &hook_key(raw))
    }

    fn hook(v: serde_json::Value) -> Vec<AgentEvent> {
        test_decode(SOURCE_NAME, &v).unwrap()
    }

    #[test]
    fn hook_session_start_registers_with_path_keyed_identity() {
        let evs = hook(serde_json::json!({
            "type": "session_start", "sessionFile": HOOK_ROOT,
            "sessionId": "01a05668-057f-7559-8fed-f28ff062e3ca", "cwd": "/repo",
        }));
        match &evs[..] {
            [
                AgentEvent::SessionStart {
                    agent_id,
                    source,
                    session_id,
                    cwd,
                    parent_id,
                },
                AgentEvent::Identity { pid: None, .. },
            ] => {
                assert_eq!(*agent_id, hook_id(HOOK_ROOT));
                assert_eq!(source, "omp");
                assert_eq!(session_id, &hook_key(HOOK_ROOT));
                assert_eq!(cwd, &std::path::PathBuf::from("/repo"));
                assert_eq!(*parent_id, None);
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn hook_session_start_for_a_nested_task_file_links_the_parent() {
        let child = format!("/h/.omp/agent/sessions/-repo/{HOOK_ROOT_KEY}/Alpha.jsonl");
        let evs = hook(serde_json::json!({
            "type": "session_start", "sessionFile": child,
            "sessionId": "01a05668-0f13-7438-82b1-d239cb124270", "cwd": "/repo",
        }));
        match &evs[..] {
            [
                AgentEvent::SessionStart {
                    agent_id,
                    session_id,
                    parent_id,
                    ..
                },
                AgentEvent::Identity { .. },
            ] => {
                let key = hook_key(&child);
                assert_eq!(*agent_id, AgentId::from_parts("omp", &key));
                assert_eq!(session_id, &key);
                assert_eq!(*parent_id, Some(hook_id(HOOK_ROOT)));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn hook_session_start_without_a_file_keys_on_the_bare_uuid() {
        let evs = hook(serde_json::json!({
            "type": "session_start",
            "sessionId": "01a05668-057f-7559-8fed-f28ff062e3ca", "cwd": "/repo",
        }));
        match &evs[..] {
            [
                AgentEvent::SessionStart {
                    agent_id,
                    session_id,
                    ..
                },
                AgentEvent::Identity { .. },
            ] => {
                assert_eq!(
                    *agent_id,
                    AgentId::from_parts("omp", "01a05668-057f-7559-8fed-f28ff062e3ca")
                );
                assert_eq!(session_id, "01a05668-057f-7559-8fed-f28ff062e3ca");
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn hook_shutdown_ends_the_session_and_a_nested_one_as_child() {
        let evs = hook(serde_json::json!({
            "type": "session_shutdown", "sessionFile": HOOK_ROOT,
            "sessionId": "x", "cwd": "/repo",
        }));
        assert!(matches!(
            &evs[..],
            [AgentEvent::SessionEnd {
                as_child: false,
                ..
            }]
        ));
        let child = format!("/h/.omp/agent/sessions/-repo/{HOOK_ROOT_KEY}/Alpha.jsonl");
        let evs = hook(serde_json::json!({
            "type": "session_shutdown", "sessionFile": child,
            "sessionId": "x", "cwd": "/repo",
        }));
        assert!(matches!(
            &evs[..],
            [AgentEvent::SessionEnd { as_child: true, .. }]
        ));
    }

    #[test]
    fn hook_switch_ends_the_previous_session_and_starts_the_current() {
        let prev = "/h/.omp/agent/sessions/-repo/2026-08-30T01-00-00-000Z_01a00000-0000-7000-8000-000000000009.jsonl";
        let evs = hook(serde_json::json!({
            "type": "session_switch", "sessionFile": HOOK_ROOT,
            "previousSessionFile": prev,
            "sessionId": "01a05668-057f-7559-8fed-f28ff062e3ca", "cwd": "/repo",
        }));
        match &evs[..] {
            [
                AgentEvent::SessionEnd {
                    agent_id: ended,
                    as_child: false,
                },
                AgentEvent::SessionStart {
                    agent_id: started, ..
                },
                AgentEvent::Identity { .. },
            ] => {
                assert_eq!(*ended, hook_id(prev));
                assert_eq!(*started, hook_id(HOOK_ROOT));
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn hook_branch_onto_the_same_path_emits_no_end() {
        // A branch within its own file moves only the leaf: previous == current.
        let evs = hook(serde_json::json!({
            "type": "session_branch", "sessionFile": HOOK_ROOT,
            "previousSessionFile": HOOK_ROOT,
            "sessionId": "01a05668-057f-7559-8fed-f28ff062e3ca", "cwd": "/repo",
        }));
        assert!(
            matches!(
                &evs[..],
                [AgentEvent::SessionStart { .. }, AgentEvent::Identity { .. }]
            ),
            "same-path branch must not End: {evs:?}"
        );
    }

    #[test]
    fn an_unknown_hook_type_is_refused() {
        // An approval an older pixtuoid's extension still forwards from an omp
        // started before the upgrade: the transcript carries every approval
        // (`install/omp_extension.ts`'s header).
        for ty in ["credential_disabled", "tool_approval_requested"] {
            let v = serde_json::json!({
                "type": ty, "sessionFile": HOOK_ROOT,
                "sessionId": "x", "cwd": "/repo", "toolCallId": "call_1",
            });
            assert!(test_decode(SOURCE_NAME, &v).is_err(), "{ty}");
        }
    }

    #[test]
    fn a_raw_windows_hook_path_folds_to_the_watcher_key() {
        // The hook path arrives RAW from the TS extension; the decoder must
        // apply the same seam fold the JSONL watcher applies, or the two
        // transports mint two AgentIds for one session (PR #520 lesson).
        let raw = r"C:\Users\Dev\.omp\agent\sessions\-repo\2026-08-31T06-00-52-863Z_01A05668-057F-7559-8FED-F28FF062E3CA.jsonl";
        let folded = crate::id::normalize_path_key(raw);
        let evs = hook(serde_json::json!({
            "type": "session_start", "sessionFile": raw,
            "sessionId": "x", "cwd": "/repo",
        }));
        match &evs[..] {
            [
                AgentEvent::SessionStart { agent_id, .. },
                AgentEvent::Identity { .. },
            ] => {
                assert_eq!(
                    *agent_id,
                    AgentId::from_parts("omp", &omp_id_from_path(Path::new(&folded)))
                );
            }
            other => panic!("unexpected: {other:?}"),
        }
    }
}
