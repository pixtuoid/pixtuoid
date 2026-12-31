//! Jcode's directly executed commands in its shared TOML config.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use toml::{Table, Value};

use super::hook_cmd::{SOURCE_FLAG, shell_single_quote};
use super::merge::{self, hook_path_str, install_toml_table, open_toml_table, toml_merge_outcome};
use super::target::MergeOutcome;
use super::verify::{SchemaParse, ShimRef, assemble};
use pixtuoid_core::source::jcode::SOURCE_NAME;

/// No `session_start`: each client connection fires one for a provisional
/// session a resume throws away
/// (<https://github.com/1jehuang/jcode/blob/v1.12.0/crates/jcode-app-core/src/agent.rs#L542-L553>),
/// so a session registers on its first `turn_start`.
pub(crate) const JCODE_EVENTS: &[&str] = &[
    "session_end",
    "turn_start",
    "turn_end",
    "pre_tool",
    "post_tool",
];

pub(crate) fn default_config_path() -> Result<PathBuf> {
    jcode_home()
        .map(|home| home.join("config.toml"))
        .ok_or_else(home_unresolved)
}

fn home_unresolved() -> anyhow::Error {
    let inputs: Vec<_> = [HOME_ENV]
        .into_iter()
        .chain(pixtuoid_core::platform::DIRS_HOME_VAR)
        .collect();
    super::io::home_unset("Jcode's home", &inputs.join("/"))
}

const HOME_ENV: &str = "JCODE_HOME";
const HOOKS_OFF_ENV: &str = "JCODE_HOOKS_DISABLED";

/// A blank `JCODE_HOME` reads as unset, though Jcode takes it verbatim, relative to the
/// folder it starts in
/// (<https://github.com/1jehuang/jcode/blob/v1.12.0/crates/jcode-storage/src/lib.rs#L164-L167>):
/// no install can name that folder.
fn jcode_home() -> Option<PathBuf> {
    pixtuoid_core::platform::path_env(HOME_ENV)
        // jcode-storage::jcode_dir reads it with `env::var`.
        .filter(|home| home.to_str().is_some())
        // jcode_dir's own fallback, lines 169-170 of the same file.
        .or_else(|| pixtuoid_core::platform::dirs_home_dir().map(|home| home.join(".jcode")))
}

pub(crate) fn detect_installed() -> bool {
    jcode_home().is_some_and(|home| home.is_dir())
}

// Jcode's jcode-terminal-launch::parse_hook_command is POSIX-like on every OS,
// but executes directly: an env prefix would become the executable name
// (https://github.com/1jehuang/jcode/blob/v1.12.0/crates/jcode-terminal-launch/src/lib_hook_commands.rs#L3-L9,
// https://github.com/1jehuang/jcode/blob/v1.12.0/crates/jcode-terminal-launch/src/lib_hook_commands.rs#L74-L75).
pub(crate) fn hook_command(resolved: &Path, _explicit: bool) -> Result<String> {
    ensure!(
        resolved.is_absolute(),
        "Jcode requires an absolute hook binary path"
    );
    let path = shell_single_quote(hook_path_str(resolved)?);
    Ok(format!("{path}{SOURCE_FLAG}{SOURCE_NAME}"))
}

fn managed_path(command: &str) -> Option<PathBuf> {
    let quoted = command.strip_suffix(&format!("{SOURCE_FLAG}{SOURCE_NAME}"))?;
    let [path] = <[String; 1]>::try_from(shell_words::split(quoted).ok()?).ok()?;
    let path = PathBuf::from(path);
    // Round-trip equality excludes prefixes, suffixes and shell fragments without
    // narrowing explicit shim overrides to one basename.
    (hook_command(&path, true).ok().as_deref() == Some(command)).then_some(path)
}

/// Refuses an event whose value holds something other than commands: the merge
/// could neither keep it beside ours nor recognize it.
fn refuse_foreign_commands(hooks: &toml_edit::Table) -> Result<()> {
    for event in JCODE_EVENTS {
        let valid = hooks.get(event).is_none_or(|item| {
            item.is_str()
                || item
                    .as_array()
                    .is_some_and(|a| a.iter().all(|c| c.is_str()))
        });
        ensure!(
            valid,
            merge::refusal(format_args!(
                "`hooks.{event}` is neither a command nor an array of them"
            ))
        );
    }
    Ok(())
}

/// Puts `ours` in place of each event's managed commands, or removes them,
/// keeping every other command.
fn retarget(hooks: &mut toml_edit::Table, ours: Option<&str>) {
    let managed =
        |command: &toml_edit::Value| command.as_str().is_some_and(|c| managed_path(c).is_some());
    for event in JCODE_EVENTS {
        match hooks.get_mut(event).and_then(toml_edit::Item::as_value_mut) {
            None => {
                if let Some(ours) = ours {
                    hooks.insert(event, toml_edit::value(ours));
                }
            }
            Some(list) if list.is_array() => retarget_list(list, ours, managed),
            Some(command) if managed(command) => match ours {
                Some(ours) => *command = ours.into(),
                None => {
                    hooks.remove(event);
                }
            },
            // The old value moves in bare, since its line comment would swallow the
            // comma after it; the comment goes on the list.
            Some(foreign) => {
                if let Some(ours) = ours
                    && foreign.is_str()
                {
                    let decor = std::mem::take(foreign.decor_mut());
                    let mut list = toml_edit::Value::from_iter([
                        foreign.clone(),
                        toml_edit::Value::from(ours),
                    ]);
                    *list.decor_mut() = decor;
                    *foreign = list;
                }
            }
        }
    }
}

/// [`retarget`] over an event's list. One an uninstall leaves holding a single
/// command goes back to that command, the list's comment with it: Jcode reads the
/// two alike and writes a list of one as its command
/// (<https://github.com/1jehuang/jcode/blob/v1.12.0/crates/jcode-config-types/src/lib.rs#L835-L865>),
/// so that is the form an install widened it from, and an owner's own list of one
/// reads the same to Jcode.
fn retarget_list(
    list: &mut toml_edit::Value,
    ours: Option<&str>,
    managed: impl Fn(&toml_edit::Value) -> bool,
) {
    let Some(commands) = list.as_array_mut() else {
        return;
    };
    let before = commands.len();
    commands.retain(|command| !managed(command));
    commands.extend(ours);
    if ours.is_some() || commands.len() != 1 || commands.len() == before {
        return;
    }
    let Some(only) = commands.get(0) else {
        return;
    };
    // The command takes the list's decor, so a comment inside the list would go.
    let inner = [
        only.decor().prefix(),
        only.decor().suffix(),
        Some(commands.trailing()),
    ];
    if inner
        .into_iter()
        .flatten()
        .any(|raw| raw.as_str().is_some_and(|s| s.contains('#')))
    {
        return;
    }
    let mut only = only.clone();
    *only.decor_mut() = commands.decor().clone();
    *list = only;
}

pub(crate) fn merge_install(content: &str, command: &str) -> Result<MergeOutcome> {
    toml_merge_outcome(content, |doc| {
        let hooks = install_toml_table(doc, "hooks")?;
        refuse_foreign_commands(hooks)?;
        retarget(hooks, Some(command));
        Ok(())
    })
}

pub(crate) fn merge_uninstall(content: &str) -> Result<MergeOutcome> {
    toml_merge_outcome(content, |doc| {
        // An emptied `[hooks]` stays: the text above a header goes with its table,
        // and Jcode's default config keeps a section's commented options there.
        if let Some(hooks) = doc.get_mut("hooks").and_then(open_toml_table) {
            retarget(hooks, None);
        }
        Ok(())
    })
}

/// The variable whose value Jcode reads in place of `event`'s config hook, an empty one
/// turning it off
/// (<https://github.com/1jehuang/jcode/blob/v1.12.0/crates/jcode-base/src/config/env_overrides.rs#L535-L570>).
fn override_env(event: &str) -> String {
    format!("JCODE_HOOK_{}", event.to_ascii_uppercase())
}

/// Whether the override `value` still runs the config's `shim`: a TOML array of strings
/// holds commands, anything else is one.
fn override_keeps_ours(value: &str, shim: &ShimRef) -> bool {
    let value = value.trim();
    toml::from_str::<BTreeMap<String, Vec<String>>>(&format!("commands = {value}"))
        .map_or_else(
            |_| vec![value.to_owned()],
            |mut parsed| parsed.remove("commands").unwrap_or_default(),
        )
        .iter()
        .filter_map(|command| managed_path(command.trim()))
        .any(|path| ShimRef::Absolute(path) == *shim)
}

/// What in this process's environment keeps Jcode from running the hooks that name `shim`:
/// notes, since the Jcode that runs may have started from another.
fn env_notes(shim: &ShimRef) -> Vec<String> {
    let mut notes = Vec::new();
    // Jcode asks only whether it is there
    // (https://github.com/1jehuang/jcode/blob/v1.12.0/crates/jcode-base/src/hooks.rs#L357-L359).
    if std::env::var_os(HOOKS_OFF_ENV).is_some() {
        notes.push(format!(
            "this environment sets {HOOKS_OFF_ENV}, which turns every Jcode hook off: unset it"
        ));
    }
    let displaced: Vec<String> = JCODE_EVENTS
        .iter()
        .map(|event| override_env(event))
        .filter(|var| {
            // Not `text_env`, which reads the empty value that turns a hook off as unset.
            std::env::var_os(var)
                .and_then(|value| value.into_string().ok())
                .is_some_and(|value| !override_keeps_ours(&value, shim))
        })
        .collect();
    if !displaced.is_empty() {
        notes.push(format!(
            "this environment sets {}, which Jcode reads in place of config.toml's hooks: \
             unset each, and keep any command of your own in config.toml's `[hooks]`",
            displaced.join(", ")
        ));
    }
    notes
}

pub(crate) fn verify_schema(content: &str) -> SchemaParse {
    let Ok(doc) = toml::from_str::<Table>(content) else {
        return SchemaParse::broken("config.toml no longer parses as TOML");
    };
    let hooks = doc.get("hooks").and_then(Value::as_table);
    let mut missing = Vec::new();
    let mut shim = ShimRef::Unknown;
    for event in JCODE_EVENTS {
        let managed = match hooks.and_then(|hooks| hooks.get(*event)) {
            Some(Value::Array(commands)) => commands.as_slice(),
            Some(command) => std::slice::from_ref(command),
            None => &[],
        }
        .iter()
        .find_map(|command| command.as_str().and_then(managed_path));
        match managed {
            Some(path) if shim == ShimRef::Unknown => shim = ShimRef::Absolute(path),
            Some(_) => {}
            None => missing.push(*event),
        }
    }
    SchemaParse {
        notes: env_notes(&shim),
        ..assemble(&missing, shim, vec![])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_schema_reports_broken_on_unparseable_toml() {
        let res = verify_schema("not = = toml");
        assert_eq!(res.shim, ShimRef::Unknown);
        assert_eq!(res.issues, ["config.toml no longer parses as TOML"]);
        assert!(res.by_hand.is_empty(), "{:?}", res.by_hand);
    }

    fn command() -> String {
        hook_command(
            &std::env::temp_dir().join("a dir/O'Brien/pixtuoid-hook"),
            true,
        )
        .unwrap()
    }

    #[test]
    fn verify_notes_each_environment_override_that_displaces_our_hook() {
        let command = command();
        let installed = merge_install("", &command).unwrap().content;
        let ours_among =
            Value::Array(vec!["notify".into(), format!(" {command} ").into()]).to_string();
        let sets = |vars: &[(&str, &str)]| {
            let ambient = std::iter::once(HOOKS_OFF_ENV.to_owned())
                .chain(JCODE_EVENTS.iter().map(|event| override_env(event)))
                .map(|var| {
                    let value = vars.iter().find(|(name, _)| *name == var);
                    (var, value.map(|(_, value)| *value))
                });
            temp_env::with_vars(ambient.collect::<Vec<_>>(), || {
                let parse = verify_schema(&installed);
                assert!(parse.issues.is_empty() && parse.by_hand.is_empty());
                parse.notes
            })
        };
        let displaced = |vars: &str| {
            vec![format!(
                "this environment sets {vars}, which Jcode reads in place of config.toml's \
                 hooks: unset each, and keep any command of your own in config.toml's `[hooks]`"
            )]
        };

        assert!(sets(&[]).is_empty());
        let another_shim =
            hook_command(&std::env::temp_dir().join("old/pixtuoid-hook"), true).unwrap();
        let ours_beside_a_number = format!("[{}, 7]", Value::String(command.clone()));
        for replaced in [
            "notify",
            "",
            " ",
            "[]",
            "['notify']",
            "[7]",
            &ours_beside_a_number,
            &another_shim,
        ] {
            assert_eq!(
                sets(&[("JCODE_HOOK_TURN_START", replaced)]),
                displaced("JCODE_HOOK_TURN_START"),
                "{replaced:?}"
            );
        }
        assert_eq!(
            sets(&[
                ("JCODE_HOOK_POST_TOOL", "notify"),
                ("JCODE_HOOK_SESSION_END", "")
            ]),
            displaced("JCODE_HOOK_SESSION_END, JCODE_HOOK_POST_TOOL")
        );
        for kept in [
            &command,
            &format!(" {command} "),
            &ours_among,
            &format!("\n{ours_among}"),
        ] {
            assert!(
                sets(&[("JCODE_HOOK_TURN_START", kept)]).is_empty(),
                "{kept}"
            );
        }
        for present in ["1", ""] {
            assert_eq!(
                sets(&[("JCODE_HOOKS_DISABLED", present)]),
                [
                    "this environment sets JCODE_HOOKS_DISABLED, which turns every Jcode hook off: \
                  unset it"
                ]
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn verify_notes_no_override_jcode_cannot_read_as_text() {
        use std::os::unix::ffi::OsStrExt;
        let unreadable = std::ffi::OsStr::from_bytes(b"\xff");
        temp_env::with_var("JCODE_HOOK_TURN_START", Some(unreadable), || {
            let notes = env_notes(&ShimRef::Unknown).join("; ");
            assert!(!notes.contains("JCODE_HOOK_TURN_START"), "{notes}");
        });
    }

    #[test]
    fn every_registered_jcode_event_decodes() {
        for event in JCODE_EVENTS {
            let payload = serde_json::json!({
                "event": event,
                "session_id": "session_chipmunk_123_random",
                "tool_name": "bash",
                "_pixtuoid_source": SOURCE_NAME,
            });
            assert!(
                pixtuoid_core::source::decoder::decode_hook_payload(payload).is_ok(),
                "{event}"
            );
        }
    }

    #[test]
    fn jcode_config_path_uses_the_shared_home_and_reads_an_empty_one_as_unset() {
        let home = tempfile::tempdir().unwrap();
        let probe = crate::install::target::JCODE.presence_probe;
        temp_env::with_vars(
            [
                ("JCODE_HOME", Some(home.path())),
                ("HOME", Some(home.path())),
                ("USERPROFILE", Some(home.path())),
            ],
            || {
                assert_eq!(
                    default_config_path().unwrap(),
                    home.path().join("config.toml")
                );
                assert!(probe());
            },
        );
        temp_env::with_var("JCODE_HOME", Some(home.path().join("absent")), || {
            assert!(!probe());
        });
        #[cfg(unix)]
        for unset in [None, Some("".as_ref())] {
            temp_env::with_vars(
                [
                    ("JCODE_HOME", unset),
                    ("HOME", Some(home.path().as_os_str())),
                ],
                || {
                    assert_eq!(jcode_home(), Some(home.path().join(".jcode")));
                },
            );
        }
    }

    #[test]
    fn an_unresolved_home_names_exactly_what_this_platform_reads() {
        use crate::install::io;
        let read: &[&str] = if cfg!(windows) {
            &["JCODE_HOME"]
        } else {
            &["JCODE_HOME", "HOME"]
        };
        assert_eq!(
            home_unresolved().to_string(),
            io::home_unset("Jcode's home", &read.join("/")).to_string()
        );
        io::assert_each_home_input_resolves_alone(read, jcode_home);
    }

    #[test]
    fn jcode_inline_arrays_deduplicate_without_removing_foreign_commands() {
        let command = command();
        let input = format!(
            "hooks = {{ pre_tool = ['foreign', {0}, {0}] }}\r\n",
            Value::String(command.clone())
        );
        let installed = merge_install(&input, &command).unwrap();
        assert!(!installed.content.replace("\r\n", "").contains('\n'));
        let doc: Value = toml::from_str(&installed.content).unwrap();
        assert_eq!(doc["hooks"]["pre_tool"].as_array().unwrap().len(), 2);
        let removed = merge_uninstall(&installed.content).unwrap();
        let doc: Value = toml::from_str(&removed.content).unwrap();
        assert_eq!(doc["hooks"]["pre_tool"].as_str(), Some("foreign"));
    }

    #[test]
    fn jcode_malformed_config_never_rewrites_on_connect_or_disconnect() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config.toml");
        for (malformed, parses) in [
            ("[hooks", false),
            ("hooks = 1", true),
            ("[hooks]\npre_tool = 3", true),
            ("[hooks]\nturn_end = ['ok', 7]", true),
        ] {
            std::fs::write(&config, malformed).unwrap();
            let error = super::super::install_target_from(
                &super::super::target::JCODE,
                Some(config.clone()),
                Some(std::env::current_exe().unwrap()),
            )
            .unwrap_err();
            assert!(format!("{error:#}").contains("refusing to overwrite"));
            assert_eq!(std::fs::read_to_string(&config).unwrap(), malformed);
            let removed =
                super::super::uninstall_target(&super::super::target::JCODE, Some(config.clone()));
            assert_eq!(removed.is_ok(), parses);
            assert_eq!(std::fs::read_to_string(&config).unwrap(), malformed);
        }
    }

    #[cfg(unix)]
    #[test]
    fn jcode_connect_disconnect_writes_through_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("dotfiles.toml");
        let link = temp.path().join("config.toml");
        std::fs::write(&real, "[hooks]\npre_tool = 'keep' # gate\n").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let target = &super::super::target::JCODE;
        super::super::install_target_from(
            target,
            Some(link.clone()),
            Some(std::env::current_exe().unwrap()),
        )
        .unwrap();
        super::super::uninstall_target(target, Some(link.clone())).unwrap();
        assert!(link.is_symlink());
        assert!(std::fs::read_to_string(real).unwrap().contains("keep"));
    }

    #[test]
    fn jcode_disconnect_keeps_the_section_above_the_hooks_table_it_emptied() {
        let original = "[notifications]\nenabled = true\n# turn_complete = true\n\n[hooks]\n";
        let installed = merge_install(original, &command()).unwrap();
        let removed = merge_uninstall(&installed.content).unwrap();
        assert!(removed.changed);
        assert_eq!(removed.content, original);
        assert!(!merge_uninstall(&removed.content).unwrap().changed);
    }

    #[test]
    fn jcode_promotes_a_commented_foreign_command_to_an_array() {
        let original = "[hooks]\npre_tool = 'gate' # note\n";
        let installed = merge_install(original, &command()).unwrap();
        let doc: Value = toml::from_str(&installed.content).unwrap();
        assert_eq!(doc["hooks"]["pre_tool"][0].as_str(), Some("gate"));
        assert_eq!(doc["hooks"]["pre_tool"].as_array().unwrap().len(), 2);
        assert!(
            installed.content.contains("] # note\n"),
            "{}",
            installed.content
        );
        let removed = merge_uninstall(&installed.content).unwrap();
        assert_eq!(removed.content, original);
    }

    #[test]
    fn jcode_disconnect_keeps_a_list_of_one_whose_comment_a_command_cannot_hold() {
        for original in [
            "[hooks]\npre_tool = [\n  # why\n  'gate',\n]\n",
            "[hooks]\npre_tool = [\n  'gate' # why\n]\n",
            "[hooks]\npre_tool = [\n  'gate',\n  # why\n]\n",
        ] {
            let installed = merge_install(original, &command()).unwrap();
            let removed = merge_uninstall(&installed.content).unwrap();
            assert_eq!(removed.content, original);
        }
    }

    #[test]
    fn jcode_keeps_foreign_commands_and_timeouts() {
        let original = "[hooks]\nturn_start = 'notify me'\npre_tool = [\n  'gate one',\n  'gate two',\n]\npre_tool_timeout_ms = 1234\npost_tool_feedback = 'review'\n\n[other]\nvalue = 7\n";
        let cmd = command();
        let installed = merge_install(original, &cmd).unwrap();
        assert!(installed.changed);
        let doc: Value = toml::from_str(&installed.content).unwrap();
        assert_eq!(doc["hooks"]["turn_start"][0].as_str(), Some("notify me"));
        assert_eq!(doc["hooks"]["pre_tool"][0].as_str(), Some("gate one"));
        assert_eq!(doc["hooks"]["pre_tool"][1].as_str(), Some("gate two"));
        assert_eq!(doc["hooks"]["pre_tool_timeout_ms"].as_integer(), Some(1234));
        assert!(verify_schema(&installed.content).issues.is_empty());
        let again = merge_install(&installed.content, &cmd).unwrap();
        assert!(!again.changed);
        assert_eq!(again.content, installed.content);
        let removed = merge_uninstall(&installed.content).unwrap();
        let doc: Value = toml::from_str(&removed.content).unwrap();
        assert_eq!(doc["hooks"]["pre_tool"].as_array().unwrap().len(), 2);
        assert_eq!(doc["hooks"]["post_tool_feedback"].as_str(), Some("review"));
        assert!(!merge_uninstall(&removed.content).unwrap().changed);
    }

    #[test]
    fn jcode_owns_only_exact_direct_commands() {
        let cmd = command();
        assert!(managed_path(&cmd).is_some());
        for other in [
            format!("echo {cmd}"),
            format!("{cmd} --extra"),
            cmd.replace("jcode", "jcode-other"),
            "'relative/pixtuoid-hook' --source jcode".into(),
            "PIXTUOID_SOURCE=jcode '/bin/pixtuoid-hook'".into(),
        ] {
            assert!(managed_path(&other).is_none(), "{other}");
            let one = Value::String(other);
            for hook in [one.clone(), Value::Array(vec![one])] {
                let input = format!("[hooks]\nturn_start = {hook}\n");
                assert!(!merge_uninstall(&input).unwrap().changed, "{input}");
            }
        }
        assert!(!cmd.contains("PIXTUOID_SOURCE="));
        assert!(hook_command(std::path::Path::new("relative"), false).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn jcode_quotes_apostrophes_and_ignores_non_unicode_home_override() {
        use std::os::unix::ffi::OsStrExt;
        assert_eq!(
            hook_command(Path::new("/a'b c/pixtuoid-hook"), false).unwrap(),
            "'/a'\\''b c/pixtuoid-hook' --source jcode"
        );
        let invalid = std::ffi::OsStr::from_bytes(b"/invalid/\xff");
        assert!(hook_command(Path::new(invalid), true).is_err());
        let home = tempfile::tempdir().unwrap();
        temp_env::with_vars(
            [
                ("JCODE_HOME", Some(invalid)),
                ("HOME", Some(home.path().as_os_str())),
            ],
            || {
                assert_eq!(jcode_home(), Some(home.path().join(".jcode")));
            },
        );
    }

    #[cfg(windows)]
    #[test]
    fn jcode_windows_native_profile_ignores_spoofed_environment() {
        use std::os::windows::ffi::OsStringExt;
        let expected = pixtuoid_core::platform::dirs_home_dir()
            .expect("Windows profile folder")
            .join(".jcode");
        let spoof = tempfile::tempdir().unwrap();
        temp_env::with_vars(
            [
                ("JCODE_HOME", None),
                ("HOME", Some(spoof.path().as_os_str())),
                ("USERPROFILE", Some(spoof.path().as_os_str())),
            ],
            || {
                assert_eq!(jcode_home(), Some(expected.clone()));
                let invalid = std::ffi::OsString::from_wide(&[0xd800]);
                temp_env::with_var("JCODE_HOME", Some(invalid), || {
                    assert_eq!(jcode_home(), Some(expected.clone()));
                });
            },
        );
    }

    #[cfg(windows)]
    #[test]
    fn jcode_windows_uses_posix_quoting_not_cmd_exe_rules() {
        assert_eq!(
            hook_command(Path::new(r"C:\O'Brien\pixtuoid-hook.exe"), false).unwrap(),
            r"'C:\O'\''Brien\pixtuoid-hook.exe' --source jcode"
        );
    }

    #[test]
    fn jcode_updates_owned_paths_and_verifies_every_event() {
        let old = merge_install("", &command()).unwrap();
        let new_path = std::env::temp_dir().join("new hook");
        let new = hook_command(&new_path, false).unwrap();
        let updated = merge_install(&old.content, &new).unwrap();
        let doc: Value = toml::from_str(&updated.content).unwrap();
        for event in JCODE_EVENTS {
            assert_eq!(doc["hooks"][event].as_str(), Some(new.as_str()));
        }
        assert_eq!(
            verify_schema(&updated.content).shim,
            crate::install::verify::ShimRef::Absolute(new_path)
        );
        for event in JCODE_EVENTS {
            let mut doc: Table = toml::from_str(&updated.content).unwrap();
            doc["hooks"].as_table_mut().unwrap().remove(*event);
            assert!(
                !verify_schema(&toml::to_string(&doc).unwrap())
                    .issues
                    .is_empty()
            );
        }
        assert!(!merge_uninstall("").unwrap().changed);
    }
}
