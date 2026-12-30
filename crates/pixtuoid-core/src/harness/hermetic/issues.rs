//! The nightly's issues: one per source a leg judged anything but Pass or whose
//! pin bump failed, one per leg with no valid verdicts, one per failed job of its
//! `ci-builds.yml` and `site.yml` calls, and what each night does to them. The
//! workflow only carries a [`Plan`] out with `gh`. Every input is
//! untrusted, since the legs ran just-published CLIs: what one could forge is a
//! `hermetic`-labelled issue's text, whether it is open, and which release
//! [`bump`](super::bump) records, never code.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::verify::Label;
use super::{Leg, OSES, legs, shard_of};
use crate::harness::{files_under, read_json};

/// The file beside a leg's report holding its [`Verdicts`].
pub const VERDICTS: &str = "verdicts.json";

/// What one leg's runs came to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verdicts {
    /// Its OS, as [`std::env::consts::OS`] spells it.
    pub os: String,
    /// Its shard, counting from 1 as `--shard` does; none for a run of every
    /// shard.
    pub shard: Option<usize>,
    /// Each run, in the order it ran.
    pub runs: Vec<RunVerdict>,
    /// Each source that moved.
    pub moved: Vec<Moved>,
}

/// A source whose `latest` passed every scenario, every run reporting it, above
/// its pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Moved {
    /// The registered source id.
    pub source: String,
    /// The release it moved to.
    pub version: String,
}

/// Every leg's [`VERDICTS`] under `dir`, where the nightly downloaded them.
pub fn reported_under(dir: &Path) -> Vec<std::io::Result<Verdicts>> {
    // One leg's download lands flat, several each in its artifact's dir
    // (download-artifact v8.0.2 `src/download-artifact.ts:188-194`).
    files_under(dir)
        .into_iter()
        .filter(|file| file.file_name().is_some_and(|n| n == VERDICTS))
        .map(|file| read_json(&file))
        .collect()
}

/// One run's verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
    jobs: Vec<Job>,
}

/// A job of the run: its name is all that says which leg or bump it ran, since a
/// job carries no matrix values (`tests/sources/hermetic/jobs/`).
#[derive(Debug, Deserialize)]
struct Job {
    name: String,
    runner_id: Option<u64>,
    conclusion: Option<String>,
    #[serde(default)]
    steps: Vec<serde::de::IgnoredAny>,
}

impl Job {
    /// Whether GitHub cancelled it for want of a runner, so it ran nothing: it
    /// then has runner 0 and no step, as run 41662052721's macOS shard 2 leg
    /// (`tests/sources/hermetic/jobs/41662052721.json`). A failed one is a
    /// failure, runner or not.
    fn unacquired(&self) -> bool {
        self.conclusion.as_deref() == Some("cancelled")
            && self.runner_id.unwrap_or_default() == 0
            && self.steps.is_empty()
    }

    fn succeeded(&self) -> bool {
        self.conclusion.as_deref() == Some("success")
    }
}

/// One page of the run's uploads, as `gh api --paginate --slurp` lists
/// [the REST API's](https://docs.github.com/en/rest/actions/artifacts#list-workflow-run-artifacts).
#[derive(Debug, Deserialize)]
pub struct ArtifactsPage {
    artifacts: Vec<Artifact>,
}

/// An upload of the run, whose name says which leg's it is
/// (`tests/sources/hermetic/artifacts/`).
#[derive(Debug, Deserialize)]
struct Artifact {
    id: u64,
    name: String,
}

/// What opens the name of the artifact a leg uploads its runs in, before its
/// `<run>-<attempt>-<os>-<shard>`, as `hermetic.yml` names it.
const RUNS_ARTIFACT: &str = "hermetic-runs-";

/// The attempt `artifact` names and the leg whose runs it holds, if it holds any.
fn runs_of(artifact: &str) -> Option<(u32, Leg)> {
    let name = artifact.strip_prefix(RUNS_ARTIFACT)?;
    let [_run, attempt, os, shard] = name.split('-').collect::<Vec<_>>()[..] else {
        return None;
    };
    Some((attempt.parse().ok()?, Leg::named(os, shard)?))
}

/// Where the runs each leg uploaded last are, as the upload's own `artifact-url`
/// spells it
/// (<https://github.com/actions/upload-artifact/blob/v7.0.2/src/shared/upload-artifact.ts#L25>).
/// A job output can't carry it: a matrix with a leg no runner took hands its
/// caller none (<https://github.com/pixtuoid/pixtuoid/actions/runs/52556529051>).
fn runs_urls(artifacts: &[ArtifactsPage], run_url: &str) -> BTreeMap<Leg, String> {
    let mut last: BTreeMap<Leg, (u32, u64)> = BTreeMap::new();
    for artifact in artifacts.iter().flat_map(|page| &page.artifacts) {
        if let Some((attempt, leg)) = runs_of(&artifact.name) {
            let kept = last.entry(leg).or_default();
            *kept = (*kept).max((attempt, artifact.id));
        }
    }
    last.into_iter()
        .map(|(leg, (_, id))| (leg, format!("{run_url}/artifacts/{id}")))
        .collect()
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

/// What `nightly.yml` names its calls of `ci-builds.yml` and `site.yml`, each of
/// whose jobs GitHub names `<call> / <job>`.
const CALLS: [&str; 2] = ["Builds & Packaging", "Site"];

/// Whether `job` is one of [`CALLS`]'.
fn called(job: &str) -> bool {
    job.split_once(" / ")
        .is_some_and(|(call, _)| CALLS.contains(&call))
}

/// What opens a bump job's name before its source, as `nightly.yml` names it.
const BUMP_JOB: &str = "bump ";

/// The profiled source `job` is the bump of, if it is one. GitHub leaves the name
/// of a matrix it skipped unexpanded, which names none
/// (`tests/sources/hermetic/jobs/41662052721.json`).
fn bump_of(job: &str) -> Option<&str> {
    job.strip_prefix(BUMP_JOB)
        .filter(|source| shard_of(source).is_some())
}

/// The job that picks the night's bumps, as `nightly.yml` names it.
const PICK_JOB: &str = "plan the pin bumps";

/// A `hermetic`-labelled issue, as `gh issue list --json number,state,body`
/// lists it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Issue {
    pub(crate) number: u64,
    pub(crate) state: State,
    /// Its body, whose marker says which of the plan's it is.
    pub(crate) body: String,
}

/// An issue's state, as `gh` spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub(crate) enum State {
    /// Open.
    Open,
    /// Closed.
    Closed,
}

/// What a night does to one issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "do", rename_all = "lowercase")]
pub(crate) enum Action {
    /// Open an issue.
    Open {
        /// Its title.
        title: String,
        /// Its body, marker first.
        body: String,
    },
    /// Comment on an open one.
    Comment {
        /// Which.
        number: u64,
        /// The comment.
        body: String,
    },
    /// Reopen a closed one, then comment on it.
    Reopen {
        /// Which.
        number: u64,
        /// The comment.
        body: String,
    },
    /// Comment on an open one, then close it.
    Close {
        /// Which.
        number: u64,
        /// The comment.
        body: String,
    },
}

/// A night's filing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Plan {
    /// Each issue's action, in order.
    pub(crate) actions: Vec<Action>,
    /// Why the night's verdicts are incomplete, but for a leg cancelled for want
    /// of a runner ([`Plan::unacquired`]); any entry turns the filing red.
    pub(crate) lost: Vec<String>,
    /// Each leg, bump or called job cancelled for want of a runner, as run
    /// 41662052721's macOS shard 2 leg; the filing logs each as a warning.
    pub(crate) unacquired: Vec<String>,
}

/// What one of the plan's issues is about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Subject {
    Source(String),
    Leg(Leg),
    /// A job of [`CALLS`]', by its name.
    Job(String),
}

/// What opens the hidden line of a source's issue body, before the source.
const SOURCE_MARKER: &str = "<!-- hermetic-source: ";
/// What opens the hidden line of a leg's issue body, before `<os>-<shard>`.
const LEG_MARKER: &str = "<!-- hermetic-leg: ";
/// What opens the hidden line of a called job's issue body, before its name.
const JOB_MARKER: &str = "<!-- nightly-job: ";
/// What closes any hidden line.
const MARKER_END: &str = " -->";

impl Subject {
    /// The hidden line that names it in its issue's body: a title someone
    /// else writes can look the same.
    fn marker(&self) -> String {
        match self {
            Self::Source(source) => format!("{SOURCE_MARKER}{source}{MARKER_END}"),
            Self::Leg(leg) => format!("{LEG_MARKER}{}-{}{MARKER_END}", leg.os, leg.shard),
            Self::Job(job) => format!("{JOB_MARKER}{job}{MARKER_END}"),
        }
    }

    /// The subject `body`'s marker names, if it has one.
    fn of(body: &str) -> Option<Self> {
        body.lines().find_map(|line| {
            let line = line.trim().strip_suffix(MARKER_END)?;
            if let Some(source) = line.strip_prefix(SOURCE_MARKER) {
                return Some(Self::Source(source.to_owned()));
            }
            if let Some(job) = line.strip_prefix(JOB_MARKER) {
                return Some(Self::Job(job.to_owned()));
            }
            let (os, shard) = line.strip_prefix(LEG_MARKER)?.rsplit_once('-')?;
            Leg::named(os, shard).map(Self::Leg)
        })
    }

    pub(super) fn title(&self) -> String {
        match self {
            Self::Source(source) => format!("hermetic: {source}"),
            Self::Leg(leg) => format!("hermetic: {leg} has no valid verdicts"),
            Self::Job(job) => format!("nightly: {job} failed"),
        }
    }
}

/// One leg's night, as its verdicts and its uploads tell it.
struct Night<'a> {
    reported: Reported<'a>,
    runs_url: Option<String>,
}

/// What a leg reported.
pub(super) enum Reported<'a> {
    Missing,
    /// Nothing, since GitHub cancelled its job for want of a runner. It counts
    /// only while every file uploaded is some leg's: one that isn't may be what
    /// an earlier attempt of this leg left.
    Unacquired,
    /// Verdicts of the sources its shard runs.
    Valid(&'a Verdicts),
    /// Verdicts it could not have reported, and why: a leg's are untrusted.
    Invalid(String),
}

impl Reported<'_> {
    pub(super) fn verdicts(&self) -> Option<&Verdicts> {
        match self {
            Self::Valid(v) => Some(v),
            Self::Missing | Self::Unacquired | Self::Invalid(_) => None,
        }
    }
}

/// What each leg of the matrix reported, given every verdicts file they uploaded
/// and the run's `jobs`, and why each file that is no leg's was refused.
pub(super) fn by_leg<'a>(
    reported: &'a [std::io::Result<Verdicts>],
    jobs: &[JobsPage],
) -> (BTreeMap<Leg, Reported<'a>>, Vec<String>) {
    let mut legs: BTreeMap<Leg, Reported<'_>> =
        legs().map(|leg| (leg, Reported::Missing)).collect();
    let mut lost = Vec::new();
    for v in reported {
        let v = match v {
            Ok(v) => v,
            Err(e) => {
                lost.push(format!("unreadable verdicts: {e}"));
                continue;
            }
        };
        let Some((leg, was)) = legs
            .iter_mut()
            .find(|(leg, _)| leg.os == v.os && Some(leg.shard) == v.shard)
        else {
            let shard = v.shard.map_or("no shard".into(), |n| format!("shard {n}"));
            lost.push(format!(
                "verdicts named no leg of the matrix: {}, {shard}",
                v.os
            ));
            continue;
        };
        let stray = v
            .runs
            .iter()
            .find(|r| shard_of(&r.source) != Some(leg.shard));
        *was = match (&*was, stray) {
            (Reported::Missing, None) => Reported::Valid(v),
            (Reported::Missing, Some(r)) => Reported::Invalid(format!(
                "a run of {}, which its shard does not run",
                r.source
            )),
            _ => Reported::Invalid("its verdicts twice".into()),
        };
    }
    if lost.is_empty() {
        let unacquired = jobs
            .iter()
            .flat_map(|page| &page.jobs)
            .filter(|job| job.unacquired())
            .filter_map(|job| leg_of(&job.name));
        for leg in unacquired {
            if let Some(was @ Reported::Missing) = legs.get_mut(&leg) {
                *was = Reported::Unacquired;
            }
        }
    }
    (legs, lost)
}

/// What to do with the `hermetic` issues `issues`, given the run's `artifacts`
/// and `jobs`, every verdicts file the legs uploaded and the run's URL. A leg that
/// uploaded no verdicts is lost, unless it is `Reported::Unacquired`, and so is
/// one that uploaded them twice or of a source its shard does not run: each files
/// an issue of its own. A profiled source's closes only on a night every file is
/// some leg's and no leg is lost, every leg running it reported its runs, each
/// Pass, the bumps were picked, and a runner took its own, if it had one; a leg's,
/// once it reported again; a called job's, once it passed.
pub fn plan(
    artifacts: &[ArtifactsPage],
    jobs: &[JobsPage],
    reported: &[std::io::Result<Verdicts>],
    issues: &[Issue],
    run_url: &str,
) -> Plan {
    let (legs, mut lost) = by_leg(reported, jobs);
    let mut runs_urls = runs_urls(artifacts, run_url);
    let nights: BTreeMap<Leg, Night<'_>> = legs
        .into_iter()
        .map(|(leg, reported)| {
            let runs_url = runs_urls.remove(&leg);
            (leg, Night { reported, runs_url })
        })
        .collect();

    let mut ours: BTreeMap<Subject, &Issue> = BTreeMap::new();
    for issue in issues {
        let Some(subject) = Subject::of(&issue.body) else {
            continue;
        };
        let kept = ours.entry(subject).or_insert(issue);
        let open = |i: &Issue| i.state == State::Open;
        if (open(issue), issue.number) > (open(kept), kept.number) {
            *kept = issue;
        }
    }

    let mut filed: BTreeMap<Subject, String> = BTreeMap::new();
    let mut failing: BTreeMap<&str, Vec<(Leg, &RunVerdict)>> = BTreeMap::new();
    for (leg, night) in &nights {
        for r in night.reported.verdicts().iter().flat_map(|v| &v.runs) {
            if r.label > Label::Pass {
                failing.entry(&r.source).or_default().push((*leg, r));
            }
        }
    }
    for (source, rows) in failing {
        filed.insert(
            Subject::Source(source.to_owned()),
            source_note(&rows, &nights, run_url),
        );
    }
    let mut unacquired = Vec::new();
    let mut untaken_bumps = BTreeSet::new();
    let mut bumps_picked = true;
    let mut passed: BTreeSet<&str> = BTreeSet::new();
    for job in jobs.iter().flat_map(|page| &page.jobs) {
        if called(&job.name) {
            match job.conclusion.as_deref() {
                Some("success") => {
                    passed.insert(&job.name);
                }
                Some("skipped") => {}
                _ if job.unacquired() => {
                    unacquired.push(format!("{} got no runner, so it ran nothing", job.name));
                }
                _ => {
                    filed.insert(
                        Subject::Job(job.name.clone()),
                        format!("**Failed** in {run_url}.\n"),
                    );
                }
            }
            continue;
        }
        let Some(source) = bump_of(&job.name) else {
            bumps_picked &= job.name != PICK_JOB || job.succeeded();
            continue;
        };
        if job.unacquired() {
            unacquired.push(format!("{} got no runner, so it ran nothing", job.name));
            untaken_bumps.insert(source);
        } else if !job.succeeded() {
            *filed.entry(Subject::Source(source.to_owned())).or_default() += &format!(
                "\n**Not bumped** in {run_url}: the job `{}` failed, so {source}'s pin and recordings stay on the older release.\n",
                job.name
            );
        }
    }
    for (leg, night) in &nights {
        let why = match &night.reported {
            Reported::Unacquired => {
                unacquired.push(format!("{leg} got no runner, so it ran nothing"));
                continue;
            }
            Reported::Missing => "reported no verdicts".to_owned(),
            Reported::Invalid(what) => format!("reported {what}"),
            Reported::Valid(_) => continue,
        };
        lost.push(format!("{leg} {why}"));
        let runs =
            (night.runs_url.as_ref()).map_or(String::new(), |url| format!(" [Its runs.]({url})"));
        filed.insert(
            Subject::Leg(*leg),
            format!("**Lost** on {leg}, in {run_url}: the leg {why}, so no verdict says what it ran.{runs}\n"),
        );
    }

    let mut actions = Vec::new();
    for (subject, note) in &filed {
        actions.push(match ours.get(subject) {
            Some(issue) if issue.state == State::Open => Action::Comment {
                number: issue.number,
                body: note.clone(),
            },
            Some(issue) => Action::Reopen {
                number: issue.number,
                body: note.clone(),
            },
            None => Action::Open {
                title: subject.title(),
                body: format!("{}\n{note}", subject.marker()),
            },
        });
    }
    for (subject, issue) in &ours {
        if issue.state != State::Open || filed.contains_key(subject) {
            continue;
        }
        let body = match subject {
            Subject::Leg(leg) if nights[leg].reported.verdicts().is_some() => {
                format!("{leg} reported its verdicts in {run_url}.")
            }
            Subject::Job(job) if passed.contains(job.as_str()) => {
                format!("It passed in {run_url}.")
            }
            Subject::Source(source)
                if lost.is_empty()
                    && reported_on_every_leg(source, &nights)
                    && bumps_picked
                    && !untaken_bumps.contains(source.as_str()) =>
            {
                format!("Every leg that runs {source} judged each of its runs Pass in {run_url}.")
            }
            _ => continue,
        };
        actions.push(Action::Close {
            number: issue.number,
            body,
        });
    }
    Plan {
        actions,
        lost,
        unacquired,
    }
}

/// Whether every leg of [`OSES`] on the shard that runs `source` reported its runs.
fn reported_on_every_leg(source: &str, nights: &BTreeMap<Leg, Night<'_>>) -> bool {
    let Some(shard) = shard_of(source) else {
        return false;
    };
    OSES.iter().all(|&os| {
        nights[&Leg { os, shard }]
            .reported
            .verdicts()
            .is_some_and(|v| v.runs.iter().any(|r| r.source == source))
    })
}

/// A failing source's note: its worst label and legs, then each run not
/// labelled Pass with each leg's version, label, findings and runs.
fn source_note(
    rows: &[(Leg, &RunVerdict)],
    nights: &BTreeMap<Leg, Night<'_>>,
    run_url: &str,
) -> String {
    let worst = rows
        .iter()
        .map(|(_, r)| r.label)
        .max()
        .unwrap_or(Label::Pass);
    let mut legs: Vec<String> = rows.iter().map(|(leg, _)| leg.to_string()).collect();
    legs.dedup();
    let mut by_key: BTreeMap<&str, Vec<&(Leg, &RunVerdict)>> = BTreeMap::new();
    for row in rows {
        by_key.entry(&row.1.key).or_default().push(row);
    }
    let mut note = format!("**{worst:?}** on {}, in {run_url}.\n", legs.join("; "));
    for (key, rows) in by_key {
        note += &format!("\n### {key}\n");
        for (leg, r) in rows {
            let version = r
                .version
                .as_ref()
                .map_or(String::new(), |v| format!(" ({v})"));
            let runs = (nights[leg].runs_url.as_ref())
                .map_or(String::new(), |url| format!(" · [its runs]({url})"));
            note += &format!("\n#### {leg}{version}: {:?}{runs}\n", r.label);
            for (label, finding) in &r.findings {
                note += &format!("- {label:?}: {finding}\n");
            }
        }
    }
    note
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
    let steps = if runner.is_some() { "[{}]" } else { "[]" };
    serde_json::from_str(&format!(
        r#"[{{"jobs": [{{"name": "{name}", "runner_id": {}, "steps": {steps},
            "conclusion": "{conclusion}"}}]}}]"#,
        runner.unwrap_or_default()
    ))
    .expect("a page of jobs")
}

#[cfg(test)]
mod tests {
    use super::super::SHARDS;
    use super::super::workflow;
    use super::*;

    const RUN: &str = "https://github.com/o/r/actions/runs/1";

    /// The planner on a night a runner took every leg.
    fn plan(
        artifacts: &[ArtifactsPage],
        reported: &[std::io::Result<Verdicts>],
        issues: &[Issue],
        run_url: &str,
    ) -> Plan {
        super::plan(artifacts, &[], reported, issues, run_url)
    }

    /// Run 52797896560's uploads while its last bump ran, as `gh api --paginate
    /// --slurp repos/pixtuoid/pixtuoid/actions/runs/52797896560/artifacts` recorded
    /// them: each leg's runs and its verdicts, and the other nine bumps' patches.
    fn recorded_uploads() -> Vec<ArtifactsPage> {
        serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/sources/hermetic/artifacts/52797896560.json"
        )))
        .expect("the recorded uploads")
    }

    fn run(source: &str, scenario: &str, label: Label, finding: &str) -> RunVerdict {
        RunVerdict {
            source: source.into(),
            key: format!("{source}/{scenario}"),
            version: Some("1.0".into()),
            label,
            findings: if label == Label::Pass {
                Vec::new()
            } else {
                vec![(label, finding.into())]
            },
        }
    }

    /// Every leg's verdicts: each source of its shard Pass but those `edit`
    /// rewrites.
    fn night(edit: impl Fn(&str, &mut Vec<RunVerdict>)) -> Vec<std::io::Result<Verdicts>> {
        legs()
            .map(|leg| {
                let mut runs: Vec<RunVerdict> = SHARDS[leg.shard - 1]
                    .iter()
                    .map(|source| run(source, "tool-run", Label::Pass, ""))
                    .collect();
                edit(leg.os, &mut runs);
                Ok(Verdicts {
                    os: leg.os.into(),
                    shard: Some(leg.shard),
                    runs,
                    moved: Vec::new(),
                })
            })
            .collect()
    }

    fn without(
        reported: Vec<std::io::Result<Verdicts>>,
        os: &str,
        shard: usize,
    ) -> Vec<std::io::Result<Verdicts>> {
        reported
            .into_iter()
            .filter(|v| !matches!(v, Ok(v) if v.os == os && v.shard == Some(shard)))
            .collect()
    }

    fn issue(number: u64, state: State, subject: &Subject) -> Issue {
        Issue {
            number,
            state,
            body: format!("{}\nbody", subject.marker()),
        }
    }

    fn hermes() -> Subject {
        Subject::Source("hermes".into())
    }

    fn hermes_shard() -> usize {
        shard_of("hermes").expect("a sharded source")
    }

    /// On hermes's legs: its tool-run Fails on every OS, and its permission
    /// is Blocked on macOS alone.
    fn hermes_fails(os: &str, runs: &mut Vec<RunVerdict>) {
        if !runs.iter().any(|r| r.source == "hermes") {
            return;
        }
        runs.retain(|r| r.source != "hermes");
        runs.push(run(
            "hermes",
            "tool-run",
            Label::Fail,
            "no on_session_finalize",
        ));
        if os == "macos" {
            runs.push(run(
                "hermes",
                "permission",
                Label::Blocked,
                "the turn's driver gave up on it (exit 3, 3 model requests): the screen stood still",
            ));
        }
    }

    fn closes(plan: &Plan, number: u64) -> bool {
        plan.actions
            .iter()
            .any(|a| matches!(a, Action::Close { number: n, .. } if *n == number))
    }

    #[test]
    fn a_failing_source_opens_one_issue_naming_each_run_its_legs_and_their_runs() {
        let shard = hermes_shard();
        let mut uploads = recorded_uploads();
        for page in &mut uploads {
            page.artifacts.retain(|a| !a.name.contains("windows"));
        }
        let macos = &runs_urls(&uploads, RUN)[&Leg { os: "macos", shard }];
        let plan = plan(&uploads, &night(hermes_fails), &[], RUN);
        let [Action::Open { title, body }] = &plan.actions[..] else {
            panic!("one issue for the one failing source: {:?}", plan.actions);
        };
        assert_eq!(title, "hermetic: hermes");
        assert!(body.starts_with(&hermes().marker()), "{body}");
        for line in [
            format!("**Fail** on linux, shard {shard}; macos, shard {shard}; windows, shard {shard}, in {RUN}."),
            "### hermes/tool-run".into(),
            "### hermes/permission".into(),
            format!("#### macos, shard {shard} (1.0): Fail · [its runs]({macos})"),
            format!("#### windows, shard {shard} (1.0): Fail"),
            "- Fail: no on_session_finalize".into(),
            "- Blocked: the turn's driver gave up on it (exit 3, 3 model requests): the screen stood still".into(),
        ] {
            assert!(body.lines().any(|l| l == line), "no `{line}` in:\n{body}");
        }
        assert!(plan.lost.is_empty());
    }

    #[test]
    fn a_wide_outage_opens_one_issue_per_source() {
        let outage = night(|_, runs| {
            for r in runs.iter_mut() {
                *r = run(
                    &r.source.clone(),
                    "tool-run",
                    Label::Blocked,
                    "npm view failed",
                );
            }
            let extra: Vec<RunVerdict> = runs
                .iter()
                .map(|r| {
                    run(
                        &r.source,
                        "lifecycle",
                        Label::Blocked,
                        "its tool-run run was not judged",
                    )
                })
                .collect();
            runs.extend(extra);
        });
        let plan = plan(&[], &outage, &[], RUN);
        assert_eq!(
            plan.actions.len(),
            super::super::PROFILES.len(),
            "{:?}",
            plan.actions
        );
    }

    #[test]
    fn a_source_with_an_issue_comments_on_it_or_reopens_it() {
        let open = [
            issue(3, State::Open, &hermes()),
            issue(7, State::Closed, &hermes()),
        ];
        let commented = plan(&[], &night(hermes_fails), &open, RUN);
        assert!(
            matches!(&commented.actions[..], [Action::Comment { number: 3, .. }]),
            "the open one, though a closed one is newer: {:?}",
            commented.actions
        );
        let closed = [
            issue(3, State::Closed, &hermes()),
            issue(5, State::Closed, &hermes()),
        ];
        let reopened = plan(&[], &night(hermes_fails), &closed, RUN);
        assert!(
            matches!(&reopened.actions[..], [Action::Reopen { number: 5, .. }]),
            "the newest closed one, never a duplicate: {:?}",
            reopened.actions
        );
    }

    #[test]
    fn a_source_issue_closes_only_on_a_pass_every_leg_reported() {
        let open = [issue(7, State::Open, &hermes())];
        let closes =
            |reported: &[std::io::Result<Verdicts>]| closes(&plan(&[], reported, &open, RUN), 7);
        assert!(closes(&night(|_, _| {})), "each of its legs judged it Pass");
        let other = 3 - hermes_shard();
        assert!(
            !closes(&without(night(|_, _| {}), "macos", other)),
            "a lost leg's runs are unknown"
        );
        assert!(
            !closes(&without(night(|_, _| {}), "windows", hermes_shard())),
            "a leg that reported nothing"
        );
        let absent = night(|os, runs| {
            if os == "windows" {
                runs.retain(|r| r.source != "hermes");
            }
        });
        assert!(!closes(&absent), "a leg that never judged it");
        let new = night(|os, runs| {
            if os == "windows" {
                for r in runs.iter_mut().filter(|r| r.source == "hermes") {
                    *r = run("hermes", "tool-run", Label::New, "/type: `x`");
                }
            }
        });
        assert!(!closes(&new), "a run that passed with a New finding");
        let renamed = [issue(8, State::Open, &Subject::Source("gone".into()))];
        assert!(
            plan(&[], &night(|_, _| {}), &renamed, RUN)
                .actions
                .is_empty(),
            "a source no shard runs has no leg to pass on"
        );
    }

    #[test]
    fn a_leg_that_reported_no_verdicts_files_its_own_issue_and_closes_no_source_issue() {
        let unreported = without(without(night(|_, _| {}), "macos", 1), "windows", 2);
        let open = [issue(7, State::Open, &hermes())];
        let plan = plan(&recorded_uploads(), &unreported, &open, RUN);
        assert_eq!(
            plan.lost,
            [
                "macos, shard 1 reported no verdicts",
                "windows, shard 2 reported no verdicts",
            ]
        );
        let opened: Vec<(&str, &str)> = plan
            .actions
            .iter()
            .filter_map(|a| match a {
                Action::Open { title, body } => Some((title.as_str(), body.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            opened.iter().map(|(title, _)| *title).collect::<Vec<_>>(),
            [
                "hermetic: macos, shard 1 has no valid verdicts",
                "hermetic: windows, shard 2 has no valid verdicts",
            ]
        );
        assert!(
            opened[0].1.contains(&format!(
                "**Lost** on macos, shard 1, in {RUN}: the leg reported no verdicts, so no \
                 verdict says what it ran. [Its runs.]({RUN}/artifacts/18263302965)"
            )),
            "{}",
            opened[0].1
        );
        assert!(!closes(&plan, 7));
    }

    #[test]
    fn a_leg_no_runner_took_files_nothing_and_its_issue_stays_as_it_is() {
        let source_on = |shard: usize| Subject::Source(SHARDS[shard - 1][0].into());
        let leg = Subject::Leg(Leg {
            os: "macos",
            shard: 2,
        });
        for state in [State::Open, State::Closed] {
            let issues = [
                issue(1, state, &leg),
                issue(2, State::Open, &source_on(1)),
                issue(3, State::Open, &source_on(2)),
            ];
            let plan = super::plan(
                &[],
                &recorded_jobs(),
                &without(night(|_, _| {}), "macos", 2),
                &issues,
                RUN,
            );
            assert!(plan.lost.is_empty(), "{:?}", plan.lost);
            assert_eq!(
                plan.unacquired,
                ["macos, shard 2 got no runner, so it ran nothing"]
            );
            assert_eq!(
                plan.actions,
                [Action::Close {
                    number: 2,
                    body: format!(
                        "Every leg that runs {} judged each of its runs Pass in {RUN}.",
                        SHARDS[0][0]
                    ),
                }],
                "only shard 1's source, which every leg running it reported, closes"
            );
        }
    }

    #[test]
    fn a_leg_no_runner_took_is_lost_on_a_night_a_file_is_no_legs() {
        let mut reported = without(night(|_, _| {}), "macos", 2);
        reported.push(Err(std::io::Error::other("verdicts.json: EOF")));
        let plan = super::plan(&[], &recorded_jobs(), &reported, &[], RUN);
        assert_eq!(
            plan.lost,
            [
                "unreadable verdicts: verdicts.json: EOF",
                "macos, shard 2 reported no verdicts",
            ]
        );
        assert!(plan.unacquired.is_empty(), "{:?}", plan.unacquired);
    }

    #[test]
    fn a_leg_a_runner_took_that_reported_no_verdicts_is_lost() {
        let plan = super::plan(
            &[],
            &recorded_jobs(),
            &without(night(|_, _| {}), "macos", 1),
            &[],
            RUN,
        );
        assert_eq!(plan.lost, ["macos, shard 1 reported no verdicts"]);
        assert!(plan.unacquired.is_empty());
        assert!(matches!(
            &plan.actions[..],
            [Action::Open { title, .. }] if title == "hermetic: macos, shard 1 has no valid verdicts"
        ));
    }

    #[test]
    fn a_failed_bump_files_its_source_though_every_leg_passed() {
        let plan_with = |jobs: &[JobsPage], edit: fn(&str, &mut Vec<RunVerdict>)| {
            super::plan(&[], jobs, &night(edit), &[], RUN)
        };
        for conclusion in ["failure", "timed_out"] {
            let plan = plan_with(&job("bump hermes", Some(1), conclusion), |_, _| {});
            let [Action::Open { title, body }] = &plan.actions[..] else {
                panic!("one issue for the bump: {:?}", plan.actions);
            };
            assert_eq!(title, "hermetic: hermes");
            assert!(body.contains("**Not bumped**"), "{body}");
        }
        let both = plan_with(&job("bump hermes", Some(1), "failure"), hermes_fails);
        let [Action::Open { body, .. }] = &both.actions[..] else {
            panic!("one issue for the source: {:?}", both.actions);
        };
        assert!(
            body.contains("**Fail** on") && body.contains("**Not bumped**"),
            "{body}"
        );
    }

    #[test]
    fn a_called_job_files_its_failure_and_closes_it_once_it_passes() {
        let name = "Site / demos · build · e2e";
        let subject = Subject::Job(name.into());
        let open = [issue(7, State::Open, &subject)];
        let plan_with = |jobs: &[JobsPage], issues: &[Issue]| {
            super::plan(&[], jobs, &night(|_, _| {}), issues, RUN)
        };
        let failed = plan_with(&job(name, Some(1), "failure"), &[]);
        let [Action::Open { title, body }] = &failed.actions[..] else {
            panic!("one issue for the job: {:?}", failed.actions);
        };
        assert_eq!(title, "nightly: Site / demos · build · e2e failed");
        assert!(body.starts_with(&subject.marker()), "{body}");
        assert!(closes(&plan_with(&job(name, Some(1), "success"), &open), 7));
        // A skipped job has no runner either.
        let skipped = plan_with(&job(name, None, "skipped"), &open);
        assert!(skipped.actions.is_empty() && skipped.unacquired.is_empty());
        let untaken = plan_with(&job(name, None, "cancelled"), &open);
        assert!(untaken.actions.is_empty(), "{:?}", untaken.actions);
        assert_eq!(
            untaken.unacquired,
            [format!("{name} got no runner, so it ran nothing")]
        );
        let unstarted = plan_with(&job(name, None, "failure"), &[]);
        assert_eq!(unstarted.actions.len(), 1, "a failure files, runner or not");
        let other = plan_with(&job("check the bump patches", Some(1), "failure"), &[]);
        assert!(other.actions.is_empty(), "{:?}", other.actions);
    }

    #[test]
    fn a_source_issue_closes_only_on_a_bump_that_ran() {
        let open = [issue(7, State::Open, &hermes())];
        let plan_with = |jobs: &[JobsPage]| super::plan(&[], jobs, &night(|_, _| {}), &open, RUN);
        assert!(closes(
            &plan_with(&job("bump hermes", Some(1), "success")),
            7
        ));
        let untaken = plan_with(&job("bump hermes", None, "cancelled"));
        assert!(untaken.actions.is_empty(), "{:?}", untaken.actions);
        assert_eq!(
            untaken.unacquired,
            ["bump hermes got no runner, so it ran nothing"]
        );
        for (runner, conclusion) in [(Some(1), "failure"), (None, "cancelled")] {
            let unpicked = plan_with(&job(PICK_JOB, runner, conclusion));
            assert!(unpicked.actions.is_empty(), "{:?}", unpicked.actions);
        }
        assert!(closes(&plan_with(&job(PICK_JOB, Some(1), "success")), 7));
    }

    #[test]
    fn the_nightly_names_its_bump_jobs_and_its_calls_as_read_here() {
        let yml = workflow("nightly.yml");
        for call in CALLS {
            assert!(yml.contains(&format!("    name: {call}\n")), "{call}");
        }
        assert_eq!(
            yml.matches("uses: ./.github/workflows/").count(),
            CALLS.len() + 1,
            "a call but drift's that files nothing when it fails"
        );
        assert!(
            yml.contains(&format!("name: {BUMP_JOB}${{{{ matrix.source }}}}")),
            "the name `bump_of` reads"
        );
        assert!(yml.contains(&format!("name: {PICK_JOB}\n")), "{PICK_JOB}");
        assert_eq!(bump_of("bump hermes"), Some("hermes"));
        for other in ["bump ${{ matrix.source }}", "check the bump patches"] {
            assert_eq!(bump_of(other), None, "{other}");
        }
    }

    #[test]
    fn a_leg_links_the_runs_it_uploaded_last() {
        assert!(
            workflow("hermetic.yml").contains(&format!(
                "name: {RUNS_ARTIFACT}${{{{ github.run_id }}}}-${{{{ github.run_attempt }}}}-${{{{ matrix.os }}}}-${{{{ matrix.shard }}}}\n"
            )),
            "the name `runs_of` reads"
        );
        let night = runs_urls(&recorded_uploads(), RUN);
        assert!(night.keys().copied().eq(legs().collect::<BTreeSet<_>>()));
        let rerun: Vec<ArtifactsPage> = serde_json::from_str(
            r#"[{"artifacts": [{"id": 9, "name": "hermetic-runs-1-2-linux-1"}]},
                {"artifacts": [{"id": 10, "name": "hermetic-runs-1-1-linux-1"}]}]"#,
        )
        .expect("two pages of uploads");
        let leg = Leg::named("linux", "1").expect("a leg");
        assert_eq!(
            runs_urls(&rerun, RUN),
            BTreeMap::from([(leg, format!("{RUN}/artifacts/9"))])
        );
    }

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
            "drift / required-hermetic-jobs",
            "drift / hermetic (latest, macos, 9)",
            "drift / hermetic (latest, plan9, 1)",
        ] {
            assert_eq!(leg_of(other), None, "{other}");
        }
    }

    #[test]
    fn an_unreadable_verdicts_file_is_lost_and_closes_no_source_issue() {
        let mut reported = without(night(|_, _| {}), "macos", 1);
        reported.push(Err(std::io::Error::other(
            "verdicts.json: EOF while parsing",
        )));
        let open = [issue(7, State::Open, &hermes())];
        let plan = plan(&[], &reported, &open, RUN);
        assert_eq!(
            plan.lost,
            [
                "unreadable verdicts: verdicts.json: EOF while parsing",
                "macos, shard 1 reported no verdicts",
            ]
        );
        assert!(!closes(&plan, 7));
    }

    #[test]
    fn a_legs_issue_closes_once_it_reports_again() {
        let leg = Subject::Leg(Leg {
            os: "windows",
            shard: 1,
        });
        let plan = plan(&[], &night(|_, _| {}), &[issue(10, State::Open, &leg)], RUN);
        assert_eq!(
            plan.actions,
            [Action::Close {
                number: 10,
                body: format!("windows, shard 1 reported its verdicts in {RUN}."),
            }]
        );
    }

    #[test]
    fn an_issue_without_the_marker_is_never_touched() {
        let theirs = Issue {
            number: 1658,
            state: State::Open,
            body: "hermetic: a pin bump failed".into(),
        };
        let plan = plan(&[], &night(|_, _| {}), &[theirs], RUN);
        assert!(plan.actions.is_empty(), "{:?}", plan.actions);
    }

    #[test]
    fn a_leg_that_reported_what_it_could_not_have_is_lost_and_closes_no_source_issue() {
        let open = [issue(7, State::Open, &hermes())];
        let forged = night(|os, runs| {
            if os == "windows" && runs[0].source == SHARDS[0][0] {
                runs.extend((0..500).map(|n| run(&format!("fake{n}"), "x", Label::Fail, "forged")));
            }
        });
        let p = plan(&[], &forged, &open, RUN);
        assert_eq!(
            p.lost,
            ["windows, shard 1 reported a run of fake0, which its shard does not run"]
        );
        assert!(
            matches!(&p.actions[..], [Action::Open { title, .. }] if title == "hermetic: windows, shard 1 has no valid verdicts"),
            "one issue for the leg, none for what it forged, and no close: {:?}",
            p.actions
        );
        let mut twice = night(|_, _| {});
        let first = twice[0].as_ref().map(Clone::clone).expect("verdicts");
        twice.push(Ok(first));
        assert_eq!(
            plan(&[], &twice, &open, RUN).lost,
            ["macos, shard 1 reported its verdicts twice"]
        );
        let mut stray = night(|_, _| {});
        if let Ok(v) = &mut stray[0] {
            v.shard = None;
        }
        assert_eq!(
            plan(&[], &stray, &open, RUN).lost,
            [
                "verdicts named no leg of the matrix: macos, no shard",
                "macos, shard 1 reported no verdicts",
            ]
        );
    }

    #[test]
    fn a_marker_names_its_subject_and_nothing_else_does() {
        for subject in [
            hermes(),
            Subject::Leg(Leg {
                os: "macos",
                shard: 2,
            }),
            Subject::Job("Builds & Packaging / hawk".into()),
        ] {
            assert_eq!(
                Subject::of(&format!("text\n{}\n", subject.marker())),
                Some(subject)
            );
        }
        assert_eq!(Subject::of("<!-- hermetic-leg: plan9-1 -->"), None);
        assert_eq!(Subject::of("hermetic: hermes"), None);
    }

    fn file_step() -> String {
        let yml = workflow("nightly.yml");
        let (_, step) = yml
            .split_once("- name: File the planned issues")
            .expect("the file step");
        step.to_owned()
    }

    #[test]
    fn the_file_step_reads_every_key_a_plan_holds_and_does_every_action() {
        let body = || "body".to_owned();
        let plan = Plan {
            actions: vec![
                Action::Open {
                    title: "hermetic: hermes".into(),
                    body: body(),
                },
                Action::Comment {
                    number: 1,
                    body: body(),
                },
                Action::Reopen {
                    number: 2,
                    body: body(),
                },
                Action::Close {
                    number: 3,
                    body: body(),
                },
            ],
            lost: vec!["macos, shard 1 reported no verdicts".into()],
            unacquired: vec!["macos, shard 2 got no runner, so it ran nothing".into()],
        };
        let json = serde_json::to_value(&plan).expect("a plan");
        let step = file_step();
        let read = |key: &str| {
            assert!(
                step.contains(&format!(".{key}")),
                "the step never reads `.{key}`"
            )
        };
        json.as_object()
            .expect("an object")
            .keys()
            .for_each(|k| read(k));
        for action in json["actions"].as_array().expect("actions") {
            let action = action.as_object().expect("an action");
            action.keys().for_each(|k| read(k));
            let what = action["do"].as_str().expect("its do");
            assert!(
                step.contains(&format!("{what})")),
                "no case arm does `{what}`"
            );
        }
    }

    #[test]
    fn the_file_step_admits_only_an_issue_the_planner_would_mark() {
        let step = file_step();
        for (name, value) in [
            ("source", SOURCE_MARKER),
            ("leg", LEG_MARKER),
            ("job", JOB_MARKER),
            ("end", MARKER_END),
        ] {
            assert!(
                step.contains(&format!("--arg {name} '{value}'")),
                "the step's `${name}` is not `{value}`"
            );
        }
    }
}
