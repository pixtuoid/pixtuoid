//! The one rule for what the watcher reads of a source's tree: which entries are
//! its files by path, and as what (`classify`; a row's head filter decides the
//! rest by content), and which bytes of one are its lines ([`lines`]).
//!
//! The entry rule is built whenever `native` or `harness` is on, either alone
//! being enough: the production watcher is behind `native` and the offline
//! drivers behind `harness`, and the whole point is that both ask the same
//! question. The line rule is built in every build, as a source's head filter
//! (a registry row's, so wasm32 too) reads its lines. The TRAVERSAL stays with
//! each caller — the watcher's is async and retires a vanished path's cursor,
//! the harness's is a plain recursion.

#[cfg(any(feature = "native", feature = "harness"))]
use std::io::{BufRead, Read};
#[cfg(any(feature = "native", feature = "harness"))]
use std::path::Path;
use std::str::Utf8Error;

use serde_json::Value;

#[cfg(any(feature = "native", feature = "harness"))]
use crate::source::decoder::{PathClassifier, PathKind};

#[cfg(any(feature = "native", feature = "harness"))]
/// What the walker should do with one directory entry.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Entry {
    /// A real directory — descend.
    Recurse,
    /// A session's transcript this source's classifier takes
    /// ([`PathKind::Session`]).
    Session,
    /// A file of records it takes ([`PathKind::Records`]).
    Records,
    /// A symlink of either kind. Its own variant because the watcher logs this
    /// case and only this case — folded into `Skip`, the caller has to re-ask
    /// `is_symlink()` to tell them apart.
    SkipSymlink,
    /// Not a source file: wrong extension, or its classifier ignores it.
    Skip,
}

#[cfg(any(feature = "native", feature = "harness"))]
/// Classify one entry from its `symlink_metadata` and the source's own
/// classifier.
///
/// A symlinked entry is refused before anything else: a directory link would
/// recurse a loop or drag a foreign tree into this source's id space, and a file
/// link would double-count one transcript.
pub(crate) fn classify(meta: &std::fs::Metadata, path: &Path, classifier: PathClassifier) -> Entry {
    if meta.file_type().is_symlink() {
        return Entry::SkipSymlink;
    }
    if meta.is_dir() {
        return Entry::Recurse;
    }
    match kind_of(path, classifier) {
        PathKind::Session => Entry::Session,
        PathKind::Records => Entry::Records,
        PathKind::Ignored => Entry::Skip,
    }
}

#[cfg(any(feature = "native", feature = "harness"))]
/// What a file at `path` is to the source whose classifier is `classifier`: one
/// without the `.jsonl` extension is none of its files.
pub(crate) fn kind_of(path: &Path, classifier: PathClassifier) -> PathKind {
    if path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
        classifier(path)
    } else {
        PathKind::Ignored
    }
}

/// `span`'s whole lines: everything through its last `\n`. What follows is a line
/// still being written, which a reader with a cursor holds back until its `\n`
/// lands.
pub(crate) fn whole(span: &[u8]) -> &[u8] {
    span.iter()
        .rposition(|&b| b == b'\n')
        .map_or(&[], |i| &span[..=i])
}

/// `span`'s lines: split on `\n`, empty ones dropped, and one that is not UTF-8
/// an `Err` costing that line alone, never the rest of its file.
pub(crate) fn lines(span: &[u8]) -> impl Iterator<Item = Result<&str, Utf8Error>> {
    span.split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .map(std::str::from_utf8)
}

/// The longest line [`read_whole`] holds, which bounds the memory a file that
/// never ends one takes. The pieces of a longer line are no JSON, and so skipped.
#[cfg(any(feature = "native", feature = "harness"))]
pub(crate) const MAX_LINE_BYTES: u64 = 32 << 20;

/// Gives `each` the [`lines`] of `span`, holding one at a time, a line longer than
/// [`MAX_LINE_BYTES`] in pieces of that length. Returns how many bytes it read
/// through: all but an unterminated end shorter than that.
#[cfg(any(feature = "native", feature = "harness"))]
pub(crate) fn read_whole(
    mut span: impl BufRead,
    mut each: impl FnMut(Result<&str, Utf8Error>),
) -> std::io::Result<u64> {
    let (mut taken, mut held) = (0, Vec::new());
    loop {
        held.clear();
        let mut line = span.by_ref().take(MAX_LINE_BYTES);
        let len = line.read_until(b'\n', &mut held)? as u64;
        if len < MAX_LINE_BYTES && !held.ends_with(b"\n") {
            return Ok(taken);
        }
        taken += len;
        lines(&held).for_each(&mut each);
    }
}

/// The record on each of `head`'s whole lines, `None` for one that does not
/// parse: what a source's head filter judges.
pub(crate) fn records(head: &[u8]) -> impl Iterator<Item = Option<Value>> {
    lines(whole(head)).map(|line| serde_json::from_str(line.ok()?).ok())
}

/// The record on each of `span`'s lines that parses, an unterminated last one
/// included; empty, torn and non-JSON lines are dropped.
#[cfg(feature = "native")]
pub(crate) fn parsed(span: &[u8]) -> impl Iterator<Item = Value> {
    lines(span).filter_map(|line| serde_json::from_str(line.ok()?).ok())
}

/// Where `window`'s first whole line begins: at 0 when it was read from its
/// file's start, else past its first `\n`, the end of a line the read tore.
#[cfg(feature = "native")]
pub(crate) fn first_whole_line(window: &[u8], from_start: bool) -> usize {
    match window.iter().position(|&b| b == b'\n') {
        _ if from_start => 0,
        Some(newline) => newline + 1,
        None => window.len(),
    }
}

#[cfg(all(test, any(feature = "native", feature = "harness")))]
mod tests {
    use super::*;

    /// A line of [`MAX_LINE_BYTES`] is read whole, and no more than that is held
    /// of one that never ends.
    #[test]
    fn a_line_is_held_up_to_the_longest() {
        let longest = MAX_LINE_BYTES as usize;
        let mut span = vec![b'x'; 2 * longest + 1];
        span[longest - 1] = b'\n';
        let mut held = Vec::new();
        let taken = read_whole(&*span, |line| held.push(line.unwrap().len())).unwrap();
        assert_eq!(held, [longest - 1, longest]);
        assert_eq!(taken, 2 * MAX_LINE_BYTES);
    }

    fn meta_of(p: &Path) -> std::fs::Metadata {
        std::fs::symlink_metadata(p).expect("symlink_metadata")
    }

    // Whole test Unix-gated: a Windows directory symlink needs a different API
    // and a privilege this suite does not assume, and gating only the CREATION
    // left the assertions claiming a platform they never ran on.
    #[cfg(unix)]
    #[test]
    fn a_symlink_is_skipped_whether_it_names_a_dir_or_a_file() {
        let d = tempfile::tempdir().expect("tempdir");
        let real_dir = d.path().join("d");
        let real_file = d.path().join("a.jsonl");
        std::fs::create_dir(&real_dir).expect("mkdir");
        std::fs::write(&real_file, "{}").expect("write");
        let (dir_link, file_link) = (d.path().join("dl"), d.path().join("fl.jsonl"));
        std::os::unix::fs::symlink(&real_dir, &dir_link).expect("symlink");
        std::os::unix::fs::symlink(&real_file, &file_link).expect("symlink");
        let yes = crate::source::decoder::every_path_a_session;
        assert_eq!(
            classify(&meta_of(&dir_link), &dir_link, yes),
            Entry::SkipSymlink
        );
        assert_eq!(
            classify(&meta_of(&file_link), &file_link, yes),
            Entry::SkipSymlink
        );
        assert_eq!(
            classify(&meta_of(&real_dir), &real_dir, yes),
            Entry::Recurse
        );
        assert_eq!(
            classify(&meta_of(&real_file), &real_file, yes),
            Entry::Session
        );
    }

    #[test]
    fn the_extension_and_the_sources_own_classifier_both_gate_a_take() {
        let d = tempfile::tempdir().expect("tempdir");
        let txt = d.path().join("notes.txt");
        let jsonl = d.path().join("updates.jsonl");
        std::fs::write(&txt, "x").expect("write");
        std::fs::write(&jsonl, "{}").expect("write");
        let records = |_: &Path| PathKind::Records;
        let ignored = |_: &Path| PathKind::Ignored;
        assert_eq!(classify(&meta_of(&txt), &txt, records), Entry::Skip);
        assert_eq!(classify(&meta_of(&jsonl), &jsonl, records), Entry::Records);
        assert_eq!(classify(&meta_of(&jsonl), &jsonl, ignored), Entry::Skip);
    }

    #[test]
    fn whole_holds_back_an_unterminated_last_line() {
        assert_eq!(whole(b"{\"a\":1}\n{\"b\":2}"), b"{\"a\":1}\n");
        assert_eq!(whole(b"{\"b\":2}"), b"");
        let got: Vec<_> = lines(whole(b"{\"a\":1}\n\n\xff\n{\"b\":2}")).collect();
        assert_eq!(got.len(), 2, "got {got:?}");
        assert_eq!(got[0], Ok("{\"a\":1}"));
        assert!(got[1].is_err(), "the non-UTF-8 line is its own Err");
    }

    #[cfg(feature = "native")]
    #[test]
    fn first_whole_line_drops_only_a_line_its_read_tore() {
        let from_first_whole = |window: &'static [u8], from_start| {
            lines(&window[first_whole_line(window, from_start)..]).collect::<Vec<_>>()
        };
        let torn = b"rt\"}\n{\"a\":1}\n{\"b\":2}";
        assert_eq!(
            from_first_whole(torn, false),
            [Ok("{\"a\":1}"), Ok("{\"b\":2}")]
        );
        assert_eq!(
            from_first_whole(b"\n{\"a\":1}\n", false),
            [Ok("{\"a\":1}")],
            "no real line is lost"
        );
        assert_eq!(
            from_first_whole(b"{\"a\":1}\n", true),
            [Ok("{\"a\":1}")],
            "a file's own start is whole"
        );
    }
}
