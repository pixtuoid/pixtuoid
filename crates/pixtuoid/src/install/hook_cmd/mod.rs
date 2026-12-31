//! Hook-`command` quoting: `sh` on Unix, cmd or PowerShell on Windows, and the POSIX
//! splitting Jcode's runner does on both; and telling the shim in a hook a config holds.

use anyhow::Result;
use serde_json::Value;

mod windows;
pub(crate) use windows::{is_windows_hook_command, refuse_unnameable, windows_program};
#[cfg(windows)]
pub(crate) use windows::{windows_short_path, windows_word};

/// The shim's source/event flag tokens — the ONE spelling shared by the WRITERS
/// and, for `--source`, the READERS. Both surrounding spaces are part of the token,
/// so every site splices/splits on the exact same bytes and a rename can't produce a
/// compiler-invisible write↔read desync (a path with the un-stripped tail baked in
/// reads as "shim missing").
/// The pixtuoid-hook crate parses the BARE argv tokens, a copy
/// `the_shim_reads_every_token_its_writers_spell` pins.
pub(crate) const SOURCE_FLAG: &str = " --source ";
pub(crate) const EVENT_FLAG: &str = " --event ";

/// The env var the shim reads the source from when no `--source` rides;
/// `the_shim_reads_every_token_its_writers_spell` pins the shim's copy.
pub(crate) const SOURCE_ENV: &str = "PIXTUOID_SOURCE";

/// POSIX single-quote a string so a shell treats it as one literal token: an
/// unquoted path containing spaces would split into multiple args and the hook
/// would never be found. On Windows, shell-running targets use
/// [`windows::windows_hook_command`] instead; Jcode's POSIX-like parser wants it there too.
pub(crate) fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The OS-correct hook `command` string for a shell-running CLI — the single OS
/// fork for that strategy.
///
/// - **Unix**: env-prefix form [`SOURCE_ENV`]`=<source> '<path>'`.
/// - **Windows**: [`windows::windows_hook_command`]'s.
///
/// `source` is a registered source name: `every_registered_source_name_is_a_plain_identifier`
/// pins it shell/cmd-safe, so it splices unquoted.
pub(crate) fn shell_hook_command(path: &str, source: &str) -> Result<String> {
    #[cfg(windows)]
    {
        windows::windows_hook_command(path, source)
    }
    #[cfg(unix)]
    {
        Ok(format!(
            "{SOURCE_ENV}={source} {}",
            shell_single_quote(path)
        ))
    }
}

/// Whether the shell `command` runs pixtuoid's shim, hand-written or not; one that only
/// names it, or hands it to another program, does not, and a renamed shim counts only
/// with the stamp. Each form a release wrote is read in its own shape.
pub(crate) fn invokes_shim(command: &str) -> bool {
    windows_form_runs_shim(command) || shell_form_runs_shim(command)
}

/// The Windows forms, [`windows_program`]'s two. Releases through v0.24.0 wrote a path
/// cmd couldn't take unquoted as its 8.3 alias, which `--source` and a registered name,
/// the shim's own argument contract, tell from any other program's.
fn windows_form_runs_shim(command: &str) -> bool {
    let command = command.trim_ascii_start();
    // Before `windows_program` drops the quotes: `sh` assigns only at an unquoted `=`
    // (<https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#tag_19_10_02>,
    // rule 7), and a first word quoted from its start is a string to PowerShell, as
    // `windows::windows_word` cites.
    if is_assignment(command) {
        return false;
    }
    let program = windows_program(command);
    is_shim(&program)
        || (is_short_alias(last_segment(&program))
            && command
                .split_ascii_whitespace()
                .skip_while(|w| *w != SOURCE_FLAG.trim())
                .nth(1)
                .is_some_and(|name| {
                    pixtuoid_core::source::registry::registered_source_names().any(|n| n == name)
                }))
}

/// The Unix forms ([`shell_hook_command`], Claude Code's bare name, Hermes's
/// `'<path>' --source hermes`) split as `/bin/sh` splits them
/// (<https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#tag_19_02>,
/// which `shell_words::split` implements,
/// <https://github.com/tmiasko/shell-words/blob/v1.1.1/src/lib.rs#L66-L72>; a command
/// it can't split is no such form): past any leading [assignments](is_assignment) the
/// program is the shim, or one of them is a `sh` assignment of the [`SOURCE_ENV`] stamp
/// only the shim reads, which also finds a shim renamed through
/// [`HOOK_OVERRIDE_ENV`](crate::install::io::HOOK_OVERRIDE_ENV) in a form that carries
/// the stamp.
fn shell_form_runs_shim(command: &str) -> bool {
    let Ok(words) = shell_words::split(command) else {
        return false;
    };
    for word in words {
        if word
            .split_once('=')
            .is_some_and(|(name, _)| name == SOURCE_ENV)
        {
            return true;
        }
        if !is_assignment(&word) {
            return is_shim(&word);
        }
    }
    false
}

/// Whether `text` starts with a variable assignment, in `sh` (`NAME=value`) or PowerShell
/// (`$env:NAME=value`, in any case,
/// <https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_environment_variables#use-the-variable-syntax>):
/// its value is no program. A name holds no whitespace, so only `text`'s first word can
/// be one, and a word or a whole command may be asked.
fn is_assignment(text: &str) -> bool {
    let Some((name, _)) = text.split_once('=') else {
        return false;
    };
    const POWERSHELL: &str = "$env:";
    let name = match name.split_at_checked(POWERSHELL.len()) {
        Some((scope, name)) if scope.eq_ignore_ascii_case(POWERSHELL) => name,
        _ => name,
    };
    is_env_name(name)
}

/// Whether `path`'s last segment is the shim's binary in any case, as Windows names
/// a file ("Do not assume case sensitivity",
/// <https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file#naming-conventions>), and as
/// the whole `command` of an exec-form entry is the program it spawns.
pub(crate) fn is_shim(path: &str) -> bool {
    let bin = crate::install::io::HOOK_BIN;
    let program = last_segment(path);
    program
        .get(..bin.len())
        .is_some_and(|stem| stem.eq_ignore_ascii_case(bin))
        && matches!(&program[bin.len()..], ext if ext.is_empty() || ext.eq_ignore_ascii_case(".exe"))
}

/// Whether `hook` is exec form: `args` makes its `command` the program itself, spawned
/// with no shell, to Claude Code
/// (<https://code.claude.com/docs/en/hooks#exec-form-and-shell-form>) and to Reasonix
/// (<https://github.com/esengine/DeepSeek-Reasonix/blob/v2.61.0/docs/PLUGIN_PACKAGES.md?plain=1#L377-L379>).
pub(crate) fn is_exec_form(hook: &Value) -> bool {
    hook.get("args").is_some_and(Value::is_array)
}

fn last_segment(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// A DOS 8.3 alias of an `.EXE`, `<stem>~<n>.EXE` in any case. The `~<n>` tail is my
/// opinion of the alias Windows generates: [MS-FSCC] 2.1.5.2.1 bounds only the name
/// (<https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fscc/18e63b13-ba43-4f5f-a5b7-11e871b71f14>),
/// and [MS-FSA] 2.1.5.1.1 leaves the alias's string to the implementation
/// (<https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fsa/498a5eeb-afc9-445f-99ed-a7e4b73c648b>).
fn is_short_alias(program: &str) -> bool {
    program
        .to_ascii_uppercase()
        .strip_suffix(".EXE")
        .and_then(|base| base.rsplit_once('~'))
        .is_some_and(|(stem, n)| !stem.is_empty() && n.parse::<u32>().is_ok())
}

fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_shape_a_release_wrote_invokes_the_shim_and_a_lookalike_does_not() {
        for ours in [
            "PIXTUOID_SOURCE=claude-code 'pixtuoid-hook'",
            "pixtuoid-hook",
            "PIXTUOID_SOURCE=reasonix '/Users/Jane Doe/bin/pixtuoid-hook'",
            "'/opt/bin/pixtuoid-hook' --source hermes",
            "PIXTUOID_SOURCE=antigravity '/opt/pixtuoid-hook' --hook-event Stop",
            r"C:\tools\pixtuoid-hook.exe --source claude-code",
            r#""C:\Program Files\pixtuoid\pixtuoid-hook.exe""#,
            r"c:\progra~1\pixtuo~1\pixtuo~12.exe --source codex",
            "PIXTUOID_SOURCE=codex '/opt/shims/pxhook'",
            r#""tools=local/pixtuoid-hook""#,
            r"C:\Users\O'Brien\.cargo\bin\pixtuoid-hook.exe --source codex",
            r" C:\Users\O'Brien\.cargo\bin\pixtuoid-hook.exe --source codex",
            r"C:\TOOLS\PIXTUOID-HOOK.EXE --source codex",
            r#"C":\Users\Jane Doe\bin\pixtuoid-hook.exe" --source codex"#,
        ] {
            assert!(invokes_shim(ours), "{ours}");
        }
        for theirs in [
            "notify-send done",
            "/opt/pixtuoid-hook-wrapper",
            "my-pixtuoid-hook",
            "echo pixtuoid-hook",
            "printf 'PIXTUOID_SOURCE=x'",
            "my-tool --hook /opt/bin/pixtuoid-hook",
            "'my tool' 'pixtuoid-hook' --source x",
            "FOO=1 echo PIXTUOID_SOURCE=x",
            "FOO=/opt/bin/pixtuoid-hook my-relay",
            r#"$env:X="C:\bin\pixtuoid-hook.exe" ; wrapper"#,
            r#"$Env:X="C:\bin\pixtuoid-hook.exe" ; wrapper"#,
            r#"$env:PIXTUOID_SOURCE="codex"; C:/tools/relay.exe"#,
            r"C:\PROGRA~1\PIXTUO~1\PIXTUO~2.EXE",
            r"C:\PIXTUO~.EXE --source codex",
            r"C:\PROGRA~1\PIXTUO~1\PIXTUO~2.EXE --source notasource",
            r"C:\tools\wrap.exe C:\bin\pixtuoid-hook.exe",
            r"C:\tools\wrap.exe .\bin\pixtuoid-hook.exe",
            r"C:\tools\wrap.exe %LOCALAPPDATA%\pixtuoid-hook.exe",
            r"C:\Users\Jane Doe\.cargo\bin\pixtuoid-hook.exe",
            r#"C":\my tools\wrap.exe" C:\bin\pixtuoid-hook.exe --source codex"#,
        ] {
            assert!(!invokes_shim(theirs), "{theirs}");
        }
    }

    #[test]
    fn quotes_plain_path() {
        assert_eq!(
            shell_single_quote("/opt/bin/pixtuoid-hook"),
            "'/opt/bin/pixtuoid-hook'"
        );
    }

    #[test]
    fn quotes_path_with_spaces() {
        assert_eq!(
            shell_single_quote("/Users/Jane Doe/bin/pixtuoid-hook"),
            "'/Users/Jane Doe/bin/pixtuoid-hook'"
        );
    }

    #[test]
    fn escapes_embedded_single_quote() {
        // '\'' is close, escaped literal, reopen — the string stays ONE token.
        assert_eq!(shell_single_quote("a'b"), r#"'a'\''b'"#);
    }

    // `verify::shell_shim_ref` must recover this byte-for-byte, or the on-disk shim
    // path can't be recovered → a false "shim binary missing" in `doctor` / the
    // Sources panel.
    #[test]
    fn quoting_round_trips_through_the_verify_reader() {
        use crate::install::verify::{ShimRef, shell_shim_ref};
        for p in [
            "/opt/bin/pixtuoid-hook",
            "/Users/Jane Doe/bin/pixtuoid-hook",
            "/opt/it's mine/pixtuoid-hook",
            "/a'b'c/pixtuoid-hook",
            "/weird; path,&(x)/pixtuoid-hook",
            r"/opt/a\b/pixtuoid-hook",
        ] {
            assert_eq!(
                shell_shim_ref(&shell_single_quote(p)),
                ShimRef::Absolute(p.into()),
                "shell_single_quote → shell_shim_ref drifted for {p:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn valid_source_keeps_the_env_prefix_form_byte_for_byte() {
        assert_eq!(
            shell_hook_command("/opt/bin/pixtuoid-hook", "codex").unwrap(),
            "PIXTUOID_SOURCE=codex '/opt/bin/pixtuoid-hook'"
        );
        assert_eq!(
            shell_hook_command("/opt/bin/pixtuoid-hook", "claude-code").unwrap(),
            "PIXTUOID_SOURCE=claude-code '/opt/bin/pixtuoid-hook'"
        );
    }
}

#[cfg(test)]
mod parity {
    use super::{EVENT_FLAG, SOURCE_ENV, SOURCE_FLAG};

    /// The hook writers splice the source name unquoted into a shell or cmd.exe
    /// command line.
    #[test]
    fn every_registered_source_name_is_a_plain_identifier() {
        for name in pixtuoid_core::source::registry::registered_source_names() {
            assert!(
                !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')),
                "{name:?} is no safe command-line token"
            );
        }
    }

    /// Its stamps are pinned by `each_key_the_shim_stamps_is_the_one_core_reads`.
    #[test]
    fn the_shim_reads_every_token_its_writers_spell() {
        let shim = include_str!("../../../../pixtuoid-hook/src/main.rs");
        for token in [SOURCE_FLAG, EVENT_FLAG, SOURCE_ENV] {
            let bare = format!("\"{}\"", token.trim());
            assert!(shim.contains(&bare), "the shim reads no {bare}");
        }
    }
}
