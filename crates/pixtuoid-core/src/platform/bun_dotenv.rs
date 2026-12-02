//! Bun's `.env` rules, for a CLI on Bun that reads its own `.env` files: the
//! dotenv grammar, and how env var names compare.

use std::borrow::Cow;

/// How env var names compare. Windows' are case-insensitive, and Bun follows
/// it both in its dotenv
/// [map](https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/dotenv/env_loader.rs#L1310-L1317)
/// and in `process.env`, which
/// [`Bun.env` is](https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/jsc/bindings/BunObject.cpp#L104-L111)
/// ([its proxy upper-cases every key](https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/js/builtins/ProcessObjectInternals.ts#L483-L519)).
#[derive(Clone, Copy)]
pub(crate) enum EnvNameCase {
    Exact,
    /// ASCII is enough: every name compared passed Bun's ASCII key charset.
    AsciiCaseInsensitive,
}

impl EnvNameCase {
    pub(crate) const HOST: Self = if cfg!(windows) {
        Self::AsciiCaseInsensitive
    } else {
        Self::Exact
    };

    /// The form two names that compare equal share.
    pub(crate) fn fold(self, name: &str) -> Cow<'_, str> {
        match self {
            Self::Exact => Cow::Borrowed(name),
            Self::AsciiCaseInsensitive => Cow::Owned(name.to_ascii_uppercase()),
        }
    }
}

/// Bun's namesake: ASCII only, so a value keeps the NBSP `str::trim` would drop.
const WHITESPACE_CHARS: [char; 6] = ['\t', '\u{b}', '\u{c}', ' ', '\n', '\r'];

/// Every assignment in `src` in first-seen order, as `node:util`'s `parseEnv`
/// returns them under Bun: its dotenv
/// [`Parser`](https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/dotenv/env_loader.rs#L948-L1300),
/// run [without `$VAR` expansion](https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/runtime/node/node_util_binding.rs#L144-L146).
/// A later duplicate, as `name_case` compares them, replaces the value but keeps
/// the first spelling.
pub(crate) fn parse(src: &str, name_case: EnvNameCase) -> Vec<(String, String)> {
    // Bun's `parse_bytes` drops the UTF-8 BOM Notepad writes.
    let mut p = Parser {
        rest: src.strip_prefix('\u{feff}').unwrap_or(src),
    };
    let mut out: Vec<(String, String)> = Vec::new();
    while !p.rest.is_empty() {
        match p.parse_key(true) {
            Some(key) => {
                let value = p.parse_value();
                match out
                    .iter_mut()
                    .find(|(k, _)| name_case.fold(k) == name_case.fold(key))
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

/// A quoted value may span lines, so one cursor walks the whole file; each
/// method is its namesake in Bun's.
struct Parser<'a> {
    rest: &'a str,
}

impl<'a> Parser<'a> {
    fn skip_line(&mut self) {
        self.rest = self
            .rest
            .split_once(['\n', '\r'])
            .map_or("", |(_, next)| next);
    }

    fn skip_whitespaces(&mut self) {
        self.rest = self.rest.trim_start_matches(WHITESPACE_CHARS);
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
                .and_then(|r| r.strip_prefix(WHITESPACE_CHARS))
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
                return Some(unescape_quoted(&body[..i], quote));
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
        // Read from where `parse_key` stopped
        // (https://github.com/oven-sh/bun/blob/bun-v1.4.4/src/dotenv/env_loader.rs#L1111-L1120),
        // so a quote nothing closes stays text, and the value opens on a later
        // line only when that line break was the whitespace `: ` consumed.
        let end = start.find(['#', '\r', '\n']).unwrap_or(start.len());
        self.rest = &start[end..];
        start[..end].trim_matches(WHITESPACE_CHARS).to_owned()
    }
}

/// Bun's in-quote rewrite: a raw CR or CRLF becomes LF, and only inside double
/// quotes do `\n` and `\r` become LF and CR; every other escape stays as written.
fn unescape_quoted(body: &str, quote: char) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A quote spans lines, so a per-line or `split('=')` reading gets it wrong
    /// in both directions.
    #[test]
    fn parsing_matches_buns_parser() {
        let got = |text: &str| parse(text, EnvNameCase::Exact);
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
        // Bun's key charset is wider than a shell identifier's.
        for key in ["1BAD", "A-B", "A.B"] {
            assert_eq!(got(&format!("{key}=x")), kv(&[(key, "x")]));
        }
        for skipped in ["", "   ", "# A=1", "NOEQUALS", "=x", "A:1", "A B=1"] {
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
        // A quote nothing closes is plain text, the quote kept, to the line's end.
        assert_eq!(got("A=\"open\nB=2"), kv(&[("A", "\"open"), ("B", "2")]));
        assert_eq!(got(r#"A="x\"#), a(r#""x\"#));
        // A quoted value opens past any line break, an unquoted one ends at the
        // first, so it opens on the next line only when that break was `:`'s one
        // whitespace (`env_loader.rs:1089`, `:1111-1120`, `:1009-1017` at `bun-v1.4.4`).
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
    }

    /// The [`EnvNameCase::AsciiCaseInsensitive`] arm, Windows', on any host:
    /// Bun's map keeps a name's first spelling and its last value.
    #[test]
    fn a_duplicate_in_another_case_is_one_name_only_on_windows() {
        let src = "PI_CODING_AGENT_DIR=/a\npi_coding_agent_dir=/b";
        assert_eq!(
            parse(src, EnvNameCase::AsciiCaseInsensitive),
            [("PI_CODING_AGENT_DIR".to_owned(), "/b".to_owned())]
        );
        assert_eq!(
            parse(src, EnvNameCase::Exact),
            [
                ("PI_CODING_AGENT_DIR".to_owned(), "/a".to_owned()),
                ("pi_coding_agent_dir".to_owned(), "/b".to_owned())
            ]
        );
    }
}
