//! The Windows form of a shell-run hook `command`, compiled on every OS since a config
//! synced from Windows is read there too, and the 8.3 lookup, which can't be.

use anyhow::Result;

/// The Windows hook `command`, `<path> --source <name>`. The source rides a flag, since the
/// env prefix that the Unix form puts it in is POSIX shell syntax
/// (<https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#tag_19_09_01>).
pub(super) fn windows_hook_command(path: &str, source: &str) -> Result<String> {
    Ok(format!(
        "{}{}{source}",
        windows_word(path)?,
        super::SOURCE_FLAG
    ))
}

/// Whether `command` is what [`windows_hook_command`] writes for `source`, or what releases
/// through v0.24.0 did, always unquoted. The whole of it is compared because no part is
/// pixtuoid's alone: a shim can be renamed, and another program can take the flag, as the
/// bridge that `kimi`'s `is_managed_command` cites does.
pub(crate) fn is_windows_hook_command(command: &str, source: &str) -> bool {
    let path = windows_program(command);
    let bare = format!("{path}{}{source}", super::SOURCE_FLAG);
    is_absolute(&path)
        && (command == bare
            || windows_hook_command(&path, source).is_ok_and(|written| command == written))
}

/// Whether `path` starts at a drive's root or a network share. `Path::is_absolute` goes by
/// the rules of the OS it runs on
/// (<https://doc.rust-lang.org/1.100.0/std/path/struct.Path.html#method.is_absolute>).
fn is_absolute(path: &str) -> bool {
    match path.as_bytes() {
        [b'\\' | b'/', b'\\' | b'/', ..] => true,
        [drive, b':', b'\\' | b'/', ..] => drive.is_ascii_alphabetic(),
        _ => false,
    }
}

/// `path` as the program of a Windows hook `command`: bare where it [`reads_literally`],
/// else `C":\Users\Jane Doe\pixtuoid-hook.exe"`, one spelling because a host's shell may
/// be cmd or PowerShell (`host_shells` in the tests).
///
/// - The quote opens after the first character. A line that starts with one can lose it,
///   and its last, to `cmd /c`
///   (<https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/cmd#remarks>),
///   and is a string to PowerShell, not a command
///   (<https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.core/about/about_operators#call-operator->).
/// - Quotes don't stop cmd expanding a `%NAME%` that is set, or taking any `!` as syntax
///   where the registry turns delayed expansion on
///   (<https://stackoverflow.com/a/4095133>, phases 1, 5 and 7): the accepted residual.
/// - A `$` needs nothing: PowerShell expands none in a command's name
///   (<https://github.com/PowerShell/PowerShell/blob/v7.7.1/src/System.Management.Automation/engine/parser/Parser.cs#L6363>).
///   A backtick, a curly double quote and an unclosed `$(` or `${` are still syntax to it
///   (<https://github.com/PowerShell/PowerShell/blob/v7.7.1/src/System.Management.Automation/engine/parser/tokenizer.cs#L2362-L2541>,
///   <https://github.com/PowerShell/PowerShell/blob/v7.7.1/src/System.Management.Automation/engine/parser/tokenizer.cs#L2956-L2960>,
///   <https://github.com/PowerShell/PowerShell/blob/v7.7.1/src/System.Management.Automation/engine/parser/CharTraits.cs#L276-L281>),
///   and cmd would take any escape of one as part of the path.
pub(crate) fn windows_word(path: &str) -> Result<String> {
    refuse_unnameable(path)?;
    let mut rest = path.chars();
    Ok(match rest.next() {
        Some(first) if !path.chars().all(reads_literally) => {
            format!("{first}\"{}\"", rest.as_str())
        }
        _ => path.to_string(),
    })
}

/// Refuse a `path` that holds a `"` or a control character, which no Windows file
/// name can
/// (<https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file#naming-conventions>)
/// but an override can: cmd's `set PIXTUOID_HOOK="C:\..."` keeps its quotes
/// (<https://ss64.com/nt/set.html>). One would end [`windows_word`]'s quoted path or
/// the line, and a path that starts with a quote is relative.
pub(crate) fn refuse_unnameable(path: &str) -> Result<()> {
    if let Some(bad) = path.chars().find(|c| matches!(c, '"' | '\0'..='\x1F')) {
        anyhow::bail!(
            "the hook binary path {} contains {bad:?}, which no Windows file name can; \
             check {}",
            crate::display_path(std::path::Path::new(path)),
            crate::install::io::HOOK_OVERRIDE_ENV
        );
    }
    Ok(())
}

/// Whether cmd and PowerShell both take `c` as itself inside an unquoted path. An
/// allowlist, as `shlex.quote`'s is
/// (<https://github.com/python/cpython/blob/v3.14.0/Lib/shlex.py#L320-L334>), since the
/// two shells' special characters differ. It holds what an ordinary install's path is made
/// of, npm's `@pixtuoid` and an 8.3 name's `~` included: Codex asks its user to trust a
/// hook again once its command changes
/// (<https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/hooks/src/engine/discovery.rs#L1138-L1142>).
fn reads_literally(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '\\' | '~' | '@')
}

/// The program a Windows `command` names: its first word, which only ASCII whitespace
/// outside quotes ends, without the quotes. It reads what [`windows_hook_command`] writes
/// and what releases through v0.24.0 did, always unquoted.
pub(crate) fn windows_program(command: &str) -> String {
    let mut quoted = false;
    command
        .chars()
        .take_while(|c| {
            quoted ^= *c == '"';
            quoted || !c.is_ascii_whitespace()
        })
        .filter(|c| *c != '"')
        .collect()
}

/// The DOS 8.3 short form of an existing path, `None` when the call fails. It
/// can keep a metacharacter: a component with no short name comes back long,
/// and one that already fits 8.3 is its own short name
/// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getshortpathnamew#remarks>;
/// [MS-FSCC] 2.1.5.2.1 bars only space, a second `.`, non-ASCII and length,
/// <https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fscc/18e63b13-ba43-4f5f-a5b7-11e871b71f14>).
/// So every consumer re-checks it.
#[cfg(windows)]
pub(crate) fn windows_short_path(long: &str) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

    let wide: Vec<u16> = std::ffi::OsStr::new(long)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: `wide` is a valid NUL-terminated UTF-16 string. Passing a null
    // out-buffer with length 0 is the documented "return required size (incl. NUL)"
    // probe; it writes nothing and returns 0 on failure.
    let needed = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    if needed == 0 {
        return None;
    }
    let mut buf = vec![0u16; needed as usize];
    // SAFETY: `buf` has `needed` u16 slots; the API writes at most `needed-1` chars
    // plus a NUL and returns the count written (excl. NUL), or 0 on failure.
    let written = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), needed) };
    if written == 0 || written >= needed {
        return None;
    }
    String::from_utf16(&buf[..written as usize]).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::hook_cmd::{EVENT_FLAG, invokes_shim};
    use crate::install::verify::{ShimRef, shell_shim_ref};

    #[test]
    fn a_path_no_windows_file_can_have_is_refused_by_the_setting_that_gave_it() {
        for bad in [r#""C:\Jane Doe\pixtuoid-hook.exe""#, "C:\\a\n\\hook.exe"] {
            let refused = refuse_unnameable(bad).unwrap_err().to_string();
            assert!(refused.contains("PIXTUOID_HOOK"), "{refused}");
        }
        refuse_unnameable(r"C:\Jane Doe\pixtuoid-hook.exe").unwrap();
    }

    #[test]
    fn a_path_stays_bare_unless_a_shell_could_read_into_it() {
        for bare in [
            r"C:\tools\h.exe",
            r"C:\npm\node_modules\@pixtuoid\cli-win32-x64\h.exe",
            r"C:\Users\JANEDO~1\h.exe",
            r"C:\Users\José王\h.exe",
            r"\\srv\share\h.exe",
        ] {
            assert_eq!(windows_word(bare).unwrap(), bare);
        }
        for (path, word) in [
            (r"C:\Files (x86)\h.exe", r#"C":\Files (x86)\h.exe""#),
            (r"C:\O'Brien\h.exe", r#"C":\O'Brien\h.exe""#),
            (r"C:\100%\h.exe", r#"C":\100%\h.exe""#),
            (r"C:/tools/h.exe", r#"C":/tools/h.exe""#),
            (r"\\srv\a b\h.exe", r#"\"\srv\a b\h.exe""#),
        ] {
            assert_eq!(windows_word(path).unwrap(), word);
        }
    }

    #[test]
    fn a_written_command_gives_back_its_path_and_invokes_the_shim() {
        for dir in [
            "tools",
            "Jane Doe",
            "Files (x86) & more",
            "100% %PATH%",
            "Bob's 'JD' O'Brien",
            "my --source dir",
            "Jo\u{3000}\u{A0}Do",
            "Dev 'new' #2",
            "Jos\u{C3}\u{81}",
        ] {
            let path = format!(r"C:\{dir}\pixtuoid-hook.exe");
            let command = windows_hook_command(&path, "codewhale").unwrap();
            for command in [format!("{command}{EVENT_FLAG}session_start"), command] {
                assert_eq!(
                    shell_shim_ref(&command),
                    ShimRef::Absolute(path.clone().into()),
                    "{command}"
                );
                assert!(invokes_shim(&command), "{command}");
            }
        }
    }

    #[test]
    fn a_path_no_windows_file_can_have_is_refused_without_terminal_unsafe_chars() {
        for bad in ['"', '\n', '\r', '\x1A', '\x1B'] {
            let err = windows_hook_command(&format!("C:\\a{bad}\u{202E}b\\h.exe"), "codex")
                .unwrap_err()
                .to_string();
            assert!(
                !err.chars()
                    .any(pixtuoid_core::source::decoder::is_terminal_unsafe),
                "{err:?}"
            );
        }
    }

    /// `command` as each host runs it on Windows.
    #[cfg(windows)]
    fn host_shells(command: &str) -> Vec<(&'static str, std::process::Command)> {
        use std::os::windows::process::CommandExt;
        let cmd = |line: String| {
            let mut shell = std::process::Command::new("cmd.exe");
            shell.raw_arg(line);
            shell
        };
        // Codex runs its own PowerShell, or cmd where it has none
        // (<https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/hooks/src/engine/command_runner.rs#L459-L522>,
        // <https://github.com/openai/codex/blob/rust-v0.180.0/codex-rs/shell-command/src/shell_detect.rs#L418-L431>);
        // grok's PowerShell line lacks only the exit-code tail
        // (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-config/src/shell.rs#L276-L295>).
        let powershell = |program: &str| {
            let mut shell = std::process::Command::new(program);
            shell.args(["-NoProfile", "-Command"]).arg(format!(
                "{command}\nif ($?) {{ exit 0 }}\nif ($LASTEXITCODE) {{ exit $LASTEXITCODE }}\nexit 1"
            ));
            shell
        };
        vec![
            // <https://github.com/esengine/DeepSeek-Reasonix/blob/v2.61.0/internal/ext/hook/windows_compat.go#L111-L113>,
            // and Node's for Kimi's `shell: true`
            // (<https://github.com/MoonshotAI/kimi-code/blob/@moonshot-ai/kimi-code@2.11.0/packages/agent-core-v2/src/features/externalHooks/internal/runHook.ts#L53-L54>,
            // <https://github.com/nodejs/node/blob/v24.12.0/lib/child_process.js#L661-L662>).
            ("Reasonix, Kimi", cmd(format!("/d /s /c \"{command}\""))),
            // <https://github.com/codewhale-hq/Codewhale/blob/v0.10.5/crates/engine/src/hooks/executor.rs#L1650-L1656>;
            // agy passes the command to cmd "exactly as written"
            // (<https://github.com/google-antigravity/antigravity-cli/blob/main/CHANGELOG.md>, 1.5.8).
            ("CodeWhale, agy", cmd(format!("/C {command}"))),
            ("Codex, cmd", cmd(format!("/c \"{command}\""))),
            ("Codex, Windows PowerShell", powershell("powershell.exe")),
            ("Codex, PowerShell", powershell("pwsh.exe")),
        ]
    }

    #[cfg(windows)]
    #[test]
    fn every_host_shell_runs_the_shim_a_command_names_with_its_source() {
        // This test binary stands in for the shim: libtest doesn't know `--source`, so it
        // exits with its `ERROR_EXIT_CODE`
        // (<https://github.com/rust-lang/rust/blob/1.100.1/library/test/src/lib.rs#L89-L107>).
        const RAN: Option<i32> = Some(101);
        let exe = std::env::current_exe().unwrap();
        let root = tempfile::tempdir().unwrap();
        let mut dead = Vec::new();
        for dir in [
            "@José王~1",
            "Jane Doe",
            "Files (x86) & 100%",
            "O'Brien $HOME;,=^",
        ] {
            let dir = root.path().join(dir);
            std::fs::create_dir(&dir).unwrap();
            let shim = dir.join(crate::install::io::hook_sibling_name());
            std::fs::copy(&exe, &shim).unwrap();
            let shim = shim.to_str().unwrap();
            for path in [shim.to_string(), shim.replace('\\', "/")] {
                let command = windows_hook_command(&path, "codex").unwrap();
                for (host, mut shell) in host_shells(&command) {
                    let out = shell.output().unwrap();
                    if out.status.code() != RAN {
                        dead.push(format!(
                            "{host}: {command}\n  {:?} {}",
                            out.status.code(),
                            String::from_utf8_lossy(&out.stderr)
                        ));
                    }
                }
            }
        }
        assert!(dead.is_empty(), "{}", dead.join("\n"));
    }

    // With 8.3 disabled the API returns the long path — still `Some` — so this can
    // only pin that the two-call length-then-fill pattern doesn't mis-size.
    #[cfg(windows)]
    #[test]
    fn windows_short_path_resolves_an_existing_dir() {
        let tmp = std::env::temp_dir();
        let got = windows_short_path(&tmp.to_string_lossy());
        assert!(
            got.is_some_and(|s| !s.is_empty()),
            "GetShortPathNameW must resolve an existing dir to a non-empty path"
        );
    }
}
