//! What a night's legs reported: the verdicts file each writes and where its runs
//! are, and which leg no runner took. [`bump`](super::bump) and
//! [`issues`](super::issues) both plan from it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::verify::Label;
use super::{Leg, legs, shard_of};
use crate::harness::{files_under, read_json};

/// The file beside a leg's report holding its [`Verdicts`].
pub const VERDICTS: &str = "verdicts.json";

/// What one leg's runs came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdicts {
    /// Each run, in the order it ran.
    pub runs: Vec<RunVerdict>,
    /// Each source that moved.
    pub moved: Vec<Moved>,
}

/// A source whose `latest` passed every scenario, every run reporting it, above
/// its pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moved {
    /// The registered source id.
    pub source: String,
    /// The release it moved to.
    pub version: String,
}

/// The verdicts file each leg uploaded, by the leg `hermetic.yml` named it for,
/// never one it names itself: what it holds is untrusted.
pub type LegFiles = BTreeMap<Leg, std::io::Result<Verdicts>>;

/// The files with `extension` the legs uploaded, under `dir`, where the nightly
/// downloaded them.
fn uploads(dir: &Path, extension: &str) -> impl Iterator<Item = (Leg, PathBuf)> {
    files_under(dir)
        .into_iter()
        .filter(move |file| file.extension().is_some_and(|it| it == extension))
        .filter_map(|file| {
            // Its name, not its artifact's dir: a lone artifact's download has none
            // (download-artifact v8.0.2 `src/download-artifact.ts:188-194`).
            let leg = Leg::from_slug(file.file_stem()?.to_str()?)?;
            Some((leg, file))
        })
}

/// The [`LegFiles`] under `dir`.
pub fn leg_files(dir: &Path) -> LegFiles {
    uploads(dir, "json")
        .map(|(leg, file)| (leg, read_json(&file)))
        .collect()
}

/// Where the runs of each leg that uploaded any are, as the files under `dir` say.
pub fn runs_urls(dir: &Path) -> BTreeMap<Leg, String> {
    uploads(dir, "url")
        .filter_map(|(leg, file)| Some((leg, std::fs::read_to_string(file).ok()?)))
        .filter(|(_, url)| !url.is_empty())
        .collect()
}

/// One run's verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunVerdict {
    /// The profiled source it ran.
    pub source: String,
    /// What the report heads it with: `<source>/<scenario>`, or the source's
    /// runs together.
    pub key: String,
    /// The CLI's `--version`, for one run.
    pub version: Option<String>,
    /// Its worst finding's.
    pub label: Label,
    /// Every finding, worst first.
    pub findings: Vec<(Label, String)>,
}

/// One page of the run's jobs, as `gh api --paginate --slurp` lists
/// [the REST API's](https://docs.github.com/en/rest/actions/workflow-jobs#list-jobs-for-a-workflow-run).
#[derive(Debug, Deserialize)]
pub struct JobsPage {
    pub(super) jobs: Vec<Job>,
}

/// A job of the run: its name is all that says which leg or bump it ran, since a
/// job carries no matrix values (`tests/sources/hermetic/jobs/`).
#[derive(Debug, Deserialize)]
pub(super) struct Job {
    pub(super) name: String,
    runner_id: Option<u64>,
    pub(super) conclusion: Option<String>,
}

impl Job {
    /// Whether no runner took it, so it ran nothing: its runner is then 0, as run
    /// 41662052721's macOS shard 2 leg's is
    /// (`tests/sources/hermetic/jobs/41662052721.json`).
    pub(super) fn unacquired(&self) -> bool {
        self.runner_id.unwrap_or_default() == 0
    }

    pub(super) fn succeeded(&self) -> bool {
        self.conclusion.as_deref() == Some("success")
    }
}

/// What opens a leg's job name before its `<cli>, <os>, <shard>)`, as
/// `hermetic.yml` names it; a caller's job prefixes its own name to it.
const LEG_JOB: &str = "hermetic (";

/// The leg `job` names, if it is one of the matrix's.
fn leg_of(job: &str) -> Option<Leg> {
    let (_, args) = job.strip_suffix(')')?.rsplit_once(LEG_JOB)?;
    let [_cli, os, shard] = args.split(", ").collect::<Vec<_>>()[..] else {
        return None;
    };
    Leg::named(os, shard)
}

/// What a leg reported, in any attempt of the run.
pub(super) enum Reported<'a> {
    /// No file, and no runner took its job.
    Unacquired,
    /// Verdicts of the sources its shard runs.
    Valid(&'a Verdicts),
    /// What it reported in their place: no file, an unreadable one, as a leg that
    /// wrote no verdicts leaves it, or a run its shard does not run.
    Lost(String),
}

impl Reported<'_> {
    pub(super) fn verdicts(&self) -> Option<&Verdicts> {
        match self {
            Self::Valid(v) => Some(v),
            Self::Unacquired | Self::Lost(_) => None,
        }
    }
}

/// What each leg of the matrix reported, given the run's `jobs`.
pub(super) fn by_leg<'a>(files: &'a LegFiles, jobs: &[JobsPage]) -> BTreeMap<Leg, Reported<'a>> {
    let unacquired: BTreeSet<Leg> = (jobs.iter().flat_map(|page| &page.jobs))
        .filter(|job| job.unacquired())
        .filter_map(|job| leg_of(&job.name))
        .collect();
    let of = |leg: Leg| match files.get(&leg) {
        None if unacquired.contains(&leg) => Reported::Unacquired,
        None => Reported::Lost("no verdicts".to_owned()),
        Some(Err(e)) => Reported::Lost(format!("unreadable verdicts: {e}")),
        Some(Ok(v)) => match (v.runs.iter()).find(|r| shard_of(&r.source) != Some(leg.shard)) {
            None => Reported::Valid(v),
            Some(r) => Reported::Lost(format!(
                "a run of {}, which its shard does not run",
                r.source
            )),
        },
    };
    legs().map(|leg| (leg, of(leg))).collect()
}

/// Run 41662052721's jobs, as `gh api --paginate --slurp
/// repos/pixtuoid/pixtuoid/actions/runs/41662052721/jobs` recorded them: no
/// runner took its macOS shard 2 leg, and a runner took each of the others.
#[cfg(test)]
pub(super) fn recorded_jobs() -> Vec<JobsPage> {
    serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/sources/hermetic/jobs/41662052721.json"
    )))
    .expect("the recorded jobs")
}

/// A page holding one job `name`, taken by runner 1 or by none.
#[cfg(test)]
pub(super) fn job(name: &str, runner: Option<u64>, conclusion: &str) -> Vec<JobsPage> {
    serde_json::from_str(&format!(
        r#"[{{"jobs": [{{"name": "{name}", "runner_id": {}, "conclusion": "{conclusion}"}}]}}]"#,
        runner.unwrap_or_default()
    ))
    .expect("a page of jobs")
}

/// `files`, but that this leg's file is empty: it ran, and wrote no verdicts.
#[cfg(test)]
pub(super) fn emptied(mut files: LegFiles, os: &'static str, shard: usize) -> LegFiles {
    files.insert(Leg { os, shard }, Err(std::io::Error::other("EOF")));
    files
}

#[cfg(test)]
mod tests {
    use super::super::workflow;
    use super::*;

    #[test]
    fn a_job_names_its_leg_by_its_matrix_values() {
        let yml = workflow("hermetic.yml");
        assert!(
            yml.contains(&format!(
                "name: {LEG_JOB}${{{{ inputs.cli }}}}, ${{{{ matrix.os }}}}, ${{{{ matrix.shard }}}})"
            )),
            "the name `leg_of` reads"
        );
        assert_eq!(
            leg_of("drift / hermetic (latest, macos, 2)"),
            Some(Leg {
                os: "macos",
                shard: 2,
            })
        );
        for other in [
            "hermetic build (macos-latest)",
            "drift / hermetic (latest, macos, 9)",
            "drift / hermetic (latest, plan9, 1)",
        ] {
            assert_eq!(leg_of(other), None, "{other}");
        }
    }

    #[test]
    fn a_file_is_the_leg_its_name_gives_and_one_named_for_none_is_skipped() {
        let yml = workflow("hermetic.yml");
        for line in [
            "LEG: ${{ matrix.os }}-${{ matrix.shard }}",
            "RUNS_URL: ${{ steps.runs.outputs.artifact-url }}",
            r#"cp target/hermetic/runs/verdicts.json "target/hermetic/$LEG.json""#,
            r#"printf '%s' "$RUNS_URL" >"target/hermetic/$LEG.url""#,
        ] {
            assert!(yml.contains(&format!(" {line}\n")), "no `{line}`");
        }
        let dir = tempfile::tempdir().expect("a tempdir");
        let url = "https://github.com/o/r/actions/runs/1/artifacts/9";
        for (file, text) in [
            ("macos-1.json", r#"{"runs": [], "moved": []}"#),
            ("macos-1.url", ""),
            ("hermetic-verdicts-1-linux-2/linux-2.json", ""),
            ("hermetic-verdicts-1-linux-2/linux-2.url", url),
            ("verdicts.json", ""),
            ("macos-9.url", url),
        ] {
            let file = dir.path().join(file);
            std::fs::create_dir_all(file.parent().expect("a dir")).expect("its dir");
            std::fs::write(file, text).expect("the file");
        }
        let read: Vec<(String, bool)> = (leg_files(dir.path()).iter())
            .map(|(leg, file)| (leg.to_string(), file.is_ok()))
            .collect();
        assert_eq!(
            read,
            [
                ("linux, shard 2".into(), false),
                ("macos, shard 1".into(), true)
            ]
        );
        let linux = Leg::named("linux", "2").expect("a leg");
        assert_eq!(runs_urls(dir.path()), BTreeMap::from([(linux, url.into())]));
    }
}
