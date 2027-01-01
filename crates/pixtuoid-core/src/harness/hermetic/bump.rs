//! A pin bump as the nightly proposes it: which moved releases become bot PRs,
//! and what the tree a bump job's patch leaves may hold before publish applies
//! it. The patch is untrusted, since the job ran a just-published CLI: it may
//! carry data a decoder reads, never code a same-repo PR's CI would run. The
//! threat is a poisoned release, not one crafted against these checks (the
//! owner's call): a bypass that needs input built for this pipeline is out of
//! scope.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use semver::Version;
use serde::{Deserialize, Serialize};

use super::issues::Subject;
use super::night::{self, JobsPage, LegFiles, Reported};
use super::{Leg, OSES, PROFILES, Profile, pin, shard_of};
use crate::harness::{repo_root, sources_root};

/// The file a bump job writes its patch for `source` to, and check reads it from.
pub fn patch_name(source: &str) -> String {
    format!("{source}.patch")
}

/// Every bump PR's title opens with it, which is how plan finds the releases
/// taken.
pub(crate) const TITLE_PREFIX: &str = "chore(hermetic): pin";

/// A bot PR [`plan`] proposes; one whose patch passes check is [`Admitted`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    /// The registered source id.
    pub source: String,
    /// The release its pin moves to.
    pub version: String,
    /// One per source, so a newer release updates the open PR.
    pub(crate) branch: String,
    /// Also the key a declined release is remembered by.
    pub(crate) title: String,
    /// The PR's body.
    pub(crate) body: String,
}

impl Proposal {
    /// The proposal moving `source` to `version`, whose legs on the OSes
    /// `unacquired` no runner took.
    pub(crate) fn new(source: &str, version: &Version, unacquired: &[&str]) -> Self {
        let mut body = format!(
            "{source} {version} passed every hermetic scenario its legs ran, re-recorded here by `nightly.yml`'s `bump` job. A session reads the whole diff, fixtures included, then queues it."
        );
        if !unacquired.is_empty() {
            body += &format!(
                "\n\n**No runner took its leg on {}** that night. An open `{}` issue may hold what an earlier night found there. A later nightly runs {source}'s latest release there, {version} until a newer one is out, and files what fails.",
                unacquired.join(" or "),
                Subject::Source(source.to_string()).title()
            );
        }
        Self {
            body,
            source: source.to_string(),
            version: version.to_string(),
            branch: format!("bot/bump-{source}"),
            title: format!("{TITLE_PREFIX} {source} at {version}"),
        }
    }
}

/// A proposal whose patch `bump check` admitted: what publish opens a PR from.
#[derive(Debug, Serialize)]
pub struct Admitted {
    /// What it proposes.
    #[serde(flatten)]
    pub proposal: Proposal,
    /// The paths its patch changed, which publish stages alone.
    pub paths: Vec<String>,
}

/// The releases to propose, given the legs' verdicts files and the run's `jobs`:
/// each profiled source that moved to one release, above its pin,
/// on every OS in `OSES`, under a title no PR has taken (an open one proposes it,
/// a closed one declined it). A leg that reported nothing moved nothing, but the
/// OS of a `Reported::Unacquired` one is not required.
///
/// # Errors
///
/// When the one release a source moved to is not a release or is below its pin.
pub fn plan(
    files: &LegFiles,
    jobs: &[JobsPage],
    taken: &[String],
) -> Result<Vec<Proposal>, String> {
    let legs = night::by_leg(files, jobs);
    let mut proposals = Vec::new();
    for p in PROFILES {
        let Some(shard) = shard_of(p.source) else {
            continue;
        };
        let (mut versions, mut unacquired) = (BTreeSet::new(), Vec::new());
        for &os in OSES {
            let leg = Leg { os, shard };
            match &legs[&leg] {
                Reported::Unacquired => unacquired.push(os),
                reported => {
                    let moved = reported.verdicts().map_or(&[][..], |v| &v.moved);
                    let row = moved.iter().find(|m| m.source == p.source);
                    versions.insert(row.map(|m| m.version.as_str()));
                }
            }
        }
        let [Some(version)] = &Vec::from_iter(versions)[..] else {
            continue;
        };
        let version =
            Version::parse(version).map_err(|e| format!("{}: {version:?}: {e}", p.source))?;
        if !pin::moves(p.descriptor(), &version)? {
            continue;
        }
        let proposal = Proposal::new(p.source, &version, &unacquired);
        if !taken.contains(&proposal.title) {
            proposals.push(proposal);
        }
    }
    Ok(proposals)
}

fn relative(abs: &Path) -> PathBuf {
    abs.strip_prefix(repo_root()).unwrap_or(abs).to_path_buf()
}

fn descriptor_relative(source: &str) -> PathBuf {
    relative(&pin::descriptor_path(source))
}

/// Whether a bump of `p` may change `path`, relative to the repository: the
/// pin's module, its manifest lock, a file under one of its scenarios' fixtures,
/// or one of their conformance snapshots, under its source's home, named as
/// insta derives it (`conformance.rs`).
pub fn admits(p: &Profile, path: &Path) -> bool {
    if !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return false;
    }
    let sources = relative(&sources_root());
    path == descriptor_relative(p.source)
        || p.manifest_lock()
            .is_some_and(|lock| path == relative(&lock))
        || p.scenarios.iter().any(|s| {
            let fixture = sources.join(s.fixture(p.source));
            let snapshot = fixture.file_name().map(|scenario| {
                relative(&crate::harness::source_home(p.source))
                    .join("snapshots")
                    .join(format!(
                        "sources__conformance__{}__{}.snap",
                        p.source,
                        scenario.to_string_lossy()
                    ))
            });
            path.starts_with(&fixture) || snapshot.is_some_and(|s| path == s)
        })
}

/// Whether the tree a patch left is a bump of `p` to `version` and nothing
/// else: every path git says `changed` [`admits`], and its pin's module `after`
/// exactly as [`pin::repinned`] writes `before`.
///
/// # Errors
///
/// What the tree holds that a bump doesn't.
pub fn judge(
    p: &Profile,
    version: &Version,
    before: &str,
    after: &str,
    changed: &[PathBuf],
) -> Result<(), String> {
    let Some(expected) = pin::repinned(before, p.descriptor(), version)? else {
        return Err(format!("{}: {version} is its pin already", p.source));
    };
    if after != expected {
        return Err(format!(
            "{:?} is not {}'s pin moving to {version}, and nothing else",
            descriptor_relative(p.source),
            p.source
        ));
    }
    match changed.iter().find(|path| !admits(p, path)) {
        Some(stray) => Err(format!("{stray:?} is outside {}'s bump", p.source)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::super::SHARDS;
    use super::super::workflow;
    use super::*;
    use crate::harness::HOOK_PAYLOADS;
    use crate::harness::hermetic::night::{Moved, Verdicts, emptied, job, recorded_jobs};
    use crate::harness::hermetic::profile;

    fn v(s: &str) -> Version {
        Version::parse(s).expect("a test version")
    }

    fn codex() -> &'static Profile {
        profile("codex").expect("codex's profile")
    }

    fn codex_module() -> String {
        std::fs::read_to_string(pin::descriptor_path("codex")).expect("codex.rs")
    }

    fn above(p: &Profile) -> Version {
        let pin = pin::pinned(p.descriptor()).expect("a pin");
        Version::new(pin.major, pin.minor, pin.patch + 1)
    }

    /// The planner on a night a runner took every leg.
    fn plan(files: &LegFiles, taken: &[String]) -> Result<Vec<Proposal>, String> {
        super::plan(files, &[], taken)
    }

    /// The run's jobs, holding `source`'s leg on `os` alone, cancelled: before a
    /// runner took it, or on one.
    fn cancelled(os: &str, source: &str, acquired: bool) -> Vec<JobsPage> {
        let name = format!("drift / hermetic (latest, {os}, {})", shard_of(source));
        job(&name, acquired.then_some(1), "cancelled")
    }

    /// The shard `source` runs in, or the first for one no profile names.
    fn shard_of(source: &str) -> usize {
        super::super::shard_of(source).unwrap_or(1)
    }

    /// [`night`], with the same rows from every OS.
    fn everywhere(rows: &[(&str, &str)]) -> LegFiles {
        night(&OSES.iter().map(|&os| (os, rows)).collect::<Vec<_>>())
    }

    /// The verdicts of each named OS's legs, each row from the leg running its
    /// shard; an OS left out uploaded none.
    fn night(oses: &[(&'static str, &[(&str, &str)])]) -> LegFiles {
        let of = |shard, rows: &[(&str, &str)]| Verdicts {
            runs: Vec::new(),
            moved: (rows.iter().filter(|(source, _)| shard_of(source) == shard))
                .map(|(source, version)| Moved {
                    source: (*source).into(),
                    version: (*version).into(),
                })
                .collect(),
        };
        (oses.iter())
            .flat_map(|&(os, rows)| {
                (1..=SHARDS.len()).map(move |shard| (Leg { os, shard }, Ok(of(shard, rows))))
            })
            .collect()
    }

    #[test]
    fn a_release_moved_on_every_os_is_proposed_once() {
        let up = above(codex()).to_string();
        let moved = everywhere(&[("codex", &up)]);
        let proposals = plan(&moved, &[]).expect("a plan");
        assert_eq!(proposals, [Proposal::new("codex", &v(&up), &[])]);
        let noisy = night(&[
            ("macos", &[("nope", &up), ("codex", &up), ("codex", &up)]),
            ("linux", &[("codex", &up)]),
            ("windows", &[("codex", &up)]),
        ]);
        assert_eq!(
            plan(&noisy, &[]).as_ref(),
            Ok(&proposals),
            "rows no profile reads"
        );
        let taken = [proposals[0].title.clone()];
        assert_eq!(plan(&moved, &taken), Ok(vec![]), "proposed or declined");
    }

    #[test]
    fn each_shards_rows_count_toward_its_os() {
        let hermes = profile("hermes").expect("hermes's profile");
        assert_ne!(shard_of(codex().source), shard_of(hermes.source));
        let (codex_up, hermes_up) = (above(codex()).to_string(), above(hermes).to_string());
        let rows: &[(&str, &str)] = &[("codex", &codex_up), ("hermes", &hermes_up)];
        let moved = everywhere(rows);
        assert_eq!(
            plan(&moved, &[]),
            Ok(vec![
                Proposal::new("codex", &v(&codex_up), &[]),
                Proposal::new("hermes", &v(&hermes_up), &[]),
            ])
        );
    }

    #[test]
    fn a_release_at_two_versions_or_at_its_pin_is_not_proposed() {
        let up = above(codex());
        let next = Version::new(up.major, up.minor, up.patch + 1).to_string();
        let up = up.to_string();
        let split = night(&[
            ("macos", &[("codex", &up)]),
            ("linux", &[("codex", &up)]),
            ("windows", &[("codex", &next)]),
        ]);
        assert_eq!(plan(&split, &[]), Ok(vec![]));
        let pin = codex().descriptor().verified_version;
        let at_pin = everywhere(&[("codex", pin)]);
        assert_eq!(plan(&at_pin, &[]), Ok(vec![]));
    }

    #[test]
    fn a_leg_no_runner_took_holds_nothing_back_and_the_pr_names_it() {
        let hermes = profile("hermes").expect("hermes's profile");
        let (codex_up, hermes_up) = (above(codex()).to_string(), above(hermes).to_string());
        let rows: &[(&str, &str)] = &[("codex", &codex_up), ("hermes", &hermes_up)];
        // No runner took its macOS shard 2 leg, hermes's; one took shard 1's, codex's.
        let no_macos = night(&[("linux", rows), ("windows", rows)]);
        let no_macos = emptied(no_macos, "macos", shard_of("codex"));
        let proposals = super::plan(&no_macos, &recorded_jobs(), &[]).expect("a plan");
        assert_eq!(
            proposals,
            [Proposal::new("hermes", &v(&hermes_up), &["macos"])],
            "codex's macOS leg lost its verdicts, which may have been a failure"
        );
        assert!(
            proposals[0]
                .body
                .contains("**No runner took its leg on macos**"),
            "{}",
            proposals[0].body
        );
        let all_ran = Proposal::new("hermes", &v(&hermes_up), &[]);
        assert!(!all_ran.body.contains("No runner"), "{}", all_ran.body);
    }

    #[test]
    fn a_release_waits_for_a_leg_cancelled_on_its_runner_but_for_none_no_runner_took() {
        let up = above(codex()).to_string();
        let without = |os: &str| {
            let rows: &[(&str, &str)] = &[("codex", &up)];
            let ran: Vec<_> = (OSES.iter().filter(|o| **o != os))
                .map(|&o| (o, rows))
                .collect();
            night(&ran)
        };
        for &os in OSES {
            let planned =
                |acquired| super::plan(&without(os), &cancelled(os, "codex", acquired), &[]);
            let untaken = Proposal::new("codex", &v(&up), &[os]);
            assert_eq!(planned(false), Ok(vec![untaken]), "{os}'s leg never ran");
            assert_eq!(planned(true), Ok(vec![]), "{os}'s leg ran");
            // A re-run no runner took leaves the verdicts of the attempt before it.
            let mut rerun = without(os);
            rerun.extend(night(&[(os, &[])]));
            for left in [rerun, emptied(without(os), os, shard_of("codex"))] {
                let planned = super::plan(&left, &cancelled(os, "codex", false), &[]);
                assert_eq!(planned, Ok(vec![]), "{os}'s leg did not pass it: {left:?}");
            }
            // A re-run cancelled on its runner takes back no pass.
            let passed = everywhere(&[("codex", &up)]);
            let planned = super::plan(&passed, &cancelled(os, "codex", true), &[]);
            assert_eq!(planned.expect("a plan").len(), 1, "{os}'s leg passed it");
        }
    }

    #[test]
    fn a_plan_refuses_rows_that_are_not_releases_above_the_pin() {
        let pin = pin::pinned(codex().descriptor()).expect("a pin");
        let below = Version {
            pre: semver::Prerelease::new("rc.1").expect("a prerelease"),
            ..pin
        }
        .to_string();
        for legs in [
            everywhere(&[("codex", "1.x")]),
            everywhere(&[("codex", &below)]),
        ] {
            assert!(plan(&legs, &[]).is_err(), "{legs:?}");
        }
    }

    #[test]
    fn hermetic_yml_runs_every_leg_plan_reads() {
        let yml = workflow("hermetic.yml");
        assert_eq!(
            yml.matches("- { os: ").count(),
            OSES.len(),
            "one runner per OS"
        );
        let shards: Vec<String> = (1..=SHARDS.len()).map(|n| n.to_string()).collect();
        assert!(
            yml.contains(&format!("shard: [{}]", shards.join(", "))),
            "one leg per shard"
        );
        for os in OSES {
            assert!(yml.contains(&format!("- {{ os: {os}, ")), "{os}'s runner");
        }
    }

    #[test]
    fn a_bump_admits_its_pin_fixtures_and_snapshots_alone() {
        let p = codex();
        let sources = relative(&sources_root());
        let fixture = sources.join(p.scenarios[0].fixture(p.source));
        let name = fixture.file_name().expect("a name").to_string_lossy();
        assert!(descriptor_relative(p.source).is_relative());
        assert_eq!(
            repo_root().join(descriptor_relative(p.source)),
            pin::descriptor_path(p.source)
        );
        assert!(admits(p, &descriptor_relative(p.source)));
        assert!(!admits(p, &descriptor_relative("claude-code")));
        assert!(admits(p, &fixture.join("provenance.json")));
        let snap = format!("sources__conformance__codex__{name}.snap");
        let snapshots = relative(&crate::harness::source_home("codex")).join("snapshots");
        assert!(admits(p, &snapshots.join(&snap)));
        let other = profile("claude-code").expect("claude-code's profile");
        assert!(!admits(
            p,
            &sources
                .join(other.scenarios[0].fixture(other.source))
                .join("provenance.json")
        ));
        let theirs = format!("sources__conformance__claude-code__{name}.snap");
        assert!(!admits(p, &snapshots.join(theirs)));
        assert!(!admits(p, &fixture.join("..").join("..").join("build.rs")));
        assert!(!admits(p, Path::new("justfile")));
        assert!(!admits(
            p,
            &relative(&sources_root().join("conformance.rs"))
        ));
    }

    #[test]
    fn a_bump_admits_its_own_manifest_lock_alone() {
        let ag = profile("antigravity").expect("antigravity's profile");
        let lock = relative(&ag.manifest_lock().expect("a manifest lock"));
        assert!(admits(ag, &lock));
        assert!(!admits(codex(), &lock), "a profile without one");
        assert!(!admits(ag, &lock.with_file_name("tool-run.json")));
    }

    #[test]
    fn every_profile_with_a_conformance_scenario_admits_the_snapshot_insta_wrote() {
        let root = repo_root();
        let snapshots: Vec<PathBuf> = PROFILES
            .iter()
            .flat_map(|p| {
                std::fs::read_dir(crate::harness::source_home(p.source).join("snapshots"))
                    .into_iter()
                    .flatten()
                    .map(|e| relative(&e.expect("an entry").path()))
            })
            .collect();
        let scanned = |p: &&Profile| {
            p.scenarios.iter().any(|s| {
                crate::harness::Capture {
                    dir: s.fixture(p.source),
                    source: p.source.to_string(),
                }
                .in_conformance()
            })
        };
        let skipped: Vec<_> = PROFILES
            .iter()
            .filter(|p| !scanned(p))
            .map(|p| p.source)
            .collect();
        // omp's rounds fold their hook keys per platform, so no conformance
        // golden holds them (`tests/sources/omp.rs`).
        assert_eq!(skipped, ["omp"], "a profile left conformance");
        for p in PROFILES.iter().filter(scanned) {
            assert!(
                snapshots
                    .iter()
                    .any(|s| admits(p, s) && root.join(s).is_file()),
                "{}: no committed snapshot carries the name `admits` derives",
                p.source
            );
        }
    }

    #[test]
    fn the_nightly_names_each_patch_where_check_reads_it() {
        let yml = workflow("nightly.yml");
        for (at, count, sites) in [
            ("$SOURCE", 2, "the bump job's write and publish's apply"),
            ("${{ matrix.source }}", 1, "the bump job's upload"),
        ] {
            assert_eq!(yml.matches(&patch_name(at)).count(), count, "{sites}");
        }
    }

    #[test]
    fn the_nightly_reads_every_key_an_admitted_proposal_writes() {
        let yml = workflow("nightly.yml");
        let admitted = serde_json::to_value(Admitted {
            proposal: Proposal::new("codex", &v("1.0.0"), &[]),
            paths: Vec::new(),
        })
        .expect("JSON");
        let read: BTreeSet<&str> = (yml.split("matrix.").skip(1))
            .filter_map(|rest| rest.split(|c: char| !c.is_ascii_lowercase()).next())
            .collect();
        for key in admitted.as_object().expect("an object").keys() {
            assert!(read.contains(key.as_str()), "{key}");
        }
    }

    #[test]
    fn the_nightly_finds_taken_releases_by_the_title_bumps_open_with() {
        assert!(workflow("nightly.yml").contains(&format!("in:title \"{TITLE_PREFIX}\"")));
        assert!(
            Proposal::new("codex", &v("1.0.0"), &[])
                .title
                .starts_with(TITLE_PREFIX)
        );
    }

    fn fixture_path(name: &str) -> PathBuf {
        relative(
            &sources_root()
                .join(codex().scenarios[0].fixture("codex"))
                .join(name),
        )
    }

    #[test]
    fn a_bump_is_judged_by_the_tree_it_left() {
        let before = codex_module();
        let up = above(codex());
        let after = pin::repinned(&before, codex().descriptor(), &up)
            .expect("a repin")
            .expect("a move");
        let ok = [
            descriptor_relative("codex"),
            fixture_path(HOOK_PAYLOADS),
            fixture_path("new.jsonl"),
        ];
        assert_eq!(judge(codex(), &up, &before, &after, &ok), Ok(()));
        let next = Version::new(up.major, up.minor, up.patch + 1);
        assert!(
            judge(codex(), &next, &before, &after, &ok).is_err(),
            "another release"
        );
        let pin = pin::pinned(codex().descriptor()).expect("a pin");
        assert!(
            judge(codex(), &pin, &before, &before, &ok).is_err(),
            "no move"
        );
        let injected = format!("{after}pub fn injected() {{}}\n");
        assert!(
            judge(codex(), &up, &before, &injected, &ok).is_err(),
            "the pin, and code"
        );
        let stray = [descriptor_relative("codex"), PathBuf::from("justfile")];
        assert!(
            judge(codex(), &up, &before, &after, &stray).is_err(),
            "a path no bump owns"
        );
    }
}
