//! CPython's path expansion, for a CLI on Python that expands a path it reads,
//! in the flavour `windows` picks (`ntpath`, else `posixpath`), so both run on
//! any host. `var` reads a variable as `std::env::var_os` does.

use std::ffi::OsString;
use std::path::PathBuf;

/// `os.path.expandvars(path)` (CPython 3.14.8's `Lib/posixpath.py:287-333`,
/// `Lib/ntpath.py:405-467`): the `$NAME` and `${NAME}` references in `path` —
/// and on Windows `%NAME%`, `%%`, `$$` and single-quoted runs — replaced, and an
/// unknown or unterminated reference left as written. A variable whose value is
/// not UTF-8 stays as its reference.
pub(crate) fn expandvars(
    path: &str,
    windows: bool,
    var: &dyn Fn(&str) -> Option<OsString>,
) -> String {
    let specials: &[char] = if windows { &['$', '%', '\''] } else { &['$'] };
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(at) = rest.find(specials) {
        out.push_str(&rest[..at]);
        let here = &rest[at..];
        let after = &here[1..];
        // The reference's length, and what replaces it.
        let (len, value) = match here.as_bytes()[0] {
            b'\'' => (after.find('\'').map_or(here.len(), |c| c + 2), None),
            b'%' => match after.find('%') {
                Some(0) => (2, Some("%".to_owned())),
                Some(c) => (c + 2, text(var, &after[..c])),
                None => (here.len(), None),
            },
            _ if windows && after.starts_with('$') => (2, Some("$".to_owned())),
            _ => match after.strip_prefix('{') {
                Some(body) => match body.find('}') {
                    Some(c) => (c + 3, text(var, &body[..c])),
                    None => (here.len(), None),
                },
                None => {
                    let name = after
                        .bytes()
                        .take_while(|&b| {
                            b.is_ascii_alphanumeric() || b == b'_' || (windows && b == b'-')
                        })
                        .count();
                    (
                        name + 1,
                        (name > 0).then(|| text(var, &after[..name])).flatten(),
                    )
                }
            },
        };
        out.push_str(value.as_deref().unwrap_or(&here[..len]));
        rest = &here[len..];
    }
    out.push_str(rest);
    out
}

/// `os.path.expanduser(path)` (CPython 3.14.8's `Lib/posixpath.py:229-280`,
/// `Lib/ntpath.py:345-389`). On Unix a `~user` stays as written, where Python
/// asks the passwd database.
pub(crate) fn expanduser(
    path: &str,
    windows: bool,
    var: &dyn Fn(&str) -> Option<OsString>,
) -> PathBuf {
    let Some(tail) = path.strip_prefix('~') else {
        return path.into();
    };
    let (user, rest) = tail.split_at(
        tail.find(|c| c == '/' || (windows && c == '\\'))
            .unwrap_or(tail.len()),
    );
    let Some(home) = home(windows, var) else {
        return path.into();
    };
    let home = match (user, windows) {
        ("", _) => home.into_os_string(),
        (_, true) => match nt_user_home(home, user, text(var, "USERNAME").as_deref()) {
            Some(home) => home,
            None => return path.into(),
        },
        (_, false) => return path.into(),
    };
    let mut out = home;
    out.push(rest);
    out.into()
}

const USERPROFILE: &str = "USERPROFILE";
const HOMEPATH: &str = "HOMEPATH";
const HOME: &str = "HOME";

/// `Path.home()`, `os.path.expanduser("~")`
/// (`Lib/pathlib/__init__.py:1256-1262` at v3.14.8): `USERPROFILE`, else
/// `HOMEDRIVE` + `HOMEPATH`, on Windows; `HOME` elsewhere, `/` when it is empty,
/// and `None` with no `HOME`, where Python asks the passwd database.
pub(crate) fn home(windows: bool, var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if windows {
        if let Some(profile) = var(USERPROFILE) {
            return Some(profile.into());
        }
        let path = var(HOMEPATH)?;
        let mut home = var("HOMEDRIVE").unwrap_or_default();
        home.push(path);
        return Some(home.into());
    }
    let home = var(HOME)?;
    Some(if home.is_empty() {
        "/".into()
    } else {
        home.into()
    })
}

/// The variables [`home`] resolves from in its `windows` flavour, any one
/// enough: `HOMEDRIVE` only prefixes `HOMEPATH`.
pub(crate) fn home_inputs(windows: bool) -> &'static [&'static str] {
    if windows {
        &[USERPROFILE, HOMEPATH]
    } else {
        &[HOME]
    }
}

/// `ntpath.expanduser`'s guess at `user`'s home (`Lib/ntpath.py:370-384` at
/// v3.14.8): the `current` user's own `home`, else the profile beside it when
/// `home` is named for `current`.
fn nt_user_home(home: PathBuf, user: &str, current: Option<&str>) -> Option<OsString> {
    if current == Some(user) {
        return Some(home.into_os_string());
    }
    let home = home.to_str()?;
    let is_sep = |c: char| c == '\\' || c == '/';
    // The drive and root `dirname` keeps whole. A UNC share stays in `rest`, where
    // the split lands as `ntpath`'s unless `home` is the share itself.
    let root = match home.as_bytes() {
        [_, b':', sep, ..] if is_sep(char::from(*sep)) => 3,
        [_, b':', ..] => 2,
        [sep, ..] if is_sep(char::from(*sep)) => 1,
        _ => 0,
    };
    let (root, rest) = home.split_at(root);
    let (head, name) = rest.split_at(rest.rfind(is_sep).map_or(0, |at| at + 1));
    if Some(name) != current {
        return None;
    }
    let head = head.trim_end_matches(is_sep);
    let sep = if head.is_empty() { "" } else { "\\" };
    Some(format!("{root}{head}{sep}{user}").into())
}

/// `name`'s value as text; an empty name, `${}`'s, names none.
fn text(var: &dyn Fn(&str) -> Option<OsString>, name: &str) -> Option<String> {
    var(name)
        .filter(|_| !name.is_empty())
        .and_then(|v| v.into_string().ok())
}

/// Each variable an env map names, as `std::env::var_os` would hand it over.
#[cfg(test)]
pub(crate) fn test_env<'a>(
    pairs: &'a [(&'a str, &'a str)],
) -> impl Fn(&str) -> Option<OsString> + 'a {
    move |name| {
        pairs
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| OsString::from(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each case's expected value is CPython 3.14.8's `posixpath.expandvars(raw)`
    /// under the same environment.
    #[test]
    fn expandvars_matches_posixpath() {
        let var = test_env(&[("A", "/srv/a")]);
        for (raw, want) in [
            ("$A/h", "/srv/a/h"),
            ("${A}/h", "/srv/a/h"),
            ("$NOPE/h", "$NOPE/h"),
            ("${A/h", "${A/h"),
            ("${}/h", "${}/h"),
            ("a$/h", "a$/h"),
            ("$A-B/h", "/srv/a-B/h"),
            ("%A%/h", "%A%/h"),
        ] {
            assert_eq!(expandvars(raw, false, &var), want, "{raw}");
        }
    }

    /// As above, against CPython 3.14.8's `ntpath`, which also reads `%NAME%`,
    /// takes `-` in a `$NAME`, escapes `%%` and `$$`, and expands nothing in quotes.
    #[test]
    fn expandvars_matches_ntpath() {
        let var = test_env(&[("A", r"D:\a"), ("A-B", r"D:\ab")]);
        for (raw, want) in [
            (r"%A%\h", r"D:\a\h"),
            (r"$A\h", r"D:\a\h"),
            (r"${A}\h", r"D:\a\h"),
            (r"%NOPE%\h", r"%NOPE%\h"),
            (r"%NOPE\h", r"%NOPE\h"),
            (r"100%%\h", r"100%\h"),
            ("a$$b", "a$b"),
            (r"'$A'\h", r"'$A'\h"),
            (r"$A-B\h", r"D:\ab\h"),
        ] {
            assert_eq!(expandvars(raw, true, &var), want, "{raw}");
        }
    }

    /// Only a leading `~` alone is the user's home; a `~user`, and a `~` with no
    /// `HOME`, need the passwd database this mirror doesn't read, so they stay as
    /// written.
    #[test]
    fn expanduser_matches_posixpath() {
        let with = |home: &str, raw: &str| expanduser(raw, false, &test_env(&[("HOME", home)]));
        assert_eq!(with("/home/u", "~/h"), PathBuf::from("/home/u/h"));
        assert_eq!(with("/home/u/", "~"), PathBuf::from("/home/u"));
        assert_eq!(with("", "~"), PathBuf::from("/"));
        assert_eq!(with("", "~/h"), PathBuf::from("/h"));
        assert_eq!(with("/home/u", "/x/~/h"), PathBuf::from("/x/~/h"));
        assert_eq!(with("/home/u", "~ada/h"), PathBuf::from("~ada/h"));
        assert_eq!(
            expanduser("~/h", false, &test_env(&[])),
            PathBuf::from("~/h")
        );
    }

    #[test]
    fn expanduser_matches_ntpath() {
        let got = |raw: &str, vars: &[(&str, &str)]| expanduser(raw, true, &test_env(vars));
        let profile = [("USERPROFILE", r"C:\Users\ada"), ("USERNAME", "ada")];
        assert_eq!(got(r"~\h", &profile), PathBuf::from(r"C:\Users\ada\h"));
        assert_eq!(got("~/h", &profile), PathBuf::from(r"C:\Users\ada/h"));
        assert_eq!(
            got(r"~\h", &[("HOMEDRIVE", "C:"), ("HOMEPATH", r"\Users\ada")]),
            PathBuf::from(r"C:\Users\ada\h"),
            "with no USERPROFILE, HOMEDRIVE + HOMEPATH"
        );
        assert_eq!(got(r"~\h", &[]), PathBuf::from(r"~\h"));
        for (raw, vars, want) in [
            (r"~bob\h", &profile, r"C:\Users\bob\h"),
            (r"~ada\h", &profile, r"C:\Users\ada\h"),
            (
                r"~bob\h",
                &[("USERPROFILE", r"C:\ada"), ("USERNAME", "ada")],
                r"C:\bob\h",
            ),
            (
                r"~bob\h",
                &[("USERPROFILE", r"\\srv\share\ada"), ("USERNAME", "ada")],
                r"\\srv\share\bob\h",
            ),
            (
                r"~bob\h",
                &[("USERPROFILE", r"C:\Users\ada"), ("USERNAME", "zed")],
                r"~bob\h",
            ),
        ] {
            assert_eq!(got(raw, vars), PathBuf::from(want), "{raw} {vars:?}");
        }
    }
}
