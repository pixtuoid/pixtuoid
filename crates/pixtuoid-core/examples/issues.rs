//! The nightly's issues; the rules are
//! `pixtuoid_core::harness::hermetic::issues`'.
//!
//! `plan <artifacts.json> <jobs.json> <issues.json> <verdicts> <run-url>`:
//! what to do with the issues `gh issue list --json number,state,body` names,
//! as JSON, given the run's uploads and jobs as `gh api --paginate --slurp` lists
//! them and every leg's verdicts under the `verdicts` dir.
//!
//! Exits 0 on success, 1 when the uploads, the jobs or the issues can't be read
//! or a file under `verdicts` is named for no leg, and 2 on a usage error.

use std::path::Path;

use pixtuoid_core::harness::hermetic::issues::{self, ArtifactsPage, Issue};
use pixtuoid_core::harness::hermetic::night::{self, JobsPage};
use pixtuoid_core::harness::read_json;

const USAGE: &str =
    "usage: issues plan <artifacts.json> <jobs.json> <issues.json> <verdicts> <run-url>";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["plan", artifacts, jobs, issues, verdicts, run] => plan(
            Path::new(artifacts),
            Path::new(jobs),
            Path::new(issues),
            Path::new(verdicts),
            run,
        ),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = done {
        eprintln!("issues: {e}");
        std::process::exit(1);
    }
}

fn plan(
    artifacts: &Path,
    jobs: &Path,
    issues: &Path,
    verdicts: &Path,
    run: &str,
) -> std::io::Result<()> {
    let reported = night::reported_under(verdicts)?;
    let issues: Vec<Issue> = read_json(issues)?;
    let artifacts: Vec<ArtifactsPage> = read_json(artifacts)?;
    let jobs: Vec<JobsPage> = read_json(jobs)?;
    let plan = issues::plan(&artifacts, &jobs, &reported, &issues, run);
    println!("{}", serde_json::to_string(&plan)?);
    Ok(())
}
