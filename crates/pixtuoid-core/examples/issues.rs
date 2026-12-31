//! The nightly's issues, whose arguments `USAGE` names; the rules are
//! `pixtuoid_core::harness::hermetic::issues`'.
//!
//! `plan`: what to do with the issues `gh issue list --json number,state,body`
//! names, as JSON, given the run's jobs as `gh api --paginate --slurp` lists them
//! and every leg's verdicts, and where its runs are, under the `verdicts` dir.
//!
//! Exits 0 on success, 2 on a usage error, and 1 on any other failure.

use std::path::Path;

use pixtuoid_core::harness::hermetic::issues::{self, Issue};
use pixtuoid_core::harness::hermetic::night::{self, JobsPage};
use pixtuoid_core::harness::read_json;

const USAGE: &str = "usage: issues plan <jobs.json> <issues.json> <verdicts> <run-url>";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let done = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["plan", jobs, issues, verdicts, run] => {
            plan(Path::new(jobs), Path::new(issues), Path::new(verdicts), run)
        }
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

fn plan(jobs: &Path, issues: &Path, verdicts: &Path, run: &str) -> std::io::Result<()> {
    let issues: Vec<Issue> = read_json(issues)?;
    let jobs: Vec<JobsPage> = read_json(jobs)?;
    let (files, runs_urls) = (night::leg_files(verdicts), night::runs_urls(verdicts));
    let plan = issues::plan(&runs_urls, &jobs, &files, &issues, run);
    println!("{}", serde_json::to_string(&plan)?);
    Ok(())
}
