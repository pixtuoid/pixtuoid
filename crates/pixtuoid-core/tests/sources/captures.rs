//! The rules every committed capture obeys, over THE enumeration —
//! `pixtuoid_core::harness::captures`, shared with the recorder's re-strip.
//! Several walks of this tree with different populations used to exist, so each
//! rule landed on whichever subset its author picked — the "fix landed on half
//! the population" class that recurred across four review rounds. So: ONE walk,
//! and `the_walk_sees_every_provenance_on_disk` fails if a capture falls outside.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use pixtuoid_core::harness::provenance::{Deidentified, NonEmpty, Provenance, Recorded};
pub(crate) use pixtuoid_core::harness::sources_root;
use pixtuoid_core::harness::{HOOK_PAYLOADS, WireBody, WireLine};
use pixtuoid_core::harness::{repo_root, tracked_files, z_fields};
use pixtuoid_core::source::registry;

/// The capture of `scenario` that `source` recorded.
pub(crate) fn scenario_dir(source: &str, scenario: &str) -> PathBuf {
    pixtuoid_core::harness::fixtures_dir(&sources_root(), source).join(scenario)
}

/// A committed capture: the bytes, the record of where they came from, and the
/// source the LAYOUT says owns them.
pub(crate) struct Capture {
    pub(crate) dir: PathBuf,
    /// Resolved from the layout, never from the provenance — a record that lies
    /// about its `cli` must not get to pick which rules apply to it.
    pub(crate) source: String,
    pub(crate) provenance_path: PathBuf,
    pub(crate) provenance: Provenance,
}

impl Capture {
    pub(crate) fn recorded(&self) -> &Recorded {
        self.provenance.recorded()
    }

    pub(crate) fn note(&self) -> Option<&str> {
        self.recorded().note.as_ref().map(NonEmpty::as_str)
    }

    /// The scenario's transcripts, as its source's production watcher admits
    /// them: a decoding rule must see the files production reads, no more.
    pub(crate) fn transcripts(&self) -> Vec<PathBuf> {
        pixtuoid_core::harness::transcripts_in(&self.source, &self.dir)
    }

    pub(crate) fn hook_payloads(&self) -> Option<PathBuf> {
        let p = self.dir.join(HOOK_PAYLOADS);
        p.is_file().then_some(p)
    }

    /// The files it claims as wire bytes
    /// ([`capture_files_under`](pixtuoid_core::harness::capture_files_under)).
    pub(crate) fn claimed(&self) -> Vec<PathBuf> {
        pixtuoid_core::harness::capture_files_under(&self.source, &self.dir)
    }

    /// Its directory under `tests/sources`, as the recorder and the issues
    /// spell it ([`slashed_under`](pixtuoid_core::harness::slashed_under)).
    pub(crate) fn label(&self) -> String {
        pixtuoid_core::harness::slashed_under(&sources_root(), &self.dir)
            .expect("every capture is under tests/sources")
    }
}

/// Whether the hermetic turn behind `dir` saved its transcript, by its
/// scenario's `saves_transcript`: `true` for a capture no scenario recorded,
/// and for a hook-only source's, which holds none either way.
pub(crate) fn saves_transcript(source: &str, dir: &Path) -> bool {
    pixtuoid_core::harness::hermetic::profile(source)
        .and_then(|p| {
            p.scenarios
                .iter()
                .find(|s| dir.ends_with(s.fixture(source)))
        })
        .is_none_or(|s| s.turn.saves_transcript)
}

/// A fixture file's units — this binary's one reader of them, over [`WireLine::read_recorded`].
pub(crate) fn fixture_lines(path: &Path) -> Vec<WireLine> {
    WireLine::read_recorded(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Every conformance scenario as `(source, dir)`, sorted: the walk's captures
/// but `harness::OUTSIDE_CONFORMANCE`'s.
pub(crate) fn conformance_scenarios() -> Vec<(String, PathBuf)> {
    pixtuoid_core::harness::captures(&sources_root())
        .into_iter()
        .filter(pixtuoid_core::harness::Capture::in_conformance)
        .map(|c| (c.source, c.dir))
        .collect()
}

pub(crate) fn read_dir_or_panic(dir: &Path) -> Vec<std::fs::DirEntry> {
    std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("read_dir {}: {e}", dir.display()))
        .map(|e| e.unwrap_or_else(|e| panic!("read_dir entry under {}: {e}", dir.display())))
        .collect()
}

/// THE walk. Every capture the layout names, each REQUIRED to declare itself.
/// Sorted, so failures name captures in a stable order.
pub(crate) fn every_capture() -> Vec<Capture> {
    let mut out = Vec::new();
    for capture in pixtuoid_core::harness::captures(&sources_root()) {
        let prov = capture.provenance_path();
        let pixtuoid_core::harness::Capture { dir, source } = capture;
        assert!(
            prov.is_file(),
            "{}: a capture must declare its origin — add provenance.json here. Nothing \
             else in the bytes separates a capture from a composition, which is the \
             whole reason provenance exists.",
            dir.display()
        );
        let provenance = Provenance::read(&prov).unwrap_or_else(|e| panic!("{e}"));
        out.push(Capture {
            dir,
            source,
            provenance_path: prov,
            provenance,
        });
    }
    out
}

/// Each recording among `captures`, with its record.
pub(crate) fn recordings(captures: &[Capture]) -> impl Iterator<Item = (&Capture, &Recorded)> {
    captures.iter().map(|c| (c, c.recorded()))
}

/// The completeness pin that makes the single walk load-bearing: a capture the
/// walk cannot see is one every rule silently skips, which is the failure the
/// walk exists to make impossible.
#[test]
fn the_walk_sees_every_provenance_on_disk() {
    fn count(dir: &Path, n: &mut usize) {
        for e in read_dir_or_panic(dir) {
            let p = e.path();
            if p.is_dir() {
                count(&p, n);
            } else if p.file_name().and_then(|s| s.to_str()) == Some("provenance.json") {
                *n += 1;
            }
        }
    }
    let mut on_disk = 0;
    count(&sources_root(), &mut on_disk);
    // Derived DIFFERENTLY on purpose: `every_capture()` from the LAYOUT, the
    // counter above from the FILES — one predicate counted twice is a tautology.
    let walked = every_capture().len();
    assert_eq!(
        walked, on_disk,
        "the layout names {walked} captures but {on_disk} provenance.json files exist — \
         a file outside every layout shape is one no rule applies to"
    );
    // Provenance counting cannot see an orphan that declares NOTHING, so account
    // for the WIRE files too.
    let rel = |p: &Path| {
        pixtuoid_core::harness::slashed_under(&sources_root(), p)
            .expect("every wire file is under tests/sources")
    };
    let orphans: Vec<String> = (pixtuoid_core::harness::unclaimed(&sources_root()).iter())
        .map(|p| rel(p))
        .collect();
    assert!(
        orphans.is_empty(),
        "wire bytes no capture claims — a `.jsonl` dropped straight into \
         `<module>/fixtures/`, or a whole unregistered `<name>/fixtures/` dir, \
         declares no provenance and so nothing decodes or scans it; or one inside a \
         capture its source's watcher refuses, or a meta file no transcript has \
         (`harness::unclaimed`):\n  {}",
        orphans.join("\n  ")
    );
    // The PREMISE, not a hand-picked count floor: three sibling floors for this
    // one idea were each a fixture cleanup away from firing and blaming the walk.
    let covered: BTreeSet<String> = every_capture().into_iter().map(|c| c.source).collect();
    let bare: Vec<&str> = registry::registered_source_names()
        .filter(|n| !covered.contains(*n))
        .collect();
    assert!(
        bare.is_empty(),
        "registered sources with no capture at all: {bare:?} — every rule below is \
         silent for them, which is what makes the per-source statement, not a count \
         of captures, the thing that keeps those rules non-vacuous"
    );
}

/// The org's CI review judges no file marked `linguist-generated`
/// (<https://github.com/pixtuoid/.github/blob/main/.github/workflows/claude-review.yml>,
/// its `diff` step), so a mark on anything the recorder did not write hides that
/// file's defects.
#[test]
fn what_the_recorder_writes_is_what_is_marked_generated() {
    let root = repo_root();
    let no_marks = tempfile::tempdir().expect("a temp dir");
    let git = |args: &[&str], stdin: std::process::Stdio| {
        let out = std::process::Command::new("git")
            .current_dir(&root)
            // The tracked marks alone, without the other three files git reads
            // (https://github.com/git/git/blob/v2.56.1/attr.c#L910-L948): the
            // machine's, the developer's, and the clone's `info/attributes`, which
            // it looks for in this empty repository instead.
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_DIR", no_marks.path())
            .args(["-c", "core.attributesFile=/dev/null", "--work-tree=."])
            .args(args)
            .stdin(stdin)
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
        out.stdout
    };
    git(
        &["init", "--quiet", "--template="],
        std::process::Stdio::null(),
    );
    let files = tracked_files();
    let list = no_marks.path().join("tracked");
    std::fs::write(&list, files.join("\0")).expect("the list");
    let attrs = git(
        &["check-attr", "-z", "--stdin", "linguist-generated"],
        std::fs::File::open(&list).expect("the list").into(),
    );
    // Each file's path, the attribute's name and its value
    // (https://git-scm.com/docs/git-check-attr#_output), in the two spellings that
    // the review's `diff` step leaves out: bare, and `=true`.
    let marked: BTreeSet<PathBuf> = (z_fields(&attrs).as_chunks().0.iter())
        .filter(|[_, _, value]| matches!(value.as_str(), "set" | "true"))
        .map(|[path, _, _]| root.join(path))
        .collect();
    let tracked: BTreeSet<PathBuf> = files.iter().map(|path| root.join(path)).collect();
    // Tracked files alone, as `marked` is, so a new recording counts once it is
    // staged.
    let recorded: BTreeSet<PathBuf> = (every_capture().iter())
        .flat_map(|c| c.claimed().into_iter().chain([c.provenance_path.clone()]))
        .filter(|path| tracked.contains(path))
        .collect();
    let mismarked: Vec<_> = marked.symmetric_difference(&recorded).collect();
    assert!(
        mismarked.is_empty(),
        "`.gitattributes` marks `linguist-generated` what `just hermetic --record` writes, and nothing else: {mismarked:#?}"
    );
}

/// Every capture's layout resolves to a REGISTERED source. A dir name that
/// matches no source is a typo that would otherwise route the capture's rules
/// to a descriptor lookup that silently returns `None`.
#[test]
fn every_captures_layout_names_a_registered_source() {
    for c in every_capture() {
        assert!(
            registry::descriptor_for(&c.source).is_some(),
            "{}: layout names source {:?}, which is not registered",
            c.dir.display(),
            c.source
        );
    }
}

/// Every `harness::OUTSIDE_CONFORMANCE` row names a capture the walk finds, so
/// a renamed or removed capture cannot leave its row behind.
#[test]
fn every_outside_conformance_row_is_a_capture() {
    let walked: BTreeSet<(String, String)> = every_capture()
        .iter()
        .map(|c| {
            let scenario = c.dir.file_name().unwrap_or_default().to_string_lossy();
            (c.source.clone(), scenario.into_owned())
        })
        .collect();
    for (source, scenario) in pixtuoid_core::harness::OUTSIDE_CONFORMANCE {
        assert!(
            walked.contains(&((*source).to_string(), (*scenario).to_string())),
            "OUTSIDE_CONFORMANCE names {source}/{scenario}, which no capture is"
        );
    }
}

// ── The rules: each an assertion over `every_capture()`, never a subset. ─────

/// `cli` was the one required field nothing could falsify, so a provenance
/// naming a DIFFERENT CLI than the tree it sits in passed every gate. The
/// registry's probe argv[0] is the name the user types (`agy`, `claude`),
/// which is what a capture command starts with.
#[test]
fn a_recorded_captures_cli_is_its_trees_binary() {
    for (c, r) in recordings(&every_capture()) {
        let Some(probe) = registry::descriptor_for(&c.source).and_then(|d| d.version_probe) else {
            continue;
        };
        let cli = r.cli.as_str();
        assert_eq!(
            cli,
            probe[0],
            "{}: `cli` is {cli:?} but this tree is {}, whose binary is {:?}",
            c.provenance_path.display(),
            c.source,
            probe[0]
        );
    }
}

/// Keys whose VALUE is an operator's account rather than the wire's content. Not
/// a guess at what a vendor might name one — the strip already removes every field
/// no decoder reads, so this is a tripwire on the names that have actually reached
/// a fixture, asserting the invariant the strip provides.
const IDENTITY_KEYS: &[&str] = &[
    "account_id",
    "accountId",
    "api_key",
    "email",
    "token",
    "user_email",
    "userEmail",
    "user_id",
];

/// Collect every `IDENTITY_KEYS` entry holding something, at any depth.
fn filled_identity_keys(v: &serde_json::Value, out: &mut BTreeSet<String>) {
    match v {
        serde_json::Value::Object(m) => {
            for (k, child) in m {
                let empty = matches!(child, serde_json::Value::Null)
                    || *child == serde_json::json!("")
                    || *child == serde_json::json!(0)
                    || *child == serde_json::json!(false)
                    || *child == serde_json::json!([])
                    || *child == serde_json::json!({});
                if !empty && IDENTITY_KEYS.contains(&k.as_str()) {
                    out.insert(k.clone());
                }
                filled_identity_keys(child, out);
            }
        }
        serde_json::Value::Array(a) => a.iter().for_each(|c| filled_identity_keys(c, out)),
        _ => {}
    }
}

/// No identity key holds a value — the invariant the strip provides, asserted
/// on the bytes rather than trusted. It fires on the two ways one could come
/// back: a hand edit, and a decoder that starts reading such a field so the
/// strip keeps it.
#[test]
fn no_identity_key_holds_a_value() {
    let mut probe = BTreeSet::new();
    filled_identity_keys(
        &serde_json::json!({"a": {"user_id": "u_1"}, "b": [{"token": ""}]}),
        &mut probe,
    );
    assert_eq!(
        probe.iter().map(String::as_str).collect::<Vec<_>>(),
        ["user_id"],
        "the walker must see a filled key at depth and ignore a blanked one"
    );

    for c in every_capture() {
        for wire in c.claimed() {
            let mut found = BTreeSet::new();
            for (i, unit) in fixture_lines(&wire).iter().enumerate() {
                // A unit that will not parse is the input `strip_unread` declines a
                // whole file for, so skipping it here would leave those bytes both
                // unstripped and unchecked. Loud instead: fix the unit.
                let v: serde_json::Value =
                    serde_json::from_str(unit.as_str()).unwrap_or_else(|e| {
                        panic!(
                            "{} unit {}: not JSON ({e}), so the strip skipped this whole file",
                            wire.display(),
                            i + 1
                        )
                    });
                filled_identity_keys(&v, &mut found);
            }
            assert!(
                found.is_empty(),
                "{}: {found:?} hold values. The strip blanks what no decoder reads, so \
                 either a decoder now reads one — re-record and redact by hand — or these \
                 bytes never went through it",
                wire.display()
            );
        }
    }
}

/// The strip is disclosed by `deidentified`, so a note that still calls the
/// bytes verbatim contradicts it.
#[test]
fn a_stripped_record_does_not_call_its_bytes_verbatim() {
    for c in every_capture() {
        let prov = &c.provenance_path;
        let Deidentified::Stripped { blanked } = c.recorded().deidentified;
        let note = c.note().unwrap_or("");
        assert!(
            blanked == 0 || !note.to_ascii_lowercase().contains("verbatim"),
            "{}: {blanked} subtrees were blanked, and the note still says verbatim: {note:?}",
            prov.display()
        );
    }
}

/// A `recorded` fixture whose bytes were EDITED must say so: nothing in them
/// separates a capture from a composition — the whole reason provenance exists —
/// so a redaction sentinel with a silent `note` is the one state the mechanism
/// cannot tolerate. Sentinels, not a `/Users/dev` grep: the sweep that keyed on
/// that alone missed kimi's, whose redaction is a captured `ls -la`'s owner column.
/// HAND edits only: the recorder's own strip plants no sentinel and discloses
/// itself through `deidentified` in the provenance, not through `note`.
#[test]
fn a_recorded_capture_that_was_edited_says_so() {
    // Placeholders READ from the scanner's own allowlist, never copied: a hand-copy
    // knew only `/Users/dev`, so a `/home/dev` redaction was edited-but-silent here.
    let allow = std::fs::read_to_string(repo_root().join(".gitleaks-identity.toml"))
        .expect(".gitleaks-identity.toml");
    // Both the path rule and the dash-encoded rule carry the placeholder
    // alternation; they must AGREE, or whichever this positional read lands on
    // silently narrows the sentinel set.
    let mut alternations: Vec<&str> = allow
        .split("(?:dev|")
        .skip(1)
        .filter_map(|s| s.split(')').next())
        .collect();
    alternations.dedup();
    assert_eq!(
        alternations.len(),
        1,
        "the placeholder alternations diverged across rules — re-align them: {alternations:?}",
    );
    let names = *alternations.first().expect(
        "the placeholder alternation moved — re-derive this from the rule. Only \
         the PLACEHOLDER lines: the sibling lines name infrastructure accounts a \
         real UNEDITED capture can carry, and reading those made an honest note \
         look like a silent one",
    );
    let mut sentinels: Vec<String> = Vec::new();
    for root in ["/Users/", "/home/"] {
        for who in std::iter::once("dev").chain(names.split('|')) {
            sentinels.push(format!("{root}{who}"));
        }
    }
    sentinels.extend([" dev  wheel", " dev  staff", "[redacted", "dev@"].map(String::from));
    // A hand-placed placeholder is a redaction's own signature, and the path and
    // address shapes above cannot see one: nine fixtures had their plugin roster
    // replaced this way while this test stayed green. The recorder's strip removes
    // a roster now, so these are dormant rather than dead — a hand edit can still
    // write them, and that edit is what must disclose itself.
    sentinels.extend(
        [
            "example-skill",
            "example-agent",
            "example-plugin",
            "mcp__example",
        ]
        .map(String::from),
    );
    // A path sentinel must end at a real boundary: bare `contains` let a longer
    // account name that merely STARTS with a placeholder excuse itself.
    let hit = |body: &str, s: &str| {
        body.match_indices(s).any(|(at, _)| {
            !s.starts_with('/')
                || body[at + s.len()..].chars().next().is_none_or(
                    |c| !matches!(c, 'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '-'),
                )
        })
    };
    // A word ending the clause right before "redact" that inverts it.
    const NEGATIONS: &[&str] = &["no", "not", "nothing", "never", "without"];
    let mut silent = Vec::new();
    for (c, _) in recordings(&every_capture()) {
        let note = c.note().unwrap_or_default().to_ascii_lowercase();
        // "verbatim" USED to satisfy this, and a bare `contains` re-opens that hole
        // one word over ("unredacted"). "sanitiz" too — the oldest captures use it.
        let declares = ["redact", "sanitiz"].iter().any(|stem| {
            note.match_indices(stem).any(|(at, _)| {
                let before = note[..at].trim_end();
                !before.ends_with("un") && !NEGATIONS.iter().any(|n| before.ends_with(n))
            })
        });
        let edited = c.claimed().iter().any(|p| {
            (fixture_lines(p).iter()).any(|unit| sentinels.iter().any(|s| hit(unit.as_str(), s)))
        });
        if edited && !declares {
            silent.push(c.label());
        }
    }
    assert!(
        silent.is_empty(),
        "these `recorded` fixtures carry a redaction sentinel and no `note` claiming a \
         redaction — a reader cannot tell an edited capture from an untouched one, and a \
         note calling these bytes verbatim is worse than a silent one: {silent:?}"
    );
}

/// `verified_version` is the release the hermetic tier installs and the newest
/// wire we have SEEN (`hermetic::pin`), so a capture of any other release, or of
/// none, is outdated. The nightly re-records a profiled CLI's scenarios at each
/// new release and moves its pin, which reds every other capture of that CLI
/// here until it is re-recorded too.
#[test]
fn every_capture_is_recorded_at_its_sources_pin() {
    let mut outdated: std::collections::BTreeMap<String, String> = Default::default();
    let mut current: BTreeSet<String> = BTreeSet::new();
    for c in every_capture() {
        let d = registry::descriptor_for(&c.source).expect("a registered source");
        let version = registry::parse_version;
        let r = c.recorded();
        let why = match version(r.version.as_str()).zip(version(d.verified_version)) {
            Some((v, pin)) if v.cmp_precedence(&pin).is_eq() => {
                current.insert(c.source.clone());
                continue;
            }
            _ => format!("{} is not the pin {}", r.version, d.verified_version),
        };
        outdated.insert(c.label(), why);
    }
    assert!(
        outdated.is_empty(),
        "outdated captures: re-record each at its pin, or delete it once a current \
         one covers its readers:\n  {}",
        outdated
            .iter()
            .map(|(at, why)| format!("{at}: {why}"))
            .collect::<Vec<_>>()
            .join("\n  ")
    );
    let bare: Vec<&str> = registry::registered_source_names()
        .filter(|n| !current.contains(*n))
        .collect();
    assert!(
        bare.is_empty(),
        "no capture at the pin, so nothing we hold shows its wire: {bare:?}"
    );
}

/// In no recorded run does a child call a tool once the reducer has ended it.
/// A decoder's end is a record its CLI writes once the child's turn is over
/// (`AgentEvent::SessionEnd`'s `as_child`), so a stop whose hook can keep that
/// turn going, read as an end, fails here on the recording whose seed blocks
/// it, as that turn calls on; and a row's `child_end_inference` that ends a
/// child its CLI runs on fails on the recording of that child.
#[test]
fn no_child_calls_after_its_own_end() {
    let mut worked_on = Vec::new();
    for c in every_capture() {
        let mut files: Vec<_> = (c.claimed().into_iter())
            .map(|f| {
                let body = WireBody::read_recorded(&f).unwrap_or_else(|e| panic!("{e}"));
                (f, body)
            })
            .collect();
        // Two files' units that share a stamp fold in file order, so an end one
        // file brings first can hide a call another file's own end precedes:
        // folded both ways, each pair of files meets that tie in both orders.
        for order in ["", " (files reversed)"] {
            let calls = pixtuoid_core::harness::merge::child_ends(&c.source, &files)
                .unwrap_or_else(|e| panic!("{}: {e}", c.label()))
                .calls_after;
            worked_on.extend(
                calls
                    .into_iter()
                    .map(|call| format!("{}{order}: {call}", c.label())),
            );
            files.reverse();
        }
    }
    assert!(
        worked_on.is_empty(),
        "a child worked past its end:\n  {}",
        worked_on.join("\n  ")
    );
}

/// Reading the wrong `tool_id_key` is SILENT — every kimi tool call decoded to
/// `None` for the source's whole life, because a NEW source's conformance
/// snapshot is generated from whatever key its author copied. Whatever key a real
/// payload carries its tool id under IS that source's key, so every shared-arm
/// row's key is proven by real bytes.
#[test]
fn each_sources_tool_id_key_is_the_one_its_captures_carry() {
    const KEYS: &[&str] = &["tool_use_id", "tool_call_id"];
    let mut proven: BTreeSet<String> = BTreeSet::new();
    for c in every_capture() {
        let Some(hooks) = c.hook_payloads() else {
            continue;
        };
        let Some(d) = registry::descriptor_for(&c.source) else {
            continue;
        };
        let Some(registry::HookDecoding::Shared { tool_id_key, .. }) = d.hook() else {
            continue;
        };
        let want = tool_id_key.wire_name();
        for line in fixture_lines(&hooks) {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line.as_str()) else {
                continue;
            };
            for wrong in KEYS.iter().filter(|k| **k != want) {
                assert!(
                    v.get(wrong).is_none(),
                    "{}: a payload carries `{wrong}` but {} is registered as \
                     `{want}` — the per-call id would decode to None for every \
                     tool call this source ever makes",
                    hooks.display(),
                    c.source
                );
            }
            if v.get(want).is_some() {
                proven.insert(c.source.clone());
            }
        }
    }
    let mut wrong: Vec<String> = Vec::new();
    for name in registry::registered_source_names() {
        let Some(d) = registry::descriptor_for(name) else {
            continue;
        };
        if matches!(d.hook(), Some(registry::HookDecoding::Shared { .. })) && !proven.contains(name)
        {
            wrong.push(format!("{name}: no capture carries its tool id"));
        }
    }
    assert!(
        wrong.is_empty(),
        "a shared-arm row's tool_id_key is proven by real bytes:\n  {}",
        wrong.join("\n  ")
    );
}
