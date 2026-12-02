//! Windows half of the shell-hook-command quoting primitives.
//!
//! The cmd-safety decision core is compiled on every OS — with the 8.3 resolver
//! injected — so every branch unit-tests without the Win32 FFI. Only the FFI
//! itself and the entry point that wires it in are `#[cfg(windows)]`.

use anyhow::Result;

/// What cmd.exe's parser reads as other than a literal in the UNQUOTED hook string:
/// - the token delimiters (space, tab, VT, FF, `;`, `,`, `=`) split it, LF and
///   Ctrl-Z end the command, and CR is dropped (<https://stackoverflow.com/a/4095133>,
///   phases 0 and 2, which its command-line parser shares);
/// - `"` `&` `|` `<` `>` `(` `)` `^` `%` transform the line
///   (<https://learn.microsoft.com/en-us/archive/blogs/twistylittlepassagesallalike/everyone-quotes-command-line-arguments-the-wrong-way>);
/// - `!` expands a variable, an unpaired one dropped, under delayed expansion
///   (the first source, phase 5). Microsoft documents only `/v:on` turning that on
///   (<https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/cmd#parameters>),
///   but the first source has a fresh `cmd /C` start with it "dependent on the
///   registry setting" (phase 7, `FOR /F`).
///
/// No Win32 name holds `"` `<` `>` `|` or a control character
/// (<https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file#naming-conventions>),
/// but the string can name a missing file
/// ([`HOOK_OVERRIDE_ENV`](crate::install::io::HOOK_OVERRIDE_ENV)), which has no 8.3
/// form, so only this guard keeps those out of a written command.
///
/// Left out, though cmd's quoting rule names them
/// (<https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/cmd#remarks>):
/// - `~`: every 8.3 alias holds one;
/// - `+` `[` `]`: they end an internal command's name (the first source above,
///   phase 7.1), and a drive- or UNC-rooted path never starts with one;
/// - `'` `{` `}` `` ` ``: no metacharacter to the parser, per the first two sources.
///
/// Also left out of the parser model's specials: `@`, special only as a command's
/// first character, which no hook path starts with; and `<0xFF>`, a byte whose
/// UTF-16 unit on a `cmd /C` line is unverified, while both candidates (U+00A0,
/// U+00FF) are legal in a name.
const CMD_UNSAFE: &[char] = &[
    ' ', '\t', '\x0B', '\x0C', ';', ',', '=', '\n', '\x1A', '\r', '"', '&', '|', '<', '>', '(',
    ')', '^', '%', '!',
];

#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "only the Windows installer calls it off test")
)]
fn first_cmd_unsafe_char(p: &str) -> Option<char> {
    p.chars().find(|c| CMD_UNSAFE.contains(c))
}

/// The BARE Windows hook `command` for a CLI whose hook runner shells via
/// `cmd.exe /C`. Form: `<path> --source <name>` — the source
/// rides as a flag because cmd.exe has no `VAR=value cmd` env-prefix. The path is
/// UNQUOTED because a quoted one can't survive `cmd /C` (the host's argv-quoting
/// escapes `"`→`\"`, which cmd then mangles), so cmd PARSES the path and any
/// cmd-special char in it would truncate or inject — hence the 8.3 substitution.
/// `source` is a registered source name: `every_registered_source_name_is_a_plain_identifier`
/// pins it shell/cmd-safe, so it splices unquoted.
#[cfg(windows)]
pub(super) fn windows_bare_hook_command(resolved_path: &str, source: &str) -> Result<String> {
    resolve_windows_command(resolved_path, source, short_path_windows)
}

#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "only the Windows installer calls it off test")
)]
fn resolve_windows_command(
    path: &str,
    source: &str,
    short_path: impl FnOnce(&str) -> Option<String>,
) -> Result<String> {
    let Some(bad) = first_cmd_unsafe_char(path) else {
        return Ok(format!("{path}{}{source}", super::SOURCE_FLAG));
    };
    // The short form can keep a metacharacter (`windows_short_path`).
    let short = short_path(path);
    let kept = match short.as_deref().map(|s| (s, first_cmd_unsafe_char(s))) {
        Some((s, None)) => return Ok(format!("{s}{}{source}", super::SOURCE_FLAG)),
        Some((_, Some(c))) => c,
        None => bad,
    };
    let shown = crate::display_path(std::path::Path::new(path));
    anyhow::bail!(
        "pixtuoid-hook is at a path containing {bad:?} ({shown}) that the cmd.exe /C hook \
         runner can't safely invoke, and no DOS 8.3 short form of it is free of {kept:?} \
         (the volume may keep no 8.3 names, or the component already fits 8.3). \
         Install pixtuoid to a path of ordinary characters (e.g. %USERPROFILE%\\.cargo\\bin \
         or the npm global prefix) and reconnect the target in pixtuoid's Sources panel. \
         (Tracking: #195.)"
    );
}

#[cfg(windows)]
pub(super) fn short_path_windows(long: &str) -> Option<String> {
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

    #[test]
    fn windows_command_is_bare_for_a_clean_path() {
        let c = resolve_windows_command(r"C:\tools\pixtuoid-hook.exe", "codex", |_| {
            panic!("short_path must NOT be called for a clean path")
        });
        assert_eq!(c.unwrap(), r"C:\tools\pixtuoid-hook.exe --source codex");
    }

    #[test]
    fn a_bare_command_reads_back_as_the_shim_whatever_non_ascii_space_its_path_holds() {
        use crate::install::verify::{ShimRef, shell_shim_ref};
        for space in ['\u{3000}', '\u{A0}'] {
            let path = &format!(r"C:\Users\Jo{space}'JD'\pixtuoid-hook.exe");
            let c =
                resolve_windows_command(path, "codex", |_| panic!("{path:?} is cmd-safe")).unwrap();
            assert!(super::super::invokes_shim(&c), "{c:?}");
            assert_eq!(shell_shim_ref(&c), ShimRef::Absolute(path.into()), "{c:?}");
        }
    }

    #[test]
    fn windows_command_uses_8dot3_short_form_when_path_has_a_space() {
        let c =
            resolve_windows_command(r"C:\Program Files\x\pixtuoid-hook.exe", "reasonix", |_| {
                Some(r"C:\PROGRA~1\x\PIXTUO~1.EXE".to_string())
            });
        let c = c.unwrap();
        assert_eq!(c, r"C:\PROGRA~1\x\PIXTUO~1.EXE --source reasonix");
        assert!(super::super::invokes_shim(&c), "{c}");
    }

    #[test]
    fn windows_command_rejects_when_8dot3_is_unavailable() {
        // 8.3 disabled → resolver returns the long (still-unsafe) path → reject.
        let long = resolve_windows_command(r"C:\Program Files\x\h.exe", "codex", |p| {
            Some(p.to_string())
        });
        assert!(long.is_err());
        let none = resolve_windows_command(r"C:\a&b\h.exe", "codex", |_| None);
        let err = none.unwrap_err().to_string();
        assert!(
            err.contains("cmd.exe") && err.contains("ordinary characters"),
            "reject message must stay actionable: {err}"
        );
    }

    #[test]
    fn a_short_form_that_keeps_its_metachar_is_rejected_naming_both_causes() {
        // `a&b` already fits 8.3, so GetShortPathNameW hands it back unchanged
        // even where the volume generates 8.3 names.
        let err = resolve_windows_command(r"C:\a&b\h.exe", "codex", |p| Some(p.to_string()))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("keep no 8.3 names") && err.contains("already fits 8.3"),
            "{err}"
        );
    }

    #[test]
    fn the_refusal_names_the_character_the_short_form_keeps() {
        let err = resolve_windows_command(r"C:\Users\John Smith\R&D\h.exe", "codex", |_| {
            Some(r"C:\Users\JOHNSM~1\R&D\h.exe".to_string())
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("free of '&'"), "{err}");
    }

    #[test]
    fn a_refusal_quotes_the_path_without_terminal_unsafe_chars() {
        let path = "C:\\tools\\a\nb\x1b[2J\u{202E}\\pixtuoid-hook.exe";
        let err = resolve_windows_command(path, "codex", |_| None)
            .unwrap_err()
            .to_string();
        assert!(
            !err.chars()
                .any(pixtuoid_core::source::decoder::is_terminal_unsafe),
            "{err:?}"
        );
        assert!(err.contains(r"C:\tools\ab[2J\pixtuoid-hook.exe"), "{err:?}");
    }

    #[test]
    fn windows_command_substitutes_or_rejects_every_cmd_unsafe_char() {
        // Spelled out, not read from `CMD_UNSAFE`, so a char dropped there fails
        // here.
        for c in [
            ' ', '\t', '\x0B', '\x0C', ';', ',', '=', '\n', '\x1A', '\r', '"', '&', '|', '<', '>',
            '(', ')', '^', '%', '!',
        ] {
            let path = &format!(r"C:\tools\a{c}b\pixtuoid-hook.exe");
            let short = resolve_windows_command(path, "codex", |_| {
                Some(r"C:\TOOLS\SHORT~1\PIXTUO~1.EXE".to_string())
            });
            assert_eq!(
                short.unwrap(),
                r"C:\TOOLS\SHORT~1\PIXTUO~1.EXE --source codex",
                "{path:?} must substitute the 8.3 short name"
            );
            let rejected = resolve_windows_command(path, "codex", |_| None);
            assert!(
                rejected.is_err(),
                "{path:?} must reject, never write a silently-truncating bare form"
            );
        }
    }

    // With 8.3 disabled the API returns the long path — still `Some` — so this can
    // only pin that the two-call length-then-fill pattern doesn't mis-size.
    #[cfg(windows)]
    #[test]
    fn short_path_windows_resolves_an_existing_dir() {
        let tmp = std::env::temp_dir();
        let got = short_path_windows(&tmp.to_string_lossy());
        assert!(
            got.is_some_and(|s| !s.is_empty()),
            "GetShortPathNameW must resolve an existing dir to a non-empty path"
        );
    }
}
