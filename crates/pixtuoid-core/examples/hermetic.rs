//! Run each profiled agent CLI for real against a scripted model (aimock), its
//! install through its lifecycle (`<source> lifecycle`), and a daemon's live
//! tier beside it, with a headless pixtuoid on the same run, and judge the result.
//! Profiles, scripts and the judgement: `pixtuoid_core::harness::hermetic`.
//! A `scripts/install.sh` or `scripts/install.ps1` cite with no release of its own is jcode's at `v1.12.0`.
//!
//! `--cli pinned` (the default) installs each CLI at its registry
//! `verified_version`, a release's end-to-end gate; `--cli latest` installs
//! its package's latest release, the nightly drift run; `--cli <release>`
//! installs that release, a bump's planned one. `--record` writes a source's
//! fixtures, and off the pin moves its pin up to the release recorded.
//! `--shard <n>` runs the `n`th of `SHARDS`' sources, one CI leg's.
//!
//! Exits 0 when every run passed, New findings included (`VERDICTS` labels them),
//! 1 on any other verdict (a recording refused after its runs included), and
//! anything else when the tier could not run or refused a recording first.

fn main() {
    match run::main() {
        Ok(all_passed) => std::process::exit(i32::from(!all_passed)),
        Err(e) => {
            eprintln!("hermetic: {e}");
            std::process::exit(2);
        }
    }
}

mod run {
    use std::collections::BTreeMap;
    use std::ffi::{OsStr, OsString};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, ExitStatus, Stdio};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use pixtuoid_core::harness::hermetic::digest;
    use pixtuoid_core::harness::hermetic::night::{self, Moved, RunVerdict, Verdicts};
    use pixtuoid_core::harness::hermetic::pin;
    use pixtuoid_core::harness::hermetic::rest::{REST_LOG, log_rests};
    use pixtuoid_core::harness::hermetic::tui;
    use pixtuoid_core::harness::hermetic::verify::{self, Label, Verdict};
    use pixtuoid_core::harness::hermetic::{
        self, DUMMY_KEY, Fallback, HostConfig, LIFECYCLE, LIFECYCLE_RECORD, LIVE_PIXTUOID_ENV,
        Live, MANIFEST, Manifest, PROFILES, PROVIDER, Package, PerOs, Profile, SCENE_LOG, SHARDS,
        STEPS, Scenario, Second, Step, StepRecord, Surface, TUI_LOG, pointer_release,
    };
    use pixtuoid_core::harness::host::{
        HeldDir, RunDir, SandboxEnv, built, connect, hold_lock, inherited, remove_dir_if_present,
        remove_dir_or_notice, warm_shim,
    };
    use pixtuoid_core::harness::plan::{
        AbsPath, Argv, CapturePlan, DaemonPlan, Invocation, Placeholder, Word,
    };
    use pixtuoid_core::harness::provenance::NonEmpty;
    use pixtuoid_core::harness::tap::Endpoint;
    use pixtuoid_core::harness::{
        BOOT, CAPTURE_RECORD, CORPUS_REFUSAL, CaptureRecord, DRIVER_COPY, capture_root,
        capture_workspace, capture_workspace_tail, repo_root, required_version_probe,
        version_answer, wait_until,
    };
    use pixtuoid_core::source::claude_code;
    use semver::Version;

    /// How long one read from aimock may hang.
    const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(5);
    /// How long the headless scene runs on after the recorder returns, to
    /// decode the last payloads and log any breadcrumb they provoke.
    const SCENE_SETTLE: Duration = Duration::from_secs(4);
    /// Where the recorder's stdout and stderr go.
    const RECORDER_LOG: &str = "recorder.log";
    /// Where aimock's stdout and stderr go.
    const AIMOCK_LOG: &str = "aimock.log";
    /// The scripted model's npm package.
    const AIMOCK_PACKAGE: &str = "@copilotkit/aimock";
    /// What the tier's tools inherit beyond [`inherited`]: network settings,
    /// with their homes in [`PLATFORM_TOOL_INHERITED`]. A CLI's install scripts
    /// and the npm-installed aimock are untrusted code, so no provider key
    /// reaches them.
    const TOOL_INHERITED: &[&str] = &[
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "NODE_EXTRA_CA_CERTS",
        "UV_SYSTEM_CERTS",
    ];
    /// npm's and uv's homes, whose caches are `~/.npm` and `~/.cache/uv`, or
    /// `%LocalAppData%\npm-cache` and `%LOCALAPPDATA%\uv\cache` on Windows
    /// (<https://docs.npmjs.com/cli/v11/using-npm/config#cache>,
    /// <https://docs.astral.sh/uv/reference/storage/#cache-directory>).
    const PLATFORM_TOOL_INHERITED: PerOs<&[&str]> = PerOs {
        unix: &["HOME"],
        windows: &["USERPROFILE", "APPDATA", "LOCALAPPDATA"],
    };

    /// npm, which Windows installs as a batch file, spawned as one despite what
    /// [`Launch`] says of them: each argument here is a word this file writes
    /// (a subcommand, flag, field or the `latest` tag), a package name, which
    /// npm keeps URL-safe
    /// (<https://docs.npmjs.com/cli/v11/configuring-npm/package-json#name>), or a parsed
    /// [`Version`], none holding a character `cmd.exe` escapes.
    const NPM: &str = if cfg!(windows) { "npm.cmd" } else { "npm" };

    /// Whether `name` is on `list`, as `windows` compares variable names: there
    /// they ignore case, and a host may spell `PATH` as `Path`.
    fn listed(windows: bool, list: &[&str], name: &str) -> bool {
        list.iter().any(|k| {
            if windows {
                k.eq_ignore_ascii_case(name)
            } else {
                *k == name
            }
        })
    }

    /// `program` with the host env cleared to what [`inherited`],
    /// [`TOOL_INHERITED`], [`PLATFORM_TOOL_INHERITED`] and npm's `npm_config_*`
    /// settings keep.
    fn tool(program: impl AsRef<OsStr>) -> Command {
        let mut c = Command::new(program);
        c.env_clear().stdin(Stdio::null());
        let keeps: Vec<&str> = inherited()
            .chain(TOOL_INHERITED.iter().copied())
            .chain(PLATFORM_TOOL_INHERITED.here().iter().copied())
            .collect();
        for (k, v) in std::env::vars_os() {
            let keep = k.to_str().is_some_and(|k| {
                listed(cfg!(windows), &keeps, k)
                    || k.to_ascii_lowercase().starts_with("npm_config_")
            });
            if keep {
                c.env(k, v);
            }
        }
        c
    }

    #[derive(Clone, PartialEq, Eq, Debug)]
    enum Versions {
        Pinned,
        Latest,
        /// The release a bump planned, so a newer `latest` published since
        /// isn't the one recorded.
        Exact(Version),
    }

    #[derive(Debug, PartialEq, Eq)]
    struct Args {
        versions: Versions,
        record: bool,
        /// The [`SHARDS`] entry `--shard` names, counting from 1, and the
        /// sources it alone runs.
        shard: Option<(usize, &'static [&'static str])>,
        source: Option<String>,
        scenario: Option<String>,
    }

    impl Args {
        /// Refuses what no run could honor: a selection that names nothing
        /// runnable is an operator's typo, not a run where everything was blocked.
        fn check(&self, windows: bool) -> Result<(), String> {
            if let Some(why) = CORPUS_REFUSAL.filter(|_| self.record) {
                return Err(format!("--record: {why}"));
            }
            if self.record && self.versions != Versions::Pinned && self.source.is_none() {
                return Err("--record off the pin moves one source's pin: name it".into());
            }
            if self.record && self.scenario.is_some() {
                return Err("--record writes a whole source: its census judges every run".into());
            }
            if self.shard.is_some() && self.source.is_some() {
                return Err("--shard selects its own sources: name none".into());
            }
            let Some(source) = self.source.as_deref() else {
                return Ok(());
            };
            let p = hermetic::profile(source)
                .ok_or_else(|| format!("{source} is not a registered source"))?;
            let Some(sc) = self.scenario.as_deref() else {
                return Ok(());
            };
            if sc == LIFECYCLE {
                return Ok(());
            }
            if let (LIVE, Some(live)) = (sc, &p.live) {
                return match live.not_run_on(windows) {
                    Some(why) => Err(format!("{source}/{LIVE} doesn't run here: {why}")),
                    None => Ok(()),
                };
            }
            let s = p
                .scenario(sc)
                .ok_or_else(|| format!("{source} has no scenario {sc}"))?;
            match s.not_run_on(windows) {
                Some(why) => Err(format!("{source}/{sc} doesn't run here: {why}")),
                None => Ok(()),
            }
        }

        fn selects(&self, source: &str, scenario: &str) -> bool {
            self.selects_source(source) && self.scenario.as_deref().is_none_or(|s| s == scenario)
        }

        fn selects_source(&self, source: &str) -> bool {
            self.source.as_deref().is_none_or(|s| s == source)
                && self
                    .shard
                    .is_none_or(|(_, sources)| sources.contains(&source))
        }
    }

    const CLI_USAGE: &str = "--cli takes pinned, latest or a release";

    fn shard_usage() -> String {
        format!("--shard takes 1 to {}", SHARDS.len())
    }

    fn parse(mut rest: &[String]) -> Result<Args, String> {
        let (mut versions, mut record, mut shard) = (Versions::Pinned, false, None);
        loop {
            match rest {
                [flag, v, tail @ ..] if flag == "--cli" => {
                    versions = match v.as_str() {
                        "pinned" => Versions::Pinned,
                        "latest" => Versions::Latest,
                        release => Version::parse(release)
                            .map(Versions::Exact)
                            .map_err(|_| CLI_USAGE.to_string())?,
                    };
                    rest = tail;
                }
                [flag] if flag == "--cli" => return Err(CLI_USAGE.into()),
                [flag, n, tail @ ..] if flag == "--shard" => {
                    shard = Some(
                        n.parse::<usize>()
                            .ok()
                            .and_then(|n| Some((n, *SHARDS.get(n.checked_sub(1)?)?)))
                            .ok_or_else(shard_usage)?,
                    );
                    rest = tail;
                }
                [flag] if flag == "--shard" => return Err(shard_usage()),
                [flag, tail @ ..] if flag == "--record" => {
                    record = true;
                    rest = tail;
                }
                _ => break,
            }
        }
        match rest {
            [] | [_] | [_, _] => Ok(Args {
                versions,
                record,
                shard,
                source: rest.first().cloned(),
                scenario: rest.get(1).cloned(),
            }),
            _ => Err(format!("unexpected {:?}", &rest[2..])),
        }
    }

    /// Whether every selected run passed.
    pub(crate) fn main() -> std::io::Result<bool> {
        let argv: Vec<String> = std::env::args().skip(1).collect();
        let args = match parse(&argv) {
            Ok(a) => a,
            Err(e) => {
                eprintln!(
                    "{e}\nusage: hermetic [--cli pinned|latest|<release>] [--shard <n> | <source> [<scenario>]]\n       \
                     hermetic --record [[--cli latest|<release>] <source>]"
                );
                std::process::exit(2);
            }
        };
        if let Err(e) = args.check(cfg!(windows)) {
            eprintln!("{e}");
            std::process::exit(2);
        }
        let tier = tier_dir()?;
        // Every invocation of this build shares the tier's runs and installs.
        std::fs::create_dir_all(&tier)?;
        let _tier = hold_lock(&tier.join(TIER_LOCK))?;
        let runs = tier.join("runs");
        remove_dir_if_present(&runs)?;
        std::fs::create_dir_all(&runs)?;
        let built = Built::find()?;
        warm_shim(&built.shim)?;
        let ctx = Ctx {
            record: args.record,
            built,
            aimock: Aimock::install(&tier)?,
            tier,
        };

        let (mut entries, mut moved) = (Vec::new(), Vec::new());
        for p in PROFILES {
            let (ran, now) = run_source(&ctx, &args, p, &runs)?;
            entries.extend(ran);
            moved.extend(now);
        }
        let report = report(
            &args.versions,
            args.shard.map(|(n, _)| n),
            &host_tool_versions(),
            &entries,
            &not_run(&args, cfg!(windows)),
        );
        std::fs::write(runs.join(REPORT), &report)?;
        std::fs::write(
            runs.join(night::VERDICTS),
            serde_json::to_string(&verdicts(&entries, moved))?,
        )?;
        println!("\n{report}");
        Ok(entries.iter().all(|e| e.verdict.passed()))
    }

    /// `p`'s selected runs, then, once every scenario ran, its census, the
    /// recording `args` asks for, and the release it moved to.
    fn run_source(
        ctx: &Ctx,
        args: &Args,
        p: &Profile,
        runs: &Path,
    ) -> std::io::Result<(Vec<Entry>, Option<Moved>)> {
        let mut entries = match &p.live {
            Some(live) => run_live(ctx, args, p, live, runs)?,
            None => Vec::new(),
        };
        let windows = cfg!(windows);
        let selected = selected(args, p, windows);
        let lifecycle = lifecycle_turn(args, p, windows);
        if selected.is_empty() && lifecycle.is_none() {
            return Ok((entries, None));
        }
        // Once per source, so every scenario runs, and records, one release.
        let installed = resolve(p, &args.versions);
        // Worked out before any CLI runs, so a refusal writes nothing.
        let repinned = match (&installed, args.record) {
            (Ok(v), true) => {
                let src = std::fs::read_to_string(pin::descriptor_path(p.source))?;
                pin::repinned(&src, p.descriptor(), v).map_err(std::io::Error::other)?
            }
            _ => None,
        };
        let lock = match (&installed, args.record, p.package) {
            (
                Ok(v),
                true,
                Package::UpdaterManifest {
                    manifest,
                    platforms,
                    ..
                },
            ) => Some(lock_of(committed_lock(p)?, manifest, platforms, v)?),
            _ => None,
        };
        installs_everywhere(
            p.package,
            installed.as_ref().ok().filter(|_| repinned.is_some()),
            |url| curl_get(url, Curl::Body),
        )?;
        let (mut judged, mut banners) = (Vec::new(), Vec::new());
        let mut scenarios = selected;
        if let Some(s) = lifecycle.filter(|s| !scenarios.iter().any(|x| x.name == s.name)) {
            scenarios.insert(0, s);
        }
        let mut release = Release {
            installed: &installed,
            hung: None,
        };
        for scenario in scenarios {
            let dir = run_dir(runs, p, scenario);
            std::fs::create_dir_all(&dir)?;
            let key = format!("{}/{}", p.source, scenario.name);
            println!("== {key}");
            let ran = release.run(p, scenario.name, |v| run_one(ctx, p, scenario, v, &dir));
            let (banner, verdict, run) = match ran {
                Ok((manifest, run)) => {
                    let verdict = verify::verify(&dir)?;
                    let run = lifecycle_goes_on(&verdict, run);
                    (Some(manifest.capture.version), verdict, run)
                }
                Err(e) => (
                    None,
                    Verdict::new(vec![(Label::Blocked, e.to_string())]),
                    None,
                ),
            };
            remove_passed_driver_logs(&dir, &verdict);
            if verdict.judged() {
                judged.push(dir);
            }
            banners.extend(banner.clone());
            entries.push(Entry::new(p.source, key, banner, verdict));
            if lifecycle.is_none_or(|l| l.name != scenario.name) {
                continue;
            }
            let dir = runs.join(p.source).join(LIFECYCLE);
            std::fs::create_dir_all(&dir)?;
            let key = format!("{}/{LIFECYCLE}", p.source);
            println!("== {key}");
            let verdict = match run {
                Some(run) => match release.run(p, LIFECYCLE, |_| {
                    run_lifecycle(ctx, p, scenario, &run, &dir).map(|m| (m, ()))
                }) {
                    Ok(_) => verify::verify_lifecycle(&dir)?,
                    // The steps' record is judged though the turn after them failed.
                    Err(e) if dir.join(LIFECYCLE_RECORD).is_file() => {
                        let mut findings = verify::verify_lifecycle(&dir)?.findings().to_vec();
                        findings.push((Label::Blocked, e.to_string()));
                        Verdict::new(findings)
                    }
                    Err(e) => Verdict::new(vec![(Label::Blocked, e.to_string())]),
                },
                None => Verdict::new(vec![(Label::Blocked, release.not_run(p, scenario.name))]),
            };
            remove_passed_driver_logs(&dir, &verdict);
            entries.push(Entry::new(p.source, key, None, verdict));
        }
        if !judges_leg(p, &judged, windows) {
            return Ok((entries, None));
        }
        if judges_source(&judged, p.scenarios.len()) {
            let key = format!("{} (every scenario)", p.source);
            println!("== {key}");
            let verdict = verify::verify_source(p, &judged)?;
            entries.push(Entry::new(p.source, key, None, verdict));
        }
        let passed = entries.iter().all(|e| e.verdict.passed());
        let mut moved = None;
        if let (Ok(installed), true) = (&installed, passed) {
            let reported = pin::every_run_reported(installed, &banners);
            let step = args.record.then_some(|| record(ctx, p, runs));
            match recorded(p.source, reported, step) {
                Ok(()) => {
                    if args.record {
                        if let Some(text) = repinned {
                            std::fs::write(pin::descriptor_path(p.source), text)?;
                        }
                        if let (Some(lock), Some(path)) = (&lock, p.manifest_lock()) {
                            std::fs::write(path, serde_json::to_string_pretty(lock)? + "\n")?;
                        }
                    }
                    if pin::moves(p.descriptor(), installed) == Ok(true) {
                        moved = Some(Moved {
                            source: p.source.to_string(),
                            version: installed.to_string(),
                        });
                    }
                }
                Err(failed) => entries.extend(failed),
            }
        }
        Ok((entries, moved))
    }

    /// The name a [`Live`] run is selected and reported by.
    const LIVE: &str = "live";

    /// The live tier's own log, beside its run.
    const LIVE_LOG: &str = "live.log";

    /// `p`'s [`Live`] run, when `args` selects it and this leg runs it: its CLI
    /// installed as a scenario's is, then its tier driven against this build. It
    /// records no capture, so no pin moves on it
    /// (`every_capture_is_recorded_at_its_sources_pin`).
    fn run_live(
        ctx: &Ctx,
        args: &Args,
        p: &Profile,
        live: &Live,
        runs: &Path,
    ) -> std::io::Result<Vec<Entry>> {
        if !args.selects(p.source, LIVE) || live.not_run_on(cfg!(windows)).is_some() {
            return Ok(Vec::new());
        }
        let key = format!("{}/{LIVE}", p.source);
        println!("== {key}");
        let dir = runs.join(p.source).join(LIVE);
        std::fs::create_dir_all(&dir)?;
        let ran = match resolve(p, &args.versions) {
            Ok(v) => live_once(ctx, p, live, &v, &dir),
            Err(e) => Err(std::io::Error::other(e)),
        };
        let (banner, verdict) = match ran {
            Ok((banner, verdict)) => (Some(banner), verdict),
            Err(e) => (None, Verdict::new(vec![(Label::Blocked, e.to_string())])),
        };
        Ok(vec![Entry::new(p.source, key, banner, verdict)])
    }

    /// What `live`'s exit `code` says.
    fn live_verdict(live: &Live, code: Option<i32>) -> Verdict {
        match code {
            Some(0) => Verdict::new(vec![]),
            _ => Verdict::new(vec![(
                Label::Fail,
                format!("{} exited {code:?} ({LIVE_LOG})", live.script),
            )]),
        }
    }

    /// One run of `live`'s tier under the sandbox, on ports free now: what the
    /// CLI's `--version` answered, and what the tier's exit says.
    fn live_once(
        ctx: &Ctx,
        p: &Profile,
        live: &Live,
        version: &Version,
        dir: &Path,
    ) -> std::io::Result<(String, Verdict)> {
        // No model runs, so [`Placeholder::Port`] names a port nothing listens on.
        let (ports, extra) = Ports::pick(live.ports)?;
        let (_, cli, sandbox) = sandboxed(ctx, p, version, ports)?;
        let banner = cli_version(&sandbox, p, &cli.launch)?;
        let status = sandbox
            .command("bash")
            .arg(repo_root().join(live.script))
            .args(extra.iter().map(u16::to_string))
            .env(LIVE_PIXTUOID_ENV, &ctx.built.pixtuoid)
            .current_dir(sandbox.dir.path())
            .stdout(log(dir, LIVE_LOG)?)
            .stderr(log(dir, LIVE_LOG)?)
            .status()?;
        Ok((banner, live_verdict(live, status.code())))
    }

    /// `p`'s scenarios `args` selects that a leg on `windows` runs.
    fn selected<'a>(args: &Args, p: &'a Profile, windows: bool) -> Vec<&'a Scenario> {
        p.scenarios
            .iter()
            .filter(|s| args.selects(p.source, s.name))
            .filter(|s| s.not_run_on(windows).is_none())
            .collect()
    }

    /// The scenario `p`'s install lifecycle goes on from and turns under its
    /// last uninstall, when `args` selects the lifecycle. `--record` writes
    /// scenarios alone.
    fn lifecycle_turn(args: &Args, p: &Profile, windows: bool) -> Option<&'static Scenario> {
        if args.record || !args.selects(p.source, LIFECYCLE) {
            return None;
        }
        p.lifecycle_turn(windows)
    }

    /// The sandbox a lifecycle goes on in, when its scenario's `verdict` was
    /// judged: a CLI that couldn't run its scenario says nothing of its
    /// uninstall.
    fn lifecycle_goes_on<T>(verdict: &Verdict, run: T) -> Option<T> {
        verdict.judged().then_some(run)
    }

    /// The copy of its driver's logs the recorder left in `dir`, removed when
    /// its run's `verdict` passed: a passing run's would only grow the leg's
    /// upload, which holds every run.
    fn remove_passed_driver_logs(dir: &Path, verdict: &Verdict) {
        if verdict.passed() {
            // Not the tier's failure: its report still has every run to write.
            remove_dir_or_notice(&dir.join(DRIVER_COPY));
        }
    }

    /// Every run of the sources `args` selects that a leg on `windows` never
    /// makes, and why, as the report names it.
    fn not_run(args: &Args, windows: bool) -> Vec<String> {
        PROFILES
            .iter()
            .filter(|p| args.selects_source(p.source))
            .flat_map(|p| not_run_of(p, windows))
            .collect()
    }

    /// Each of `p`'s runs a leg on `windows` never makes, and why.
    fn not_run_of(p: &Profile, windows: bool) -> Vec<String> {
        let scenarios = p.scenarios.iter().filter_map(|s| {
            let why = s.not_run_on(windows)?;
            Some(format!("{}/{} ({why})", p.source, s.name))
        });
        let live = p.live.as_ref().and_then(|l| {
            let why = l.not_run_on(windows)?;
            Some(format!("{}/{LIVE} ({why})", p.source))
        });
        scenarios.chain(live).collect()
    }

    fn run_dir(runs: &Path, p: &Profile, scenario: &Scenario) -> PathBuf {
        runs.join(p.source).join(scenario.name)
    }

    /// Each of `p`'s runs under `runs`, written into its scenario's fixture by
    /// the recorder.
    fn record(ctx: &Ctx, p: &Profile, runs: &Path) -> std::io::Result<()> {
        for scenario in p.scenarios {
            let status = Command::new(&ctx.built.recorder)
                .args(Invocation::promote_args(&run_dir(runs, p, scenario)))
                .status()?;
            if !status.success() {
                return Err(std::io::Error::other(format!(
                    "recording {}/{} exited {status}",
                    p.source, scenario.name
                )));
            }
        }
        Ok(())
    }

    /// Whether `source`'s passing runs may move its pin, `record`ing them first
    /// when that was asked for. The `Err` holds the entry that fails the run, and
    /// nothing when no recording was asked for.
    fn recorded(
        source: &'static str,
        reported: Result<(), String>,
        record: Option<impl FnOnce() -> std::io::Result<()>>,
    ) -> Result<(), Option<Entry>> {
        let Some(record) = record else {
            return reported.map_err(|_| None);
        };
        reported
            .and_then(|()| record().map_err(|e| e.to_string()))
            .map_err(|why| {
                let key = format!("{source} (recording)");
                let verdict = Verdict::new(vec![(Label::Fail, why)]);
                Some(Entry::new(source, key, None, verdict))
            })
    }

    /// Whether a leg on `windows` may move `p` on its `judged` runs: once they
    /// are every scenario it runs, though only one that ran them all takes the
    /// census ([`judges_source`]).
    fn judges_leg(p: &Profile, judged: &[PathBuf], windows: bool) -> bool {
        let leg = p
            .scenarios
            .iter()
            .filter(|s| s.not_run_on(windows).is_none());
        judged.len() == leg.count()
    }

    /// Whether `verify_source` takes a source's `judged` runs: only when they are
    /// every one of its `scenarios`, since a subset, one selected or one Blocked,
    /// fails on a field only another carries.
    fn judges_source(judged: &[PathBuf], scenarios: usize) -> bool {
        judged.len() == scenarios
    }

    /// The run's report, beside the runs, for whoever opens the upload.
    const REPORT: &str = "report.md";

    /// The release a source's runs go on with, until a turn the recorder's
    /// budget killed hangs it: the rest are skipped, so a hung release costs its
    /// leg one budget.
    struct Release<'a> {
        installed: &'a Result<Version, String>,
        /// The run whose turn hung it.
        hung: Option<&'static str>,
    }

    impl<'a> Release<'a> {
        /// The run `name` on the release, or why it never ran.
        fn run<T>(
            &mut self,
            p: &Profile,
            name: &'static str,
            run: impl FnOnce(&'a Version) -> std::io::Result<(Manifest, T)>,
        ) -> std::io::Result<(Manifest, T)> {
            let ran = match (self.hung_in(p), self.installed) {
                (Some(why), _) => Err(std::io::Error::other(why)),
                (None, Ok(v)) => run(v),
                (None, Err(e)) => Err(std::io::Error::other(e.clone())),
            };
            if ran
                .as_ref()
                .is_ok_and(|(m, _)| m.capture.killed_turn().is_some())
            {
                self.hung.get_or_insert(name);
            }
            ran
        }

        /// Why `p`'s runs are skipped, once a turn of one hung it.
        fn hung_in(&self, p: &Profile) -> Option<String> {
            self.hung
                .map(|hung| format!("skipped: {} hung in {hung}", p.source))
        }

        /// Why a run that goes on from `before` never ran.
        fn not_run(&self, p: &Profile, before: &str) -> String {
            self.hung_in(p)
                .unwrap_or_else(|| format!("its {before} run was not judged"))
        }
    }

    /// `entries` and `moved` as [`night::VERDICTS`] holds them.
    fn verdicts(entries: &[Entry], moved: Vec<Moved>) -> Verdicts {
        Verdicts {
            runs: entries
                .iter()
                .map(|e| RunVerdict {
                    source: e.source.to_owned(),
                    key: e.key.clone(),
                    version: e.version.clone(),
                    label: e.verdict.label(),
                    findings: e.verdict.findings().to_vec(),
                })
                .collect(),
            moved,
        }
    }

    /// One section of the report: one run, or a source's runs together.
    struct Entry {
        /// The source that ran.
        source: &'static str,
        key: String,
        /// The CLI's `--version`, for one run.
        version: Option<String>,
        verdict: Verdict,
    }

    impl Entry {
        fn new(
            source: &'static str,
            key: String,
            version: Option<String>,
            verdict: Verdict,
        ) -> Self {
            println!("   {:?}", verdict.label());
            Self {
                source,
                key,
                version,
                verdict,
            }
        }
    }

    /// The host's own tools a CLI runs, unpinned.
    const HOST_TOOLS: &[&str] = if cfg!(windows) {
        &["git", "pwsh"]
    } else if cfg!(target_os = "linux") {
        &["git", "bwrap"]
    } else {
        &["git"]
    };

    /// Each of [`HOST_TOOLS`]' `--version`, or that it has none.
    fn host_tool_versions() -> Vec<String> {
        HOST_TOOLS
            .iter()
            .map(|t| {
                tool(t)
                    .arg("--version")
                    .output()
                    .ok()
                    .as_ref()
                    .and_then(version_answer)
                    .unwrap_or_else(|| format!("{t}: none"))
            })
            .collect()
    }

    fn report(
        versions: &Versions,
        shard: Option<usize>,
        host: &[String],
        entries: &[Entry],
        not_run: &[String],
    ) -> String {
        let which = match versions {
            Versions::Pinned => "verified",
            Versions::Latest => "latest",
            Versions::Exact(_) => "planned",
        };
        let labels = || entries.iter().map(|e| e.verdict.label());
        let title = match labels().max() {
            Some(worst) if labels().any(|l| l != Label::Blocked) => format!("{worst:?}"),
            _ => "NOTHING RAN".to_owned(),
        };
        let os = std::env::consts::OS;
        let shard = shard.map_or(String::new(), |n| format!(", shard {n}"));
        let mut out = format!(
            "# hermetic, {which} CLIs on {os}{shard}: {title}\n\nHost: {}\n",
            host.join(", ")
        );
        for e in entries {
            let version = e
                .version
                .as_deref()
                .map_or(String::new(), |v| format!(" ({v})"));
            out += &format!("\n## {}{version}: {:?}\n", e.key, e.verdict.label());
            for (label, finding) in e.verdict.findings() {
                out += &format!("- {label:?}: {finding}\n");
            }
        }
        if !not_run.is_empty() {
            out += &format!("\nNot run here: {}", not_run.join(" "));
        }
        out + "\n"
    }

    /// Where installs and runs live: `hermetic/` in the target dir this example
    /// was built into, which holds `<profile>/examples/hermetic`.
    fn tier_dir() -> std::io::Result<PathBuf> {
        let me = std::env::current_exe()?;
        me.ancestors()
            .nth(3)
            .map(|target| target.join("hermetic"))
            .ok_or_else(|| std::io::Error::other("an example sits three below its target dir"))
    }

    /// The build under test: the binary and the shim ([`built`]), and beside
    /// this example the recorder and the TUI driver.
    struct Built {
        pixtuoid: PathBuf,
        shim: PathBuf,
        recorder: PathBuf,
        /// What runs a [`Surface::Tui`] scenario's CLI under a pty.
        driver: PathBuf,
    }

    impl Built {
        fn find() -> std::io::Result<Self> {
            let me = std::env::current_exe()?;
            let exe = |name: &str| format!("{name}{}", std::env::consts::EXE_SUFFIX);
            let found = Self {
                pixtuoid: built("pixtuoid")?,
                shim: built("pixtuoid-hook")?,
                recorder: me.with_file_name(exe("capture_fixture")),
                driver: me.with_file_name(exe("tui_drive")),
            };
            for p in [&found.recorder, &found.driver] {
                if !p.is_file() {
                    return Err(std::io::Error::other(format!(
                        "{} is not built — `just hermetic` builds it",
                        p.display()
                    )));
                }
            }
            Ok(found)
        }
    }

    /// The scripted model, installed from the committed lockfile, scripts off.
    struct Aimock {
        launch: Launch,
        version: String,
    }

    impl Aimock {
        fn install(tier: &Path) -> std::io::Result<Self> {
            let src = hermetic::aimock_dir();
            let lock: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(src.join("package-lock.json"))?)?;
            let version = lock["packages"][format!("node_modules/{AIMOCK_PACKAGE}")]["version"]
                .as_str()
                .ok_or_else(|| std::io::Error::other("the aimock lockfile pins no aimock"))?
                .to_string();
            // `npm ci` every run: it installs exactly the lock.
            let dir = tier.join("aimock");
            std::fs::create_dir_all(&dir)?;
            for f in ["package.json", "package-lock.json"] {
                std::fs::copy(src.join(f), dir.join(f))?;
            }
            succeed(npm(&dir, &["ci", "--ignore-scripts"]))?;
            let modules = dir.join("node_modules");
            Ok(Self {
                launch: Launch::of(
                    &modules.join(AIMOCK_PACKAGE),
                    &modules.join(".bin"),
                    "llmock",
                )?,
                version,
            })
        }
    }

    /// Marks a finished install; written only after it succeeds.
    const INSTALL_DONE: &str = ".hermetic-installed";

    /// `install` into a fresh `dir` unless an earlier one finished there: an
    /// interrupted install, or one whose scripts npm blocked, leaves a binary
    /// stub behind, so the binary's presence proves nothing.
    fn install_once(
        dir: &Path,
        install: impl FnOnce(&Path) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if dir.join(INSTALL_DONE).is_file() {
            return Ok(());
        }
        remove_dir_if_present(dir)?;
        std::fs::create_dir_all(dir)?;
        install(dir)?;
        std::fs::write(dir.join(INSTALL_DONE), "")
    }

    fn npm(dir: &Path, args: &[&str]) -> Command {
        let mut c = tool(NPM);
        c.args(args)
            .args(["--no-audit", "--no-fund"])
            .current_dir(dir);
        c
    }

    /// How many times curl retries a failed transfer.
    const CURL_RETRIES: &str = "3";

    /// How long a transfer may bring less than a byte a second, `--speed-time`'s
    /// default floor, before curl aborts it as a timeout, which `--retry` counts
    /// as transient; with no such limit, one that stops moving never ends
    /// (<https://curl.se/docs/manpage.html#--speed-time>,
    /// <https://curl.se/docs/manpage.html#--retry>).
    const CURL_STALL: Duration = Duration::from_secs(30);

    /// Which part of a response curl fetches, and its flags: [`curl_get`]
    /// reads any, and [`curl_download`] saves a `Body`.
    enum Curl {
        /// The headers, redirects unfollowed: a redirect's `location` is the answer.
        Headers,
        /// Whether the file answers at the end of its redirects, as jcode's
        /// installer probes an asset (`scripts/install.sh:250`).
        Probe,
        Body,
    }

    impl Curl {
        const fn flags(&self) -> &'static str {
            match self {
                Self::Headers => "-sSI",
                Self::Probe => "-sSIL",
                Self::Body => "-sSL",
            }
        }
    }

    /// What curl writes to stdout after a transfer, "independently of if the
    /// file transfer was successful or not": the last response's code
    /// (<https://curl.se/docs/manpage.html#--write-out>).
    const RESPONSE_CODE: &str = "%{response_code}";

    /// The lowest status of an HTTP error
    /// (<https://www.rfc-editor.org/rfc/rfc9110.html#section-15>).
    const HTTP_ERROR: u16 = 400;

    /// What [`RESPONSE_CODE`] reads when no response arrived: the code "is zero
    /// if no server response code has been received"
    /// (<https://curl.se/libcurl/c/CURLINFO_RESPONSE_CODE.html>).
    const NO_RESPONSE: u16 = 0;

    /// `url`'s headers or body.
    fn curl_get(url: &str, part: Curl) -> std::io::Result<Vec<u8>> {
        let dir = tempfile::tempdir()?;
        let answer = dir.path().join("answer");
        curl(url, part, &answer)?;
        std::fs::read(answer)
    }

    fn curl_download(url: &str, dest: &Path) -> std::io::Result<()> {
        curl(url, Curl::Body, dest)
    }

    /// `url`'s `part` written to the file `to`, never stdout: before it
    /// retries, curl removes the body the failed attempt wrote to an output
    /// file, and none it wrote to stdout
    /// (<https://curl.se/docs/manpage.html#--retry>).
    fn curl(url: &str, part: Curl, to: &Path) -> std::io::Result<()> {
        let out = curl_command(url, part, to, CURL_STALL)
            .output()
            .map_err(|e| std::io::Error::other(format!("curl {url}: {e}")))?;
        curl_answer(url, out.status, &out.stdout, &out.stderr)
    }

    /// [`curl`]'s command, giving up an attempt once it stalls for `stall`.
    fn curl_command(url: &str, part: Curl, to: &Path, stall: Duration) -> Command {
        let mut c = tool(CURL);
        c.arg(part.flags()).arg("-o").arg(to);
        c.arg("--speed-time").arg(stall.as_secs().to_string());
        // `--retry` alone gives up on a dropped connection, and curl 8.14 then
        // exits 0 over the cut-off body
        // (<https://github.com/curl/curl/blob/curl-8_14_1/src/tool_operate.c>'s
        // `retrycheck`). No `--fail`, which would make a 404 an error to retry.
        c.args(["--retry", CURL_RETRIES, "--retry-all-errors"]);
        c.args(["--write-out", RESPONSE_CODE, url]);
        c
    }

    /// Why a curl run of `url` that wrote out `stdout` ([`RESPONSE_CODE`])
    /// failed, if it did: curl's own failure, an HTTP error, which it exits 0
    /// over without `--fail`, or no response code.
    fn curl_answer(
        url: &str,
        status: ExitStatus,
        stdout: &[u8],
        stderr: &[u8],
    ) -> std::io::Result<()> {
        let code = std::str::from_utf8(stdout)
            .ok()
            .and_then(|code| code.parse::<u16>().ok())
            .filter(|code| *code != NO_RESPONSE);
        match code {
            Some(code) if status.success() && code < HTTP_ERROR => Ok(()),
            _ => Err(std::io::Error::other(format!(
                "curl {url} answered {} and exited {status}: {}",
                code.map_or_else(
                    || "no response code".to_owned(),
                    |code| format!("HTTP {code}")
                ),
                String::from_utf8_lossy(stderr).trim()
            ))),
        }
    }

    /// Run `c` to success. Its error names the program and arguments alone: a
    /// `Command`'s `Debug` prints its environment, npm's credentials included.
    fn succeed(mut c: Command) -> std::io::Result<()> {
        let status = c.status()?;
        if status.success() {
            return Ok(());
        }
        let args: Vec<_> = c.get_args().collect();
        Err(std::io::Error::other(format!(
            "{} {args:?} exited {status}",
            c.get_program().to_string_lossy()
        )))
    }

    /// `npm install <spec>` into `dir`. An install script may write where its
    /// CLI's home variables point, so each points into the install, never at
    /// the operator's.
    fn npm_install(p: &Profile, dir: &Path, spec: &str) -> Command {
        let mut c = npm(dir, &["install", spec]);
        for var in p.home_vars() {
            c.env(var, dir.join("homes").join(var));
        }
        c
    }

    /// The release `versions` names for `p`.
    fn resolve(p: &Profile, versions: &Versions) -> Result<Version, String> {
        match versions {
            Versions::Pinned => pin::pinned(p.descriptor()),
            Versions::Exact(release) => Ok(release.clone()),
            Versions::Latest => latest(&p.package),
        }
    }

    /// The release `package`'s feed names as its latest.
    fn latest(package: &Package) -> Result<Version, String> {
        match *package {
            Package::Npm(package) => {
                // A bare name reads npm's `tag` config, which an operator's
                // `.npmrc` can point at another dist-tag
                // (https://github.com/npm/cli/blob/83ea1a1c19648a6b4f5e52a498d8a6aaaf60e52b/lib/commands/view.js#L141-L145).
                let spec = format!("{package}@latest");
                let out = tool(NPM)
                    .args(["view", &spec, "version"])
                    .output()
                    .map_err(|e| format!("npm view {spec}: {e}"))?;
                npm_release(&spec, out.status, &out.stdout, &out.stderr)
            }
            Package::GithubRelease {
                repo,
                latest: hermetic::Latest::Marked,
                ..
            }
            | Package::UvLocked(repo) => marked_latest(repo),
            Package::GithubRelease {
                repo,
                assets,
                sums,
                latest: hermetic::Latest::Carrying(fallback),
            } => {
                let asset = asset_here(assets).map_err(|e| e.to_string())?;
                let fallback = *fallback.here();
                let pages = (1..).map(|page| releases_page(repo, page));
                carrying_release(fallback, &marked_latest(repo)?, pages, |v| {
                    carries(fallback, asset, sums, |name, part| {
                        curl_get(&release_file(repo, v, name), part)
                    })
                })
            }
            Package::UpdaterManifest {
                manifest,
                platforms,
                ..
            } => {
                let here = asset_here(platforms).map_err(|e| e.to_string())?;
                let current = fetch_manifest(manifest, here).map_err(|e| e.to_string())?;
                Version::parse(&current.version)
                    .map_err(|_| format!("{here}'s manifest names {:?}", current.version))
            }
            Package::VersionPointer { base, pointer, .. } => {
                let url = feed_file(base, pointer.here());
                let body = curl_get(&url, Curl::Body).map_err(|e| e.to_string())?;
                let text = String::from_utf8_lossy(&body);
                let version = pointer_release(&text).map_err(|why| format!("{url}: {why}"))?;
                Version::parse(version).map_err(|_| format!("{url} names {version:?}"))
            }
        }
    }

    /// One platform's build, as an updater manifest and a manifest lock name it.
    #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
    struct Build {
        version: String,
        url: String,
        sha512: String,
    }

    /// `platform`'s build that the updater serves now.
    fn fetch_manifest(manifest: &str, platform: &str) -> std::io::Result<Build> {
        let url = manifest.replace("{platform}", platform);
        Ok(serde_json::from_slice(&curl_get(&url, Curl::Body)?)?)
    }

    /// The pinned build of every platform, as `--record` writes it.
    #[derive(Debug, serde::Serialize, serde::Deserialize)]
    struct ManifestLock {
        version: String,
        platforms: std::collections::BTreeMap<String, Build>,
    }

    /// `p`'s committed manifest lock, if it has one.
    fn committed_lock(p: &Profile) -> std::io::Result<Option<ManifestLock>> {
        match p.manifest_lock().map(std::fs::read_to_string) {
            Some(Ok(text)) => Ok(Some(serde_json::from_str(&text)?)),
            Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(None),
        }
    }

    /// The lock of `version`: `committed` when it pins it, since the updater
    /// serves only its newest build, else every platform's current manifest, each
    /// of which must serve `version`, so the pin installs on every leg.
    fn lock_of(
        committed: Option<ManifestLock>,
        manifest: &str,
        platforms: &[(&str, &str, &'static str)],
        version: &Version,
    ) -> std::io::Result<ManifestLock> {
        if let Some(lock) = committed.filter(|l| {
            l.version == version.to_string()
                && platforms
                    .iter()
                    .all(|(_, _, pf)| l.platforms.contains_key(*pf))
        }) {
            return Ok(lock);
        }
        let mut lock = ManifestLock {
            version: version.to_string(),
            platforms: std::collections::BTreeMap::new(),
        };
        for (_, _, platform) in platforms {
            let build = fetch_manifest(manifest, platform)?;
            if build.version != lock.version {
                return Err(std::io::Error::other(format!(
                    "{platform}'s manifest serves {}, not {version}",
                    build.version
                )));
            }
            lock.platforms.insert((*platform).to_string(), build);
        }
        Ok(lock)
    }

    /// Refuses a recording that moves a pin to `repin` unless every platform's
    /// binary of that release is vouched for, as `fetch` reads the files, so the
    /// pin installs on every leg: a GitHub release's sums file lists each asset
    /// (a [`hermetic::Latest::Carrying`] release need carry only the recording
    /// host's), and a [`Package::VersionPointer`] serves each object's own.
    fn installs_everywhere(
        package: Package,
        repin: Option<&Version>,
        mut fetch: impl FnMut(&str) -> std::io::Result<Vec<u8>>,
    ) -> std::io::Result<()> {
        let Some(version) = repin else {
            return Ok(());
        };
        match package {
            Package::GithubRelease {
                repo, assets, sums, ..
            } => {
                let listed = fetch(&release_file(repo, version, sums))?;
                match unlisted(&String::from_utf8_lossy(&listed), assets)[..] {
                    [] => Ok(()),
                    ref missing => Err(std::io::Error::other(format!(
                        "v{version}'s {sums} lists no {}, so a pin there installs on no such platform",
                        missing.join(", ")
                    ))),
                }
            }
            // A failed fetch is an object the feed does not serve.
            Package::VersionPointer { base, objects, .. } => {
                let missing: Vec<String> = objects
                    .iter()
                    .map(|(_, _, object)| object_of(object, version))
                    .filter(|object| {
                        fetch(&sums_of(base, object)).map_or(true, |sums| {
                            !digest::lists(&String::from_utf8_lossy(&sums), object)
                        })
                    })
                    .collect();
                match &missing[..] {
                    [] => Ok(()),
                    missing => Err(std::io::Error::other(format!(
                        "{version} serves no sums line for {}, so a pin there installs on no such platform",
                        missing.join(", ")
                    ))),
                }
            }
            _ => Ok(()),
        }
    }

    /// `name` among a [`Package::VersionPointer`]'s files.
    fn feed_file(base: &str, name: &str) -> String {
        format!("{base}/{name}")
    }

    /// The sums file vouching for `object` of the feed at `base`.
    fn sums_of(base: &str, object: &str) -> String {
        feed_file(base, &format!("{object}.sha256"))
    }

    /// A [`Package::VersionPointer`] object's name at `version`.
    fn object_of(object: &str, version: &Version) -> String {
        object.replace(hermetic::VERSION_SLOT, &version.to_string())
    }

    fn unlisted(sums: &str, assets: &[(&str, &str, &'static str)]) -> Vec<&'static str> {
        assets
            .iter()
            .map(|(_, _, asset)| *asset)
            .filter(|asset| !digest::lists(sums, asset))
            .collect()
    }

    /// `platform`'s build of `version`: the lock's when it pins that version,
    /// else the updater's when it serves it now.
    fn build_of(
        lock: Option<&ManifestLock>,
        manifest: &str,
        platform: &str,
        version: &Version,
    ) -> std::io::Result<Build> {
        let wanted = version.to_string();
        if let Some(build) = lock
            .filter(|l| l.version == wanted)
            .and_then(|l| l.platforms.get(platform))
        {
            return Ok(build.clone());
        }
        let current = fetch_manifest(manifest, platform)?;
        if current.version == wanted {
            return Ok(current);
        }
        Err(std::io::Error::other(format!(
            "no {platform} build of {version}: the lock pins {}, the updater serves {}",
            lock.map_or("none", |l| l.version.as_str()),
            current.version
        )))
    }

    /// Whether `bytes` hash to the lowercase hex SHA-512 `want`.
    fn matches_sha512(bytes: &[u8], want: &str) -> bool {
        digest::digest_hex::<sha2::Sha512>(bytes) == want
    }

    const CURL: &str = "curl";
    const GIT: &str = "git";
    const TAR: &str = "tar";
    const TARBALL_SUFFIX: &str = ".tar.gz";
    const UV: &str = "uv";

    /// The release a `releases/latest` response's `location` names: the last
    /// one, since a retried `-I` fetch leaves each attempt's headers in turn
    /// (curl 8.14.1 `src/tool_cb_hdr.c:282-313` counts none toward what
    /// `src/tool_operate.c:504` removes).
    fn latest_tag(headers: &str) -> Option<Version> {
        let location = headers.lines().rev().find_map(|l| {
            let (name, value) = l.split_once(':')?;
            name.eq_ignore_ascii_case("location").then(|| value.trim())
        })?;
        release_tag(location.rsplit_once("/tag/")?.1)
    }

    /// The release a `v<version>` tag names.
    fn release_tag(tag: &str) -> Option<Version> {
        Version::parse(tag.strip_prefix('v')?).ok()
    }

    /// The release GitHub marks `repo`'s latest, which `releases/latest`
    /// redirects to
    /// (<https://docs.github.com/en/repositories/releasing-projects-on-github/linking-to-releases#linking-to-the-latest-release>).
    fn marked_latest(repo: &str) -> Result<Version, String> {
        let url = format!("https://github.com/{repo}/releases/latest");
        let headers = curl_get(&url, Curl::Headers).map_err(|e| e.to_string())?;
        latest_tag(&String::from_utf8_lossy(&headers))
            .ok_or_else(|| format!("{url} redirected to no release tag"))
    }

    /// `name` among the files of `repo`'s `v<version>` release.
    fn release_file(repo: &str, version: &Version, name: &str) -> String {
        format!("https://github.com/{repo}/releases/download/v{version}/{name}")
    }

    /// Whether a release whose files `fetch` reads by name carries `asset` as
    /// `fallback`'s installer asks, which takes a file it can't read as one
    /// the release lacks.
    fn carries(
        fallback: Fallback,
        asset: &str,
        sums: &str,
        fetch: impl Fn(&str, Curl) -> std::io::Result<Vec<u8>>,
    ) -> bool {
        let Ok(listed) = fetch(sums, Curl::Body) else {
            return false;
        };
        let listed = String::from_utf8_lossy(&listed);
        match fallback {
            // `scripts/install.sh:244-256`.
            Fallback::Newest => digest::lists(&listed, asset) && fetch(asset, Curl::Probe).is_ok(),
            // `scripts/install.ps1:149-160`.
            Fallback::First => names_artifact(&listed, asset),
        }
    }

    /// What install.ps1's sums check takes after an artifact's name
    /// (`scripts/install.ps1:155`).
    const PS1_EXTENSION: &str = r"\.(zip|tar\.gz|exe)\b";

    /// Whether `sums` names `asset`'s artifact, `asset` short of the
    /// extension [`PS1_EXTENSION`] matches, as install.ps1's regex does.
    fn names_artifact(sums: &str, asset: &str) -> bool {
        regex::Regex::new(&format!("{PS1_EXTENSION}$"))
            .map(|extension| extension.replace(asset, "").into_owned())
            .and_then(|artifact| {
                regex::Regex::new(&format!("{}{PS1_EXTENSION}", regex::escape(&artifact)))
            })
            .is_ok_and(|named| named.is_match(sums))
    }

    /// As many releases as a page of GitHub's listing holds
    /// (<https://docs.github.com/en/rest/releases/releases#list-releases--parameters>), as both of
    /// jcode's installers read a page (`scripts/install.sh:393`,
    /// `scripts/install.ps1:173`).
    const RELEASES_PER_PAGE: usize = 100;

    /// The most pages of releases both of jcode's installers read
    /// (`scripts/install.sh:391`, `scripts/install.ps1:171`).
    const RELEASE_PAGES: usize = 5;

    fn releases_page(repo: &str, page: u32) -> Result<Vec<ListedRelease>, String> {
        let url = format!(
            "https://api.github.com/repos/{repo}/releases?per_page={RELEASES_PER_PAGE}&page={page}"
        );
        let body = curl_get(&url, Curl::Body).map_err(|e| e.to_string())?;
        serde_json::from_slice(&body).map_err(|e| format!("{url}: {e}"))
    }

    /// What both of jcode's installers read of a listed release
    /// (`scripts/install.sh:394-398`, `scripts/install.ps1:181-184`).
    #[derive(serde::Deserialize)]
    struct ListedRelease {
        tag_name: String,
        draft: bool,
        prerelease: bool,
    }

    impl ListedRelease {
        /// Its release, when it is a stable `v<major>.<minor>.<patch>` one.
        fn stable(&self) -> Option<Version> {
            if self.draft || self.prerelease {
                return None;
            }
            release_tag(&self.tag_name).filter(|v| v.pre.is_empty() && v.build.is_empty())
        }
    }

    /// The release [`hermetic::Latest::Carrying`] takes: `marked` when it
    /// `carries`, else the other stable one `fallback` takes from at most
    /// [`RELEASE_PAGES`], else `marked` again, as the installers
    /// [`Fallback::Newest`] and [`Fallback::First`] mirror return it.
    fn carrying_release<E>(
        fallback: Fallback,
        marked: &Version,
        pages: impl IntoIterator<Item = Result<Vec<ListedRelease>, E>>,
        mut carries: impl FnMut(&Version) -> bool,
    ) -> Result<Version, E> {
        if carries(marked) {
            return Ok(marked.clone());
        }
        for page in pages.into_iter().take(RELEASE_PAGES) {
            let page = page?;
            let mut stable: Vec<Version> = page.iter().filter_map(ListedRelease::stable).collect();
            let reads_on = match fallback {
                // `scripts/install.sh:398-399`.
                Fallback::Newest if stable.is_empty() => break,
                Fallback::Newest => {
                    stable.sort_unstable_by(|a, b| b.cmp(a));
                    true
                }
                // `scripts/install.ps1:198`.
                Fallback::First => page.len() == RELEASES_PER_PAGE,
            };
            if let Some(v) = stable.into_iter().find(|v| v != marked && carries(v)) {
                return Ok(v);
            }
            if !reads_on {
                break;
            }
        }
        Ok(marked.clone())
    }

    /// This platform's binary among a release's `assets`.
    fn asset_here(assets: &[(&str, &str, &'static str)]) -> std::io::Result<&'static str> {
        let here = (std::env::consts::OS, std::env::consts::ARCH);
        assets
            .iter()
            .find(|(os, arch, _)| (*os, *arch) == here)
            .map(|(_, _, asset)| *asset)
            .ok_or_else(|| std::io::Error::other(format!("no release asset for {here:?}")))
    }

    /// Downloads `asset` of `repo`'s `v<version>` release, holds it to the
    /// release's `sums` file, and installs its binary at `to`. A failure leaves no
    /// install marker, so [`install_once`] discards the download.
    fn fetch_release(
        repo: &str,
        version: &Version,
        asset: &str,
        sums: &str,
        to: &Path,
    ) -> std::io::Result<()> {
        let fetch =
            |name: &str, dest: &Path| curl_download(&release_file(repo, version, name), dest);
        let listed = to.with_file_name(sums);
        fetch(sums, &listed)?;
        let payload = to.with_file_name("payload");
        fetch(asset, &payload)?;
        if !digest::vouches(
            &std::fs::read_to_string(&listed)?,
            asset,
            &std::fs::read(&payload)?,
        ) {
            return Err(std::io::Error::other(format!(
                "{asset} does not match v{version}'s {sums}"
            )));
        }
        install_payload(&payload, asset.strip_suffix(TARBALL_SUFFIX), to)
    }

    /// Installs a download's binary at `to`: a tarball's `member`, else the
    /// download itself. The tarball's other files land beside it: jcode's x86_64
    /// Linux `member` only execs one, which its installer copies too
    /// (`scripts/install.sh:516-521`).
    fn install_payload(payload: &Path, member: Option<&str>, to: &Path) -> std::io::Result<()> {
        match member {
            Some(member) => {
                let dir = to.with_file_name("");
                let mut untar = tool(TAR);
                untar.arg("-xzf").arg(payload).arg("-C").arg(&dir);
                succeed(untar)?;
                std::fs::rename(dir.join(member), to)?;
            }
            None => std::fs::rename(payload, to)?,
        }
        make_executable(to)
    }

    fn make_executable(path: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        }
        #[cfg(not(unix))]
        let _ = path;
        Ok(())
    }

    /// How many of npm's `npm error` lines a report carries: its code and
    /// summary, not the operator's log path that follows.
    const NPM_ERROR_LINES: usize = 2;

    /// The release `npm view <spec> version` answered, strict, or why there is
    /// none: an absent `latest` tag exits 0 with nothing on stdout
    /// (<https://github.com/npm/cli/blob/83ea1a1c19648a6b4f5e52a498d8a6aaaf60e52b/lib/commands/view.js#L190>).
    fn npm_release(
        spec: &str,
        status: ExitStatus,
        stdout: &[u8],
        stderr: &[u8],
    ) -> Result<Version, String> {
        if !status.success() {
            let stderr = String::from_utf8_lossy(stderr);
            let why: Vec<&str> = stderr
                .lines()
                .filter(|l| l.starts_with("npm error"))
                .take(NPM_ERROR_LINES)
                .collect();
            return Err(match why.as_slice() {
                [] => format!("npm view {spec} exited {status}"),
                _ => format!("npm view {spec} failed: {}", why.join("; ")),
            });
        }
        let v = String::from_utf8_lossy(stdout).trim().to_string();
        if v.is_empty() {
            return Err(format!("npm gave no version for {spec}"));
        }
        Version::parse(&v).map_err(|_| format!("npm view {spec} gave {v:?}, not a release"))
    }

    /// The CLI at the version this run tests, installed into its own prefix the
    /// way users install it.
    fn install_cli(tier: &Path, p: &Profile, version: &Version) -> std::io::Result<Installed> {
        let prefix = tier.join("cli").join(format!("{}-{version}", p.source));
        let name = p.invocation[0];
        match p.package {
            // Its own install scripts run, since they link the binary: npm 12
            // blocks a dependency's unless the project's `allowScripts` allows it
            // (https://docs.npmjs.com/cli/v12/commands/npm-install-scripts#description),
            // and npm 11 only one the field denies
            // (https://github.com/npm/cli/blob/v11.21.3/workspaces/arborist/lib/arborist/rebuild.js#L206-L208).
            Package::Npm(package) => {
                let spec = format!("{package}@{version}");
                install_once(&prefix, |dir| {
                    let project = serde_json::json!({
                        "private": true,
                        "allowScripts": { &spec: true },
                    });
                    std::fs::write(dir.join("package.json"), project.to_string())?;
                    succeed(npm_install(p, dir, &spec))
                })?;
                let modules = prefix.join("node_modules");
                let bin = modules.join(".bin");
                Ok(Installed {
                    launch: Launch::of(&modules.join(package), &bin, name)?,
                    bin,
                })
            }
            Package::GithubRelease {
                repo, assets, sums, ..
            } => {
                let program = prefix.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
                install_once(&prefix, |_| {
                    fetch_release(repo, version, asset_here(assets)?, sums, &program)
                })?;
                Ok(Installed {
                    launch: Launch {
                        program,
                        args: Vec::new(),
                        env: Vec::new(),
                    },
                    bin: prefix,
                })
            }
            Package::UvLocked(repo) => {
                let src = prefix.join("src");
                install_once(&prefix, |_| {
                    let mut clone = tool(GIT);
                    clone
                        .args(["clone", "--quiet", "--depth", "1", "--branch"])
                        .arg(format!("v{version}"))
                        .arg(format!("https://github.com/{repo}.git"))
                        .arg(&src);
                    succeed(clone)?;
                    // A workspace's members, a Python of uv's own at the tag's pin and
                    // no operator's uv config, as hermes's installer syncs
                    // (`pm/environment.py:655-656`, `scripts/install.sh:21` at v1.1.2);
                    // `UV_NO_CONFIG` is `--no-config`
                    // (https://docs.astral.sh/uv/reference/environment/#uv_no_config),
                    // which disables `.python-version` discovery too
                    // (https://docs.astral.sh/uv/concepts/python-versions/#python-version-files).
                    let python = std::fs::read_to_string(src.join(".python-version"))?;
                    let mut sync = tool(UV);
                    sync.args(["sync", "--frozen", "--all-packages", "--managed-python"])
                        .args(["--python", python.trim()])
                        .env("UV_NO_CONFIG", "1")
                        .current_dir(&src);
                    succeed(sync)
                })?;
                let bin = src
                    .join(".venv")
                    .join(if cfg!(windows) { "Scripts" } else { "bin" });
                Ok(Installed {
                    launch: Launch {
                        program: bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX)),
                        args: Vec::new(),
                        env: Vec::new(),
                    },
                    bin,
                })
            }
            // As agy's own installer does: the build's SHA-512 against the
            // manifest's, then its tarball's binary installed under the CLI's
            // name (https://antigravity.google/cli/install.sh, `:54`, `:191-196`, `:210`).
            Package::UpdaterManifest {
                manifest,
                platforms,
                member,
            } => {
                let program = prefix.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
                install_once(&prefix, |dir| {
                    let lock = committed_lock(p)?;
                    let build = build_of(lock.as_ref(), manifest, asset_here(platforms)?, version)?;
                    let payload = dir.join("payload");
                    curl_download(&build.url, &payload)?;
                    if !matches_sha512(&std::fs::read(&payload)?, &build.sha512) {
                        return Err(std::io::Error::other(format!(
                            "{} does not match its manifest's SHA-512",
                            build.url
                        )));
                    }
                    install_payload(
                        &payload,
                        build.url.ends_with(TARBALL_SUFFIX).then_some(member),
                        &program,
                    )
                })?;
                Ok(Installed {
                    launch: Launch {
                        program,
                        args: Vec::new(),
                        env: Vec::new(),
                    },
                    bin: prefix,
                })
            }
            // As grok's installer does: the plain object held to its sums file,
            // linked under the CLI's name (https://x.ai/cli/unified/install.sh,
            // `:567-579`, `:593`).
            Package::VersionPointer { base, objects, .. } => {
                let program = prefix.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
                install_once(&prefix, |dir| {
                    let object = object_of(asset_here(objects)?, version);
                    let sums = curl_get(&sums_of(base, &object), Curl::Body)?;
                    let payload = dir.join("payload");
                    curl_download(&feed_file(base, &object), &payload)?;
                    if !digest::vouches(
                        &String::from_utf8_lossy(&sums),
                        &object,
                        &std::fs::read(&payload)?,
                    ) {
                        return Err(std::io::Error::other(format!(
                            "{object} does not match its sums file"
                        )));
                    }
                    install_payload(&payload, None, &program)
                })?;
                Ok(Installed {
                    launch: Launch {
                        program,
                        args: Vec::new(),
                        env: Vec::new(),
                    },
                    bin: prefix,
                })
            }
        }
    }

    /// An installed CLI: the directory holding its command, which the sandbox's
    /// PATH names, and how to start it.
    struct Installed {
        bin: PathBuf,
        launch: Launch,
    }

    /// How to start an installed command; on Windows not the `.cmd` npm
    /// writes. std runs a batch file's arguments through `cmd.exe` escaping,
    /// refuses at spawn any it "might not be possible to safely escape", and
    /// says not to rely on it
    /// (<https://doc.rust-lang.org/1.100.0/std/process/index.html#batch-file-special-handling>):
    /// a CLI's free-text prompt is one. And std's `kill` is `TerminateProcess`
    /// (<https://github.com/rust-lang/rust/blob/1.100.0/library/std/src/sys/process/windows.rs#L725-L726>),
    /// which ends only "the specified process"
    /// (<https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-terminateprocess>),
    /// so aimock's node would outlive a killed npm shim.
    #[derive(Debug, PartialEq, Eq)]
    struct Launch {
        program: PathBuf,
        args: Vec<String>,
        /// What the entry's shebang sets.
        env: Vec<(String, String)>,
    }

    impl Launch {
        /// `name` from the package at `package` npm linked into `bin`: on Unix
        /// the link itself, which the kernel runs by its shebang; on Windows
        /// what npm's shim there runs ([`Self::from_bin_field`]).
        fn of(package: &Path, bin: &Path, name: &str) -> std::io::Result<Self> {
            if cfg!(windows) {
                Self::from_bin_field(package, bin, name)
            } else {
                Ok(Self {
                    program: bin.join(name),
                    args: Vec::new(),
                    env: Vec::new(),
                })
            }
        }

        /// What npm's Windows shim runs for `name`, as cmd-shim writes it
        /// (`npm/cmd-shim` `lib/index.js:48-58,73-119` @v9.0.2): a `bin`
        /// entry with a shebang runs under its program (the `.exe` beside the
        /// shim if there is one) with its arguments and variables, and one
        /// without (a PE) runs itself.
        fn from_bin_field(package: &Path, bin: &Path, name: &str) -> std::io::Result<Self> {
            let manifest: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(package.join("package.json"))?)?;
            let rel = match &manifest["bin"] {
                serde_json::Value::String(only) => Some(only.as_str()),
                bins => bins[name].as_str(),
            }
            .ok_or_else(|| {
                std::io::Error::other(format!("{} has no bin {name}", package.display()))
            })?;
            let entry = package.join(rel);
            let text = String::from_utf8_lossy(&std::fs::read(&entry)?).into_owned();
            let first = text.trim().lines().next().unwrap_or_default();
            Ok(match Shebang::parse(first)? {
                None => Self {
                    program: entry,
                    args: Vec::new(),
                    env: Vec::new(),
                },
                Some(sb) => {
                    let beside = bin.join(format!("{}.exe", sb.program));
                    let mut args = sb.args;
                    args.push(entry.to_string_lossy().into_owned());
                    Self {
                        program: if beside.is_file() {
                            beside
                        } else {
                            PathBuf::from(sb.program)
                        },
                        args,
                        env: sb.env,
                    }
                }
            })
        }

        /// The command line, program first.
        fn argv(&self) -> Vec<OsString> {
            std::iter::once(self.program.clone().into_os_string())
                .chain(self.args.iter().map(OsString::from))
                .collect()
        }
    }

    /// cmd-shim's own `shebangExpr` (`lib/index.js:24` @v9.0.2).
    const SHEBANG_EXPR: &str =
        r"^#!\s*(?:/usr/bin/env\s+(?:-S\s+)?((?:[^ \t=]+=[^ \t=]+\s+)*))?([^ \t]+)(.*)$";

    /// A `#!` line as cmd-shim reads it: `/usr/bin/env`, an optional `-S`,
    /// leading `VAR=value` words, then the program and its arguments.
    #[derive(Debug, PartialEq, Eq)]
    struct Shebang {
        program: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    }

    impl Shebang {
        fn parse(line: &str) -> std::io::Result<Option<Self>> {
            let expr = regex::Regex::new(SHEBANG_EXPR).map_err(std::io::Error::other)?;
            Ok(expr.captures(line).map(|c| Self {
                program: c[2].to_owned(),
                args: c[3].split_whitespace().map(str::to_owned).collect(),
                env: c
                    .get(1)
                    .map_or("", |vars| vars.as_str())
                    .split_whitespace()
                    .filter_map(|var| var.split_once('='))
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect(),
            }))
        }
    }

    /// One sandbox ([`SandboxEnv`]), with the profile's own env and config.
    struct Sandbox {
        dir: SandboxDir,
        env: SandboxEnv,
        /// Where the headless pixtuoid listens and the recorder tees to.
        scene: Endpoint,
    }

    /// Where a run's sandbox sits: the fixed one when it records, whose paths
    /// the fixtures carry, else one of its own, so a replay never waits on a
    /// recording.
    enum SandboxDir {
        Recording(HeldDir),
        Replay(RunDir),
    }

    impl SandboxDir {
        /// `root`: the capture root a recording's fixed sandbox sits under.
        fn of_run(record: bool, root: &Path) -> std::io::Result<Self> {
            if record {
                return Ok(Self::Recording(HeldDir::capture_sandbox(root)?));
            }
            // Under the temp root's long form: a Windows runner's TEMP is an 8.3
            // short path, which a CLI's realpath disagrees with, and openclaw's
            // plugin copy then refuses its plugin (`@openclaw/fs-safe`
            // `src/copy-root-file-sync.ts:57`, `:77-79` at v0.24.2).
            Ok(Self::Replay(RunDir::new(
                tempfile::tempdir_in(dunce::canonicalize(std::env::temp_dir())?)?.keep(),
            )))
        }

        fn path(&self) -> &Path {
            match self {
                Self::Recording(held) => held.path(),
                Self::Replay(own) => own.path(),
            }
        }
    }

    impl Sandbox {
        fn new(
            dir: SandboxDir,
            p: &Profile,
            cli_bin: &Path,
            ports: Ports,
            workspace: &Path,
        ) -> std::io::Result<Self> {
            let mut env = SandboxEnv::new(dir.path(), p.home_vars(), Some(cli_bin))?;
            let expand = |t: &str| expanded(t, ports);
            // Every child gets the profile's env, `connect`'s spawned CLI included;
            // the CLI under test also gets it in the plan's `cli_env` (`Sandbox::cli_env`).
            for (k, v) in p.env {
                env.set(*k, expand(v));
            }
            let sandbox = Self {
                scene: Endpoint::in_dir(dir.path(), "scene"),
                dir,
                env,
            };
            for c in p.config {
                let home = sandbox.var(c.home).ok_or_else(|| {
                    std::io::Error::other(format!(
                        "{}: config home {} is not sandboxed",
                        p.source, c.home
                    ))
                })?;
                let file = home.join(c.path);
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(
                    &file,
                    config_text(c.template, ports, &reported_cwd(workspace)),
                )?;
            }
            Ok(sandbox)
        }

        /// The profile's pairs as this sandbox holds them, then what the CLI's
        /// launch sets, for the recorder to set on the CLI; a later pair wins.
        fn cli_env(&self, p: &Profile, launch: &Launch) -> BTreeMap<String, String> {
            p.env
                .iter()
                .filter_map(|(k, _)| {
                    self.var_os(k)
                        .map(|v| ((*k).to_owned(), v.to_string_lossy().into_owned()))
                })
                .chain(launch.env.iter().map(|(k, v)| (k.clone(), v.clone())))
                .collect()
        }

        fn var(&self, key: &str) -> Option<PathBuf> {
            self.var_os(key).map(PathBuf::from)
        }

        /// Where `p`'s CLI registers its sessions, if pixtuoid reads that: Claude
        /// Code's, on unix alone.
        fn registry(&self, p: &Profile) -> std::io::Result<Option<PathBuf>> {
            if !cfg!(unix) || p.source != claude_code::SOURCE_NAME {
                return Ok(None);
            }
            let home = p.descriptor().home_env.and_then(|home| self.var(home));
            home.and_then(|home| claude_code::registry_dir(&home.join("projects")))
                .map(Some)
                .ok_or_else(|| std::io::Error::other("Claude Code's registry is not sandboxed"))
        }

        fn var_os(&self, key: &str) -> Option<&OsString> {
            self.env.var_os(key)
        }

        fn command(&self, program: impl AsRef<OsStr>) -> Command {
            self.env.command(program)
        }
    }

    /// A child killed when the run ends, however it ends.
    struct Reaped(Child);

    impl Drop for Reaped {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// What every run in one invocation shares.
    struct Ctx {
        tier: PathBuf,
        built: Built,
        /// Whether its runs record, and so run in the one canonical workspace.
        record: bool,
        aimock: Aimock,
    }

    /// The file in the tier whose lock each invocation holds.
    const TIER_LOCK: &str = "hermetic.lock";

    /// The workspace a run's CLI works in: the canonical one when it records,
    /// whose path the fixtures carry, else one of its own under the same root.
    fn run_workspace(record: bool) -> std::io::Result<(Option<RunDir>, PathBuf)> {
        if record {
            return Ok((None, capture_workspace()?));
        }
        let own = tempfile::Builder::new()
            .prefix("pixtuoid-run-")
            .tempdir_in(capture_root()?)?
            .keep();
        let workspace = own.join(capture_workspace_tail());
        Ok((Some(RunDir::new(own)), workspace))
    }

    /// `p`'s CLI at `version` installed and sandboxed, with the workspace it
    /// runs in.
    fn sandboxed(
        ctx: &Ctx,
        p: &Profile,
        version: &Version,
        ports: Ports,
    ) -> std::io::Result<((PathBuf, Option<RunDir>), Installed, Sandbox)> {
        let (own, workspace) = run_workspace(ctx.record)?;
        if let Some(found) = outside_config(
            p.system_config.here(),
            p.ancestor_config,
            &workspace,
            std::env::var_os("USER").as_deref().and_then(OsStr::to_str),
        ) {
            return Err(std::io::Error::other(format!(
                "{found} configures {} from outside the sandbox",
                p.source
            )));
        }
        let cli = install_cli(&ctx.tier, p, version)?;
        let sandbox = Sandbox::new(
            SandboxDir::of_run(ctx.record, &capture_root()?)?,
            p,
            &cli.bin,
            ports,
            &workspace,
        )?;
        Ok(((workspace, own), cli, sandbox))
    }

    /// `scenario`'s run in a sandbox of its own, connected first, and the
    /// sandbox, which an install lifecycle goes on in.
    fn run_one(
        ctx: &Ctx,
        p: &Profile,
        scenario: &Scenario,
        version: &Version,
        dir: &Path,
    ) -> std::io::Result<(Manifest, Sandboxed)> {
        let (ports, _) = Ports::pick(0)?;
        let ((workspace, workspace_root), cli, sandbox) = sandboxed(ctx, p, version, ports)?;
        connect(
            &sandbox.env,
            &ctx.built.pixtuoid,
            p.source,
            &mut std::fs::File::create(dir.join("connect.log"))?,
        )?;
        let run = Sandboxed {
            ports,
            workspace,
            _workspace_root: workspace_root,
            cli,
            sandbox,
        };
        Ok((turn(ctx, p, scenario, &run, dir)?, run))
    }

    /// A sandbox `p`'s CLI is installed in, the workspace it runs in, and its
    /// run's ports.
    struct Sandboxed {
        ports: Ports,
        workspace: PathBuf,
        _workspace_root: Option<RunDir>,
        cli: Installed,
        sandbox: Sandbox,
    }

    /// `p`'s install lifecycle ([`STEPS`]) in `run`, the sandbox `scenario` ran
    /// in connected, so the CLI has run as a user's has; then `scenario`'s turn
    /// under its last uninstall, the steps' record and the turn's capture in
    /// `dir` (`verify::verify_lifecycle` judges them).
    fn run_lifecycle(
        ctx: &Ctx,
        p: &Profile,
        scenario: &Scenario,
        run: &Sandboxed,
        dir: &Path,
    ) -> std::io::Result<Manifest> {
        let sandbox = &run.sandbox;
        let pixtuoid = |args: &[&str]| -> std::io::Result<(Option<serde_json::Value>, String)> {
            let out = sandbox.command(&ctx.built.pixtuoid).args(args).output()?;
            let rows: Vec<serde_json::Value> =
                serde_json::from_slice(&out.stdout).unwrap_or_default();
            let row = rows.into_iter().find(|r| r["id"] == p.source);
            Ok((row, String::from_utf8_lossy(&out.stderr).trim().to_owned()))
        };
        let mut records = Vec::new();
        for step in STEPS {
            let (row, stderr) = pixtuoid(&[step.command(), p.source, "--json"])?;
            let field = |r: &Option<serde_json::Value>, k: &str| {
                r.as_ref().and_then(|r| r[k].as_str()).map(str::to_owned)
            };
            let health = match step {
                Step::Disconnect => None,
                Step::Connect => match pixtuoid(&["sources", "--json"])? {
                    (Some(r), _) if r["connected"] != true => {
                        Some("sources --json shows it disconnected".into())
                    }
                    (Some(r), _) if r["cli_present"] != true => {
                        Some("sources --json doesn't find its CLI".into())
                    }
                    (Some(r), _) => field(&Some(r), "health"),
                    (None, e) => Some(format!("sources --json has no row for it: {e}")),
                },
            };
            records.push(StepRecord {
                step: *step,
                outcome: field(&row, "outcome"),
                message: field(&row, "message").or_else(|| (!stderr.is_empty()).then_some(stderr)),
                health,
            });
        }
        std::fs::write(
            dir.join(LIFECYCLE_RECORD),
            serde_json::to_string_pretty(&records)?,
        )?;
        turn(ctx, p, scenario, run, dir)
    }

    /// The last line of a recorder's `log` that isn't blank. The CLI it runs
    /// writes there too, any bytes it likes.
    fn last_line(log: &[u8]) -> String {
        String::from_utf8_lossy(log)
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or_default()
            .to_owned()
    }

    /// `scenario`'s turn in `run`'s sandbox, connected or not: the scripted
    /// model, a headless pixtuoid and the recorder, its capture and manifest in
    /// `dir`.
    fn turn(
        ctx: &Ctx,
        p: &Profile,
        scenario: &Scenario,
        run: &Sandboxed,
        dir: &Path,
    ) -> std::io::Result<Manifest> {
        let Ctx { built, aimock, .. } = ctx;
        let Sandboxed {
            ports,
            workspace,
            cli,
            sandbox,
            ..
        } = run;
        let port = ports.model;
        let script = render_script(p, scenario, workspace, sandbox.dir.path())?;
        let mut model = tool(&aimock.launch.program);
        model
            .args(&aimock.launch.args)
            .envs(aimock.launch.env.iter().map(|(k, v)| (k, v)));
        let model = Reaped(
            model
                // Codex's subagent tools are namespaced Responses tools
                // (https://github.com/openai/codex/blob/rust-v0.172.0/codex-rs/core/src/tools/handlers/multi_agents/spawn.rs#L34),
                // which only this mode lets a script call
                // (https://github.com/CopilotKit/aimock/blob/v1.62.0/CHANGELOG.md?plain=1#L585).
                .args(["--responses-tools", "extended"])
                .args(["-p", &port.to_string(), "-f"])
                .arg(&script)
                .stdout(log(dir, AIMOCK_LOG)?)
                .stderr(log(dir, AIMOCK_LOG)?)
                .spawn()?,
        );
        wait_until("aimock", BOOT, || Ok(http_get(port, "/v1/models").is_ok()))?;

        // A CLI that has run before has its root; create it so the sandbox
        // matches.
        let mut prepare = sandbox.command(&built.recorder);
        prepare.args(Invocation::prepare_root_args(sandbox.dir.path(), p.source));
        succeed(prepare)?;

        let scene = Reaped(
            sandbox
                .command(&built.pixtuoid)
                .args(["run", "--headless", "--log-level", "warn", "--socket"])
                .arg(sandbox.scene.path())
                .stdout(log(dir, SCENE_LOG)?)
                .stderr(log(dir, SCENE_LOG)?)
                .spawn()?,
        );
        wait_until("the headless pixtuoid's endpoint", BOOT, || {
            Ok(sandbox.scene.accepting())
        })?;

        let plan_file = plan_for(
            &RecorderRun {
                out: dir,
                scene: sandbox.scene.path(),
                within: sandbox.dir.path(),
                workspace,
                cli_env: &sandbox.cli_env(p, &cli.launch),
                cli_version: &cli_version(sandbox, p, &cli.launch)?,
                launch: &cli.launch,
                driver: &built.driver,
                ports: *ports,
            },
            p,
            scenario,
        )?
        .write_to(dir)?;
        let mut recorder = sandbox.command(&built.recorder);
        recorder
            .args(Invocation::plan_args(&plan_file))
            .stdout(log(dir, RECORDER_LOG)?)
            .stderr(log(dir, RECORDER_LOG)?);
        let recorder = match sandbox.registry(p)? {
            None => recorder.status()?,
            Some(sessions) => {
                let mut rests = log(dir, REST_LOG)?;
                let done = AtomicBool::new(false);
                std::thread::scope(|s| {
                    let logs = s.spawn(|| log_rests(&sessions, &done, &mut rests));
                    let exit = recorder.status();
                    done.store(true, Ordering::Relaxed);
                    logs.join()
                        .expect("the log's thread never panics")
                        .and(exit)
                })?
            }
        };
        std::thread::sleep(SCENE_SETTLE);
        drop(scene);

        let journal: serde_json::Value =
            serde_json::from_str(&http_get(port, "/__aimock/journal")?)?;
        drop(model);
        std::fs::write(
            dir.join("aimock-journal.json"),
            serde_json::to_string_pretty(&journal)?,
        )?;
        let entries = journal.as_array().cloned().unwrap_or_default();
        let (requests, unmatched) = model_requests(&entries);
        let results_seen = results_seen(&entries);

        // The recorder writes its record only once it harvested the run: a
        // missing one means it exited before, its log ending on why.
        let capture: CaptureRecord = match std::fs::read_to_string(dir.join(CAPTURE_RECORD)) {
            Ok(text) => serde_json::from_str(&text)?,
            Err(_) => {
                let last = last_line(&std::fs::read(dir.join(RECORDER_LOG)).unwrap_or_default());
                return Err(std::io::Error::other(format!(
                    "the recorder exited {recorder} with no {CAPTURE_RECORD}: {last}"
                )));
            }
        };
        let manifest = Manifest {
            source: p.source.into(),
            scenario: scenario.name.into(),
            capture,
            aimock: aimock.version.clone(),
            requests,
            unmatched,
            results_seen,
        };
        std::fs::write(dir.join(MANIFEST), serde_json::to_string_pretty(&manifest)?)?;
        Ok(manifest)
    }

    /// Config a CLI would read that no sandbox home redirects: one of
    /// `system_config`'s places, its [`Placeholder::User`] the operator's
    /// (unchecked with none), or one of `ancestor_config` in an ancestor of
    /// `workspace`, which need not exist yet. An ancestor may be a symlink (macOS's `/tmp`), so
    /// the ancestors of the nearest existing one's target count too.
    fn outside_config(
        system_config: &[HostConfig],
        ancestor_config: &[&str],
        workspace: &Path,
        user: Option<&str>,
    ) -> Option<String> {
        let lexical = workspace.ancestors().skip(1);
        let real = lexical
            .clone()
            .find_map(|a| std::fs::canonicalize(a).ok())
            .into_iter()
            .flat_map(|r| r.ancestors().map(Path::to_path_buf).collect::<Vec<_>>());
        let ancestors: Vec<PathBuf> = lexical.map(Path::to_path_buf).chain(real).collect();
        let inherited = ancestors
            .iter()
            .flat_map(|dir| ancestor_config.iter().map(move |name| dir.join(name)))
            .find(|path| path.exists())
            .map(|path| path.display().to_string());
        system_config
            .iter()
            .find_map(|row| host_config_found(row, user))
            .or(inherited)
    }

    /// `row`, as found on this host.
    fn host_config_found(row: &HostConfig, user: Option<&str>) -> Option<String> {
        match row {
            HostConfig::Path(path) => {
                let path = match user {
                    _ if !path.contains(Placeholder::User.as_str()) => (*path).to_owned(),
                    Some(name) => path.replace(Placeholder::User.as_str(), name),
                    None => return None,
                };
                let path = pixtuoid_core::harness::host::known_folders_expanded(&path)?;
                path.exists().then(|| path.display().to_string())
            }
            #[cfg(windows)]
            HostConfig::Registry { hive, sub } => {
                pixtuoid_core::harness::host::registry_key_exists(*hive, sub)
                    .then(|| format!(r"{}\{sub}", hive.name()))
            }
            #[cfg(not(windows))]
            HostConfig::Registry { .. } => None,
        }
    }

    /// The CLI's `--version`, asked of it alone in the sandbox the run uses:
    /// the recorder cannot repeat a launch through an interpreter.
    fn cli_version(sandbox: &Sandbox, p: &Profile, launch: &Launch) -> std::io::Result<String> {
        let probe = required_version_probe(p.descriptor())?;
        let out = sandbox
            .command(&launch.program)
            .args(&launch.args)
            .args(&probe[1..])
            .envs(launch.env.iter().map(|(k, v)| (k, v)))
            .output()?;
        version_answer(&out).ok_or_else(|| {
            std::io::Error::other(format!(
                "{:?} {:?} answered nothing (exit {})",
                launch.program,
                &probe[1..],
                out.status
            ))
        })
    }

    /// What the tier decides about one recorder run.
    struct RecorderRun<'a> {
        /// The raw capture goes here.
        out: &'a Path,
        /// Teed to the headless scene listening here.
        scene: &'a Path,
        /// Its harvest held inside this sandbox.
        within: &'a Path,
        /// The workspace the CLI runs in, as this tier resolved it.
        workspace: &'a Path,
        /// Set on the CLI after the recorder's scrub.
        cli_env: &'a BTreeMap<String, String>,
        cli_version: &'a str,
        launch: &'a Launch,
        /// [`Built::driver`].
        driver: &'a Path,
        /// What the daemon, invocation and second-turn words spell as ports.
        ports: Ports,
    }

    /// The plan the recorder runs one scenario from: every word finished here,
    /// since the recorder expands nothing but the session its second turn names.
    fn plan_for(
        run: &RecorderRun<'_>,
        p: &Profile,
        scenario: &Scenario,
    ) -> std::io::Result<CapturePlan> {
        let text = |s: &OsStr| {
            s.to_str()
                .map(str::to_owned)
                .ok_or_else(|| std::io::Error::other(format!("{s:?} is not UTF-8")))
        };
        let plan_error = std::io::Error::other;
        let path = |p: &Path| AbsPath::try_from(p).map_err(plan_error);
        let launch = run.launch.argv();
        let launch = launch
            .iter()
            .map(|w| text(w))
            .collect::<std::io::Result<Vec<_>>>()?;
        let ported = |word: &str| expanded(word, run.ports);
        let prompt = scenario.prompt();
        let prompted =
            |word: &str, prompt: &str| ported(word).replace(Placeholder::Prompt.as_str(), prompt);
        let with_launch =
            |words: Vec<String>| launch.iter().cloned().chain(words).collect::<Vec<_>>();
        let daemon = match &p.daemon {
            Some(d) => Some(DaemonPlan {
                start: Argv::resolved(with_launch(d.start.iter().map(|w| ported(w)).collect()))
                    .map_err(plan_error)?,
                ready: Argv::resolved(with_launch(d.ready.iter().map(|w| ported(w)).collect()))
                    .map_err(plan_error)?,
                env: d
                    .env
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            }),
            None => None,
        };
        let second_turn = match (scenario.headless_second(), p.second_turn) {
            (Some(second), Some(words)) => {
                let words = with_launch(
                    words[1..]
                        .iter()
                        .map(|w| match second {
                            Second::Prompt(prompt) => prompted(w, prompt),
                            Second::Bare => ported(w),
                        })
                        .collect(),
                )
                .into_iter()
                .map(Word::try_from)
                .collect::<Result<Vec<_>, _>>()
                .map_err(plan_error)?;
                Some(Argv::try_from(words).map_err(plan_error)?)
            }
            _ => None,
        };
        let first_turn = match scenario.surface {
            Surface::Headless => with_launch(
                p.invocation[1..]
                    .iter()
                    .map(|w| prompted(w, prompt))
                    .chain(scenario.turn.args.iter().map(|w| (*w).to_owned()))
                    .collect(),
            ),
            Surface::Tui { row, .. } => {
                let mut words = vec![text(run.driver.as_os_str())?];
                let line = tui::CommandLine {
                    source: p.source.to_owned(),
                    scenario: scenario.name.to_owned(),
                    log: run.out.join(TUI_LOG),
                    scene_log: run.out.join(SCENE_LOG),
                    prompt: prompt.to_owned(),
                    program: run
                        .launch
                        .argv()
                        .into_iter()
                        .chain(row.args().iter().map(|w| OsString::from(ported(w))))
                        .collect(),
                };
                for arg in line.to_args() {
                    words.push(text(&arg)?);
                }
                words
            }
        };
        Ok(CapturePlan {
            source: p.source.to_owned(),
            scenario: scenario.name.to_owned(),
            out: path(run.out)?,
            tee: path(run.scene)?,
            within: path(run.within)?,
            workspace: path(run.workspace)?,
            cli_version: NonEmpty::try_from(run.cli_version).map_err(std::io::Error::other)?,
            cli_env: run.cli_env.clone(),
            seed: scenario
                .seed(p.source)
                .map(|dir| {
                    text(dir.as_os_str())
                        .and_then(|t| NonEmpty::try_from(t).map_err(std::io::Error::other))
                })
                .transpose()?,
            daemon,
            first_turn: Argv::resolved(first_turn).map_err(plan_error)?,
            second_turn,
            server_stop: p
                .server_stop
                .map(|words| {
                    Argv::resolved(with_launch(words[1..].iter().map(|w| ported(w)).collect()))
                })
                .transpose()
                .map_err(plan_error)?,
        })
    }

    /// The requests aimock answered and those no script line matched, every
    /// GET aside: a GET is a model catalog's, which no script answers (hermes
    /// probes LM Studio's `/api/v1/models`, `agent/model_metadata.py:758` at
    /// v1.1.2).
    fn model_requests(journal: &[serde_json::Value]) -> (usize, usize) {
        let requests: Vec<_> = journal.iter().filter(|e| e["method"] != "GET").collect();
        let unmatched = requests
            .iter()
            .filter(|e| e["response"]["fixture"].is_null())
            .count();
        (requests.len(), unmatched)
    }

    /// The requests whose messages, as aimock normalized them, carry a tool result.
    fn results_seen(journal: &[serde_json::Value]) -> usize {
        journal
            .iter()
            .filter(|e| {
                e["body"]["messages"]
                    .as_array()
                    .is_some_and(|m| m.iter().any(|m| m["role"] == "tool"))
            })
            .count()
    }

    /// The scenario's script with its placeholders expanded in every string,
    /// written into `into`: a CLI that takes an absolute path gets the one the
    /// recorder runs it in, as its own cwd reads it, and a reply waits for the
    /// note the tool read.
    fn render_script(
        p: &Profile,
        scenario: &Scenario,
        workspace: &Path,
        into: &Path,
    ) -> std::io::Result<PathBuf> {
        let mut script: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(scenario.script(p.source))?)?;
        expand_strings(&mut script, &p.script_values(&reported_cwd(workspace)));
        let out = into.join("script.json");
        std::fs::write(&out, serde_json::to_string_pretty(&script)?)?;
        Ok(out)
    }

    /// A [`ConfigFile`](pixtuoid_core::harness::hermetic::ConfigFile)'s text
    /// with its placeholders expanded.
    fn config_text(template: &str, ports: Ports, workspace: &str) -> String {
        expanded(template, ports)
            .replace(
                Placeholder::WorkspaceSlashed.as_str(),
                &workspace.replace('\\', "/"),
            )
            .replace(Placeholder::Workspace.as_str(), workspace)
    }

    /// A profile string with its run's ports, the dummy key and the provider
    /// name in it.
    fn expanded(template: &str, ports: Ports) -> String {
        // A literal copy can drift from the word that selects it, as jcode's
        // `--provider-profile` selects its config's `[providers.*]` table.
        debug_assert!(
            !template.contains(PROVIDER),
            "{template:?} spells {PROVIDER}: write {}",
            Placeholder::Provider.as_str()
        );
        template
            .replace(Placeholder::Port.as_str(), &ports.model.to_string())
            .replace(Placeholder::DaemonPort.as_str(), &ports.daemon.to_string())
            .replace(Placeholder::Key.as_str(), DUMMY_KEY)
            .replace(Placeholder::Provider.as_str(), PROVIDER)
    }

    /// `workspace` as a CLI's `getcwd` reports it: Unix's realpath (macOS's
    /// `/tmp` is `/private/tmp`); Windows' cwd reads back as it was set, and
    /// canonicalizing would resolve a junction it never sees. The workspace may
    /// not exist yet (a config seeded before the recorder makes it), so its
    /// nearest existing ancestor is the part resolved.
    fn reported_cwd(workspace: &Path) -> String {
        let workspace = if cfg!(windows) {
            workspace.to_path_buf()
        } else {
            workspace
                .ancestors()
                .find_map(|have| {
                    let real = std::fs::canonicalize(have).ok()?;
                    let tail = workspace.strip_prefix(have).ok()?;
                    // `join("")` would end the path in a separator.
                    Some(if tail.as_os_str().is_empty() {
                        real
                    } else {
                        real.join(tail)
                    })
                })
                .unwrap_or_else(|| workspace.to_path_buf())
        };
        workspace.to_string_lossy().into_owned()
    }

    /// Replace every placeholder inside `v`'s strings: a raw `C:\…` spliced
    /// into JSON text would be an invalid escape.
    fn expand_strings(v: &mut serde_json::Value, values: &[(&str, String)]) {
        match v {
            serde_json::Value::String(text) => {
                for (k, value) in values {
                    *text = text.replace(k, value);
                }
            }
            serde_json::Value::Array(items) => {
                items.iter_mut().for_each(|i| expand_strings(i, values));
            }
            serde_json::Value::Object(map) => {
                map.values_mut().for_each(|i| expand_strings(i, values));
            }
            _ => {}
        }
    }

    /// One child's stdout and stderr, interleaved in one file of the run.
    fn log(dir: &Path, name: &str) -> std::io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(name))
    }

    /// The ports one run uses, each free when picked: the scripted model's, which
    /// [`Placeholder::Port`] names, and a daemon's, which [`Placeholder::DaemonPort`] names.
    #[derive(Debug, Clone, Copy)]
    struct Ports {
        model: u16,
        daemon: u16,
    }

    impl Ports {
        /// A run's ports, and `extra` more, all free now.
        fn pick(extra: usize) -> std::io::Result<(Self, Vec<u16>)> {
            let held = free_ports(2 + extra)?;
            let (run, rest) = held.split_at(2);
            let ports = Self {
                model: run[0],
                daemon: run[1],
            };
            Ok((ports, rest.to_vec()))
        }
    }

    /// `n` ports free now, held together while picked so no two are one.
    fn free_ports(n: usize) -> std::io::Result<Vec<u16>> {
        let held = (0..n)
            .map(|_| TcpListener::bind("127.0.0.1:0"))
            .collect::<std::io::Result<Vec<_>>>()?;
        held.iter().map(|l| Ok(l.local_addr()?.port())).collect()
    }

    /// A bare HTTP/1.0 GET to aimock on loopback: the core crate carries no
    /// HTTP client, and this is the whole of the protocol the tier needs.
    fn http_get(port: u16, path: &str) -> std::io::Result<String> {
        let mut s = TcpStream::connect(("127.0.0.1", port))?;
        s.set_read_timeout(Some(HTTP_READ_TIMEOUT))?;
        write!(s, "GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n")?;
        let mut raw = String::new();
        s.read_to_string(&mut raw)?;
        let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
        if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
            return Err(std::io::Error::other(format!(
                "GET {path}: {}",
                head.lines().next().unwrap_or("")
            )));
        }
        Ok(body.to_string())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use pixtuoid_core::harness::capture_sandbox;
        use pixtuoid_core::harness::host::SANDBOX_HOMES;
        use pixtuoid_core::harness::plan::{DEFAULT_PROMPT, Resolved};
        use strum::VariantArray;

        const TEST_PORTS: Ports = Ports {
            model: 4321,
            daemon: 4322,
        };

        fn args(v: &[&str]) -> Vec<String> {
            v.iter().map(|s| (*s).to_string()).collect()
        }

        #[test]
        fn the_versions_flag_leads_and_the_rest_selects() {
            let a = parse(&args(&["--cli", "latest", "codex", "tool-run"])).expect("parse");
            assert_eq!(a.versions, Versions::Latest);
            assert!(a.selects("codex", "tool-run"));
            assert!(!a.selects("codex", "other"));
            assert!(!a.selects("opencode", "tool-run"));
            let a = parse(&[]).expect("parse");
            assert_eq!(a.versions, Versions::Pinned);
            assert!(a.selects("anything", "at-all"));
            assert!(parse(&args(&["--cli"])).is_err());
            assert!(parse(&args(&["--cli", "newest"])).is_err());
            let a = parse(&args(&["--cli", "1.2.3", "codex"])).expect("parse");
            assert_eq!(a.versions, Versions::Exact(Version::new(1, 2, 3)));
            assert!(
                parse(&args(&["--cli", "1.x"])).is_err(),
                "a release, never a range"
            );
            assert!(parse(&args(&["codex", "tool-run", "extra"])).is_err());
        }

        #[test]
        fn a_shard_runs_its_own_sources_and_names_only_their_absences() {
            let shard = |n: usize| parse(&args(&["--shard", &n.to_string()])).expect("parse");
            for (i, sources) in SHARDS.iter().enumerate() {
                let a = shard(i + 1);
                assert_eq!(a.check(false), Ok(()));
                assert_eq!(
                    a.shard.map(|(n, _)| n),
                    Some(i + 1),
                    "--shard counts from 1"
                );
                for p in PROFILES {
                    assert_eq!(
                        a.selects(p.source, "tool-run"),
                        sources.contains(&p.source),
                        "{} in shard {}",
                        p.source,
                        i + 1
                    );
                }
                let named = not_run(&a, true);
                let every = not_run(&parse(&[]).expect("parse"), true);
                let own: Vec<&String> = every
                    .iter()
                    .filter(|r| sources.iter().any(|s| r.starts_with(&format!("{s}/"))))
                    .collect();
                assert_eq!(named.iter().collect::<Vec<_>>(), own);
            }
            for bad in ["0", &(SHARDS.len() + 1).to_string(), "one"] {
                assert_eq!(parse(&args(&["--shard", bad])), Err(shard_usage()), "{bad}");
            }
            assert_eq!(parse(&args(&["--shard"])), Err(shard_usage()));
            let named = parse(&args(&["--shard", "1", "codex"])).expect("parse");
            assert!(named.check(false).is_err(), "a shard and a source");
        }

        #[test]
        fn a_recording_that_fails_fails_the_run() {
            let refused = || Err(std::io::Error::other("personal data"));
            let Err(Some(entry)) = recorded("codex", Ok(()), Some(refused)) else {
                panic!("a refused recording leaves no entry");
            };
            assert_eq!(entry.key, "codex (recording)");
            assert_eq!(
                entry.verdict.findings(),
                [(Label::Fail, "personal data".to_string())]
            );
            assert!(recorded("codex", Ok(()), Some(|| Ok(()))).is_ok());
        }

        #[test]
        fn a_run_at_another_version_is_never_recorded() {
            let other = || Err("another version".to_string());
            let step = || -> std::io::Result<()> { panic!("recorded") };
            assert!(matches!(
                recorded("codex", other(), Some(step)),
                Err(Some(_))
            ));
            let unasked = None::<fn() -> std::io::Result<()>>;
            assert!(matches!(recorded("codex", other(), unasked), Err(None)));
            assert!(recorded("codex", Ok(()), unasked).is_ok());
        }

        #[test]
        fn a_live_tier_s_exit_reads_pass_or_fail() {
            let Some(live) = &hermetic::profile("openclaw").expect("openclaw").live else {
                panic!("openclaw runs live");
            };
            let label = |code| live_verdict(live, code).label();
            assert_eq!(label(Some(0)), Label::Pass);
            assert_eq!(label(Some(1)), Label::Fail);
            assert_eq!(label(None), Label::Fail, "a signal");
        }

        #[test]
        fn a_windows_leg_runs_what_renders_under_conpty_and_names_the_rest() {
            let grok = hermetic::profile("grok").expect("grok's profile");
            let every = parse(&args(&[])).expect("parse");
            let names = |windows| -> Vec<&str> {
                selected(&every, grok, windows)
                    .iter()
                    .map(|s| s.name)
                    .collect()
            };
            assert_eq!(
                names(true),
                [
                    "tool-run",
                    "tool-error",
                    "subagent",
                    "background-subagent",
                    "subagent-stop-hook",
                    "model-error",
                    "ask-user"
                ]
            );
            assert_eq!(
                names(false),
                [
                    "tool-run",
                    "tool-error",
                    "subagent",
                    "background-subagent",
                    "subagent-stop-hook",
                    "permission",
                    "subagent-permission",
                    "model-error",
                    "ask-user",
                    "two-turn"
                ]
            );
            assert!(not_run(&every, false).is_empty());
            let r = report(&Versions::Pinned, None, &[], &[], &not_run(&every, true));
            assert!(
                r.ends_with(
                    "\nNot run here: opencode/ask (its TUI was never run under ConPTY) \
                     opencode/dismiss (its TUI was never run under ConPTY) \
                     opencode/cancel (its TUI was never run under ConPTY) \
                     grok/permission (its TUI paints nothing under ConPTY) \
                     grok/subagent-permission (its TUI paints nothing under ConPTY) \
                     grok/two-turn (its TUI paints nothing under ConPTY) \
                     copilot/move (its TUI was never run under ConPTY) \
                     copilot/esc-refusal (its TUI was never run under ConPTY) \
                     copilot/approve (its TUI was never run under ConPTY) \
                     copilot/cancel (its TUI was never run under ConPTY) \
                     copilot/ask (its TUI was never run under ConPTY) \
                     openclaw/live (its tier waits on a Unix socket)\n"
                ),
                "{r}"
            );
            assert!(!report(&Versions::Pinned, None, &[], &[], &[]).contains("Not run"));
            let judged = |n| vec![PathBuf::new(); n];
            let leg = |windows| judged(names(windows).len());
            assert!(judges_leg(grok, &leg(true), true), "grok moves on Windows");
            assert!(!judges_leg(grok, &judged(names(false).len() - 1), false));
            assert!(judges_leg(grok, &leg(false), false));
        }

        #[test]
        fn verdicts_hold_each_runs_source_key_version_label_and_findings() {
            let blocked = Entry::new(
                "opencode",
                "opencode/tool-run".into(),
                Some("1.0.0".into()),
                Verdict::new(vec![(Label::Blocked, "npm view failed".into())]),
            );
            let moved = vec![Moved {
                source: "kimi".into(),
                version: "2.0.0".into(),
            }];
            assert_eq!(
                verdicts(&[blocked], moved.clone()),
                Verdicts {
                    runs: vec![RunVerdict {
                        source: "opencode".into(),
                        key: "opencode/tool-run".into(),
                        version: Some("1.0.0".into()),
                        label: Label::Blocked,
                        findings: vec![(Label::Blocked, "npm view failed".into())],
                    }],
                    moved,
                }
            );
        }

        #[test]
        fn a_turn_the_recorder_killed_skips_the_rest_of_its_source() {
            use pixtuoid_core::harness::{ProcessExit, SecondTurn};
            let p = hermetic::profile("dsh").expect("dsh's profile");
            let ended = |end, second: Option<ProcessExit>| Manifest {
                source: "dsh".into(),
                scenario: "subagent".into(),
                capture: CaptureRecord {
                    workspace: PathBuf::from("/ws"),
                    cli: "dsh".into(),
                    version: "0.2.1".into(),
                    end,
                    give_up_reason: None,
                    incomplete: None,
                    second_turn: second.map(|end| SecondTurn { end }),
                    server_stop: None,
                    note_survived: true,
                },
                aimock: "1.45.1".into(),
                requests: 4210,
                unmatched: 0,
                results_seen: 0,
            };
            let ran = |m: Manifest| move |_: &Version| Ok((m, ()));
            let never = |_: &Version| -> std::io::Result<(Manifest, ())> {
                panic!("a hung release ran again")
            };
            let installed = Ok(Version::new(0, 2, 1));
            let mut release = Release {
                installed: &installed,
                hung: None,
            };
            let ok = |r: std::io::Result<(Manifest, ())>| r.expect("it ran");
            ok(release.run(p, "tool-run", ran(ended(ProcessExit::Exited(1), None))));
            ok(release.run(p, "subagent", ran(ended(ProcessExit::OutOfTime, None))));
            let skipped = "skipped: dsh hung in subagent";
            let after = release.run(p, "permission", never).expect_err("skipped");
            assert_eq!(after.to_string(), skipped);
            let lifecycle = release.run(p, LIFECYCLE, never).expect_err("skipped");
            assert_eq!(lifecycle.to_string(), skipped);
            assert_eq!(release.not_run(p, "permission"), skipped);

            let mut release = Release {
                installed: &installed,
                hung: None,
            };
            let second = ended(ProcessExit::Exited(0), Some(ProcessExit::OutOfTime));
            ok(release.run(p, LIFECYCLE, ran(second)));
            assert_eq!(
                release
                    .run(p, "subagent", never)
                    .expect_err("skipped")
                    .to_string(),
                "skipped: dsh hung in lifecycle"
            );
            let unresolved = Err("npm view failed".to_owned());
            let mut release = Release {
                installed: &unresolved,
                hung: None,
            };
            assert_eq!(
                release
                    .run(p, "tool-run", never)
                    .expect_err("unresolved")
                    .to_string(),
                "npm view failed"
            );
            assert_eq!(
                release.not_run(p, "tool-run"),
                "its tool-run run was not judged"
            );
        }

        #[test]
        fn the_reports_title_is_the_worst_verdict_or_that_nothing_ran() {
            let os = std::env::consts::OS;
            let host = ["git version 2.55.0".to_string()];
            let pass = Entry::new(
                "codex",
                "codex/tool-run".into(),
                Some("codex-cli 0.155.1".into()),
                Verdict::new(vec![]),
            );
            let blocked = || {
                Entry::new(
                    "opencode",
                    "opencode/tool-run".into(),
                    None,
                    Verdict::new(vec![(Label::Blocked, "npm view failed".into())]),
                )
            };
            let r = report(&Versions::Latest, None, &host, &[pass, blocked()], &[]);
            assert_eq!(
                r.lines().next(),
                Some(format!("# hermetic, latest CLIs on {os}: Blocked").as_str())
            );
            assert!(r.contains("Host: git version 2.55.0"), "{r}");
            assert!(r.contains("## opencode/tool-run: Blocked\n- Blocked: npm view failed"));
            assert!(r.contains("## codex/tool-run (codex-cli 0.155.1): Pass"));
            let r = report(&Versions::Pinned, None, &host, &[blocked()], &[]);
            assert_eq!(
                r.lines().next(),
                Some(format!("# hermetic, verified CLIs on {os}: NOTHING RAN").as_str())
            );
            // The script lost a CLI that then exited: it ran, and its drift is the title.
            let lost = Entry::new(
                "codex",
                "codex/tool-run".into(),
                None,
                Verdict::new(vec![
                    (Label::Blocked, "exit 1".into()),
                    (Label::Script, "1 unmatched".into()),
                ]),
            );
            let r = report(&Versions::Latest, None, &host, &[lost, blocked()], &[]);
            assert_eq!(
                r.lines().next(),
                Some(format!("# hermetic, latest CLIs on {os}: Script").as_str())
            );
            // A shard's leg names it, so a reader tells two legs of one OS apart.
            let r = report(&Versions::Latest, Some(2), &host, &[blocked()], &[]);
            assert_eq!(
                r.lines().next(),
                Some(format!("# hermetic, latest CLIs on {os}, shard 2: NOTHING RAN").as_str())
            );
        }

        #[cfg(unix)]
        #[test]
        fn config_outside_the_sandbox_is_found_through_a_symlinked_ancestor() {
            let d = tempfile::tempdir().expect("tempdir");
            let real = d.path().join("real/sub");
            std::fs::create_dir_all(&real).expect("mkdir");
            std::os::unix::fs::symlink(&real, d.path().join("alias")).expect("symlink");
            // The workspace and its parent don't exist yet, as on a clean runner.
            let workspace = d.path().join("alias/capture/proj");
            let names = &["hermetic-probe.md"];
            assert_eq!(outside_config(&[], names, &workspace, None), None);
            let planted = d.path().join("real/hermetic-probe.md");
            std::fs::write(&planted, "").expect("plant");
            let found = outside_config(&[], names, &workspace, None).expect("found");
            assert_eq!(
                std::fs::canonicalize(found).ok(),
                std::fs::canonicalize(&planted).ok()
            );
        }

        /// A profile's rows are `'static`; a test's temp path lives for the run.
        fn path_row(p: &Path) -> HostConfig {
            HostConfig::Path(Box::leak(p.to_string_lossy().into_owned().into_boxed_str()))
        }

        #[test]
        fn a_listed_system_path_is_config_outside_the_sandbox_once_it_exists() {
            let d = tempfile::tempdir().expect("tempdir");
            let workspace = d.path().join("proj");
            let system = d.path().join("etc-cli");
            let listed = [path_row(&system)];
            assert_eq!(
                outside_config(&listed, &[], &workspace, None),
                None,
                "listed but absent"
            );
            std::fs::create_dir(&system).expect("mkdir");
            assert_eq!(
                outside_config(&listed, &[], &workspace, None),
                Some(system.display().to_string())
            );
        }

        #[test]
        fn a_per_user_system_path_is_the_operators_and_unchecked_with_no_user() {
            let d = tempfile::tempdir().expect("tempdir");
            let workspace = d.path().join("proj");
            let per_user = d.path().join("prefs").join("alice").join("managed.plist");
            let pattern = d
                .path()
                .join("prefs")
                .join(Placeholder::User.as_str())
                .join("managed.plist");
            // The placeholder kept literal, and expanded to nothing: what the
            // no-user arm would find if it checked anything.
            for planted in [&per_user, &pattern, &d.path().join("prefs/managed.plist")] {
                std::fs::create_dir_all(planted.parent().expect("parent")).expect("mkdir");
                std::fs::write(planted, "").expect("plant");
            }
            let rows = [path_row(&pattern)];
            assert_eq!(
                outside_config(&rows, &[], &workspace, Some("alice")),
                Some(per_user.display().to_string())
            );
            assert_eq!(outside_config(&rows, &[], &workspace, Some("bob")), None);
            assert_eq!(
                outside_config(&rows, &[], &workspace, None),
                None,
                "no user: unchecked"
            );
        }

        #[cfg(windows)]
        #[test]
        fn a_registry_row_is_config_outside_the_sandbox_while_its_key_exists() {
            use pixtuoid_core::harness::host::Hive;
            let present = HostConfig::Registry {
                hive: Hive::Hkcu,
                sub: "Software",
            };
            assert_eq!(
                host_config_found(&present, None).as_deref(),
                Some(r"HKCU\Software")
            );
            let absent = HostConfig::Registry {
                hive: Hive::Hkcu,
                sub: r"Software\pixtuoid-absent-row",
            };
            assert_eq!(host_config_found(&absent, None), None);
        }

        fn launch_of(program: &str) -> Launch {
            Launch {
                program: PathBuf::from(program),
                args: Vec::new(),
                env: Vec::new(),
            }
        }

        /// A path rooted where this host roots one: a plan refuses a relative path,
        /// and `/sb` is not absolute on Windows.
        fn host(tail: &str) -> PathBuf {
            std::env::temp_dir().join(tail)
        }

        fn plan_in(
            out: &Path,
            cli_env: &BTreeMap<String, String>,
            launch: &Launch,
            p: &Profile,
            scenario: &Scenario,
        ) -> CapturePlan {
            plan_for(
                &RecorderRun {
                    out,
                    scene: &host("sb/scene.sock"),
                    within: &host("sb"),
                    workspace: &host("ws/proj"),
                    cli_env,
                    cli_version: "1.2.3",
                    launch,
                    driver: Path::new("/build/tui_drive"),
                    ports: TEST_PORTS,
                },
                p,
                scenario,
            )
            .expect("a plan")
        }

        fn plan_of(p: &Profile, scenario: &Scenario) -> CapturePlan {
            plan_in(
                &host("runs/x"),
                &BTreeMap::new(),
                &launch_of(&format!("/cli/{}", p.source)),
                p,
                scenario,
            )
        }

        fn strings(argv: &Argv<Resolved>) -> Vec<String> {
            argv.strings()
        }

        #[test]
        fn the_recorder_is_held_to_the_sandbox_and_handed_the_clis_env() {
            let p = &PROFILES[0];
            let launch = Launch {
                program: PathBuf::from("/cli/node"),
                args: vec!["/cli/entry.js".into()],
                env: Vec::new(),
            };
            let env = BTreeMap::from([("A".to_owned(), "b".to_owned())]);
            let plan = plan_in(&host("runs/x"), &env, &launch, p, &p.scenarios[0]);
            let path = |p: &str| AbsPath::try_from(host(p)).expect("absolute");
            assert_eq!(plan.within, path("sb"));
            assert_eq!(plan.tee, path("sb/scene.sock"));
            assert_eq!(plan.out, path("runs/x"));
            assert_eq!(plan.second_turn, None);
            assert_eq!(plan.workspace, path("ws/proj"));
            assert_eq!(plan.cli_env, env);
            assert_eq!(plan.cli_version.as_str(), "1.2.3");
            assert_eq!(
                (plan.source.as_str(), plan.scenario.as_str()),
                (p.source, p.scenarios[0].name)
            );
            let prompt = p.scenarios[0].prompt();
            let want: Vec<String> = ["/cli/node", "/cli/entry.js"]
                .into_iter()
                .map(String::from)
                .chain(
                    p.invocation[1..]
                        .iter()
                        .map(|w| w.replace(Placeholder::Prompt.as_str(), prompt)),
                )
                .chain(p.scenarios[0].turn.args.iter().map(|a| (*a).to_owned()))
                .collect();
            assert_eq!(strings(&plan.first_turn), want);
        }

        #[test]
        fn a_prompted_second_turn_hands_the_recorder_its_args_and_its_words() {
            let p = hermetic::profile("claude-code").expect("claude-code");
            let scenario = p.scenario("ultra-effort").expect("the row");
            let plan = plan_of(p, scenario);
            let Some(Second::Prompt(second)) = scenario.turn.second else {
                panic!("a prompted second turn");
            };
            let want: Vec<Word> = std::iter::once("/cli/claude-code".to_owned())
                .chain(
                    p.second_turn.expect("claude-code has a second turn")[1..]
                        .iter()
                        .map(|w| w.replace(Placeholder::Prompt.as_str(), second)),
                )
                .map(|w| Word::try_from(w).expect("a word"))
                .collect();
            let turn = plan.second_turn.as_ref().expect("a second turn");
            assert_eq!(turn.words(), &want[..]);
            assert!(turn.words().contains(&Word::Session));
            let prompt = scenario.turn.prompt.expect("its own prompt");
            let first = strings(&plan.first_turn);
            assert!(first.iter().any(|a| a == prompt), "{first:?}");
            let args = &first[first.len() - scenario.turn.args.len()..];
            assert_eq!(
                args, scenario.turn.args,
                "the first turn's args follow its invocation"
            );
        }

        #[test]
        fn every_profile_row_plans_with_nothing_left_to_expand() {
            for p in PROFILES {
                for s in p.scenarios {
                    let plan = plan_of(p, s);
                    let json = serde_json::to_string(&plan).expect("json");
                    for ph in Placeholder::VARIANTS {
                        assert!(
                            !json.contains(ph.as_str()),
                            "{}/{}: {} in {json}",
                            p.source,
                            s.name,
                            ph.as_str()
                        );
                    }
                    assert_eq!(
                        serde_json::from_str::<CapturePlan>(&json).expect("a plan"),
                        plan,
                        "{}/{}",
                        p.source,
                        s.name
                    );
                }
            }
        }

        #[test]
        fn a_row_with_no_prompt_of_its_own_hands_the_recorder_the_default_one() {
            let mut seen = 0;
            for p in PROFILES {
                for s in p.scenarios.iter().filter(|s| {
                    s.turn.prompt.is_none()
                        && matches!(s.surface, Surface::Headless)
                        && p.invocation.contains(&Placeholder::Prompt.as_str())
                }) {
                    seen += 1;
                    let first = strings(&plan_of(p, s).first_turn);
                    assert!(
                        first.iter().any(|w| w == DEFAULT_PROMPT),
                        "{}/{}: {first:?}",
                        p.source,
                        s.name
                    );
                }
            }
            assert!(seen > 0, "no row leaves its prompt to the default");
        }

        #[test]
        fn a_bare_second_turn_hands_the_recorder_its_words_with_no_prompt() {
            let p = hermetic::profile("opencode").expect("opencode");
            let scenario = p.scenario("delete").expect("the row");
            assert_eq!(scenario.turn.second, Some(Second::Bare));
            let plan = plan_of(p, scenario);
            let server = format!("http://127.0.0.1:{}", TEST_PORTS.daemon);
            let lit = |w: &str| Word::Lit(Resolved::try_from(w).expect("resolved"));
            assert_eq!(
                plan.second_turn.as_ref().expect("a second turn").words(),
                [
                    lit("/cli/opencode"),
                    lit("session"),
                    lit("delete"),
                    lit("--server"),
                    lit(&server),
                    Word::Session,
                ]
            );
            let daemon = plan.daemon.as_ref().expect("a daemon");
            assert_eq!(
                strings(&daemon.start),
                [
                    "/cli/opencode",
                    "serve",
                    "--stdio",
                    "--port",
                    &TEST_PORTS.daemon.to_string(),
                ]
            );
            assert_eq!(
                strings(&daemon.ready),
                ["/cli/opencode", "session", "list", "--server", &server]
            );
            let first = strings(&plan.first_turn);
            assert!(
                first
                    .windows(2)
                    .any(|w| w[0] == "--server" && w[1] == *server),
                "the turn runs on the daemon: {first:?}"
            );
        }

        /// Every scenario, its TUI ones too: a server any turn started outlives
        /// the run unless stopped after it.
        #[test]
        fn a_server_stop_reaches_the_recorder_for_every_scenario() {
            let p = hermetic::profile("hermes").expect("hermes");
            for scenario in p.scenarios {
                let plan = plan_of(p, scenario);
                let stop = plan.server_stop.as_ref().expect("a server stop");
                assert_eq!(strings(stop), ["/cli/hermes", "gateway", "stop"]);
            }
            let codex = hermetic::profile("codex").expect("codex");
            assert_eq!(plan_of(codex, &codex.scenarios[0]).server_stop, None);
        }

        #[test]
        fn a_daemon_profile_hands_the_recorder_its_daemon_and_its_config_the_held_port() {
            let p = hermetic::profile("openclaw").expect("openclaw");
            let plan = plan_of(p, &p.scenarios[0]);
            let daemon = plan.daemon.as_ref().expect("a daemon");
            assert_eq!(strings(&daemon.start), ["/cli/openclaw", "gateway", "run"]);
            assert_eq!(
                strings(&daemon.ready),
                ["/cli/openclaw", "gateway", "health"]
            );
            assert_eq!(
                daemon.env,
                BTreeMap::from([(
                    "OPENCLAW_GATEWAY_HOST_LIFELINE".to_owned(),
                    "stdin".to_owned()
                )])
            );
            let sandbox = Sandbox::new(
                SandboxDir::of_run(false, Path::new("/nowhere")).expect("own dir"),
                p,
                Path::new("/nowhere/bin"),
                TEST_PORTS,
                Path::new("/nowhere/ws"),
            )
            .expect("sandbox");
            assert_eq!(
                sandbox.var_os("OPENCLAW_GATEWAY_HOST_LIFELINE"),
                None,
                "the CLI, its probes and the live tier keep openclaw's own stop"
            );
            let config: serde_json::Value =
                serde_json::from_str(&config_text(p.config[0].template, TEST_PORTS, "/ws"))
                    .expect("valid JSON");
            assert_eq!(config["gateway"]["port"], TEST_PORTS.daemon);
        }

        #[test]
        fn a_tui_scenario_hands_the_recorder_the_driver_and_the_clis_interactive_launch() {
            let p = hermetic::profile("opencode").expect("profile");
            let (scenario, row) = p
                .scenarios
                .iter()
                .find_map(|s| match s.surface {
                    Surface::Tui { row, .. } => Some((s, row)),
                    Surface::Headless => None,
                })
                .expect("a TUI scenario");
            let launch = Launch {
                program: PathBuf::from("/cli/node"),
                args: vec!["/cli/claude.js".into()],
                env: Vec::new(),
            };
            let plan = plan_in(&host("runs/x"), &BTreeMap::new(), &launch, p, scenario);
            let words: Vec<OsString> = strings(&plan.first_turn)
                .into_iter()
                .map(Into::into)
                .collect();
            assert_eq!(
                words[0], "/build/tui_drive",
                "the driver runs as the command"
            );
            let line = tui::CommandLine::parse(&words[1..]).expect("a driver command line");
            assert_eq!(line.scenario, scenario.name);
            assert_eq!(line.log, host("runs/x").join(TUI_LOG));
            assert_eq!(line.scene_log, host("runs/x").join(SCENE_LOG));
            assert_eq!(line.prompt, scenario.prompt());
            let program: Vec<OsString> = launch
                .argv()
                .into_iter()
                .chain(row.args().iter().map(|w| {
                    w.replace(
                        Placeholder::DaemonPort.as_str(),
                        &TEST_PORTS.daemon.to_string(),
                    )
                    .into()
                }))
                .collect();
            assert!(
                row.args()
                    .iter()
                    .any(|w| w.contains(Placeholder::DaemonPort.as_str())),
                "a row that spells no port proves no expansion"
            );
            assert_eq!(line.program, program);
        }

        #[cfg(unix)]
        #[test]
        fn a_workspace_reports_its_real_path_made_or_not() {
            let d = tempfile::tempdir().expect("tempdir");
            let real = d.path().join("real");
            std::fs::create_dir(&real).expect("real");
            std::os::unix::fs::symlink(&real, d.path().join("alias")).expect("alias");
            let real = std::fs::canonicalize(&real).expect("real");
            // A string, not a `PathBuf`: Claude Code matches the trust key's text,
            // and a `PathBuf` compare ignores a trailing separator.
            let want = |tail: &str| format!("{}{tail}", real.display());
            assert_eq!(
                reported_cwd(&d.path().join("alias/capture/proj")),
                want("/capture/proj")
            );
            assert_eq!(reported_cwd(&d.path().join("alias")), want(""));
        }

        #[test]
        fn a_windows_workspace_keys_claude_codes_trust_seed_as_it_looks_it_up() {
            let workspace = r"C:\ProgramData\pixtuoid-capture\proj";
            let seed = hermetic::profile("claude-code").expect("profile").config[0].template;
            let parsed: serde_json::Value =
                serde_json::from_str(&config_text(seed, TEST_PORTS, workspace))
                    .expect("valid JSON");
            assert!(
                parsed["projects"]["C:/ProgramData/pixtuoid-capture/proj"]["hasTrustDialogAccepted"]
                    == true,
                "{parsed}"
            );
        }

        #[test]
        fn a_windows_workspace_keys_codexs_trust_by_its_own_spelling() {
            let workspace = r"C:\ProgramData\pixtuoid-capture\proj";
            let config = hermetic::profile("codex").expect("profile").config[0].template;
            let parsed: toml::Table =
                toml::from_str(&config_text(config, TEST_PORTS, workspace)).expect("valid TOML");
            assert_eq!(
                parsed["projects"][workspace]["trust_level"].as_str(),
                Some("trusted"),
                "{parsed}"
            );
        }

        #[test]
        fn every_json_or_toml_config_parses_with_a_windows_workspace() {
            let workspace = r"C:\ProgramData\pixtuoid-capture\proj";
            for p in PROFILES {
                for c in p.config {
                    let text = config_text(c.template, TEST_PORTS, workspace);
                    let parsed = match Path::new(c.path).extension().and_then(OsStr::to_str) {
                        Some("json" | "jsonc") => serde_json::from_str::<serde_json::Value>(&text)
                            .map(drop)
                            .map_err(|e| e.to_string()),
                        Some("toml") => toml::from_str::<toml::Table>(&text)
                            .map(drop)
                            .map_err(|e| e.to_string()),
                        _ => continue,
                    };
                    assert!(parsed.is_ok(), "{}: {}: {parsed:?}", p.source, c.path);
                }
            }
        }

        #[test]
        fn a_sources_runs_are_judged_together_only_when_every_scenario_was() {
            let one = [PathBuf::from("/runs/x")];
            assert!(judges_source(&one, 1));
            assert!(!judges_source(&one, 2), "a sibling selected out or Blocked");
        }

        #[test]
        fn a_sandboxs_home_is_its_own_canonical_path() {
            let sandbox = Sandbox::new(
                SandboxDir::of_run(false, Path::new("/nowhere")).expect("own dir"),
                &PROFILES[0],
                Path::new("/nowhere/bin"),
                TEST_PORTS,
                Path::new("/nowhere/ws"),
            )
            .expect("sandbox");
            let home = PathBuf::from(sandbox.var_os("HOME").expect("a HOME"));
            assert_eq!(dunce::canonicalize(&home).expect("it exists"), home);
        }

        #[test]
        fn expanded_fills_each_placeholder_with_its_runs_value() {
            let spelled = [
                Placeholder::Port,
                Placeholder::DaemonPort,
                Placeholder::Key,
                Placeholder::Provider,
            ]
            .map(Placeholder::as_str)
            .join(" ");
            let want = [
                TEST_PORTS.model.to_string(),
                TEST_PORTS.daemon.to_string(),
                DUMMY_KEY.to_owned(),
                PROVIDER.to_owned(),
            ]
            .join(" ");
            assert_eq!(expanded(&spelled, TEST_PORTS), want);
        }

        #[cfg(debug_assertions)]
        #[test]
        #[should_panic(expected = "spells aimock")]
        fn expanded_refuses_a_template_that_spells_the_provider() {
            expanded(&format!("--provider-profile {PROVIDER}"), TEST_PORTS);
        }

        #[test]
        fn every_child_of_a_run_gets_the_profiles_env_and_config_expanded() {
            // What a shebang's `env -S VAR=value` sets.
            let launch = Launch {
                program: PathBuf::from("node"),
                args: Vec::new(),
                env: vec![("NODE_OPTIONS".into(), "--no-warnings".into())],
            };
            for p in PROFILES {
                let sandbox = Sandbox::new(
                    SandboxDir::of_run(false, Path::new("/nowhere")).expect("own dir"),
                    p,
                    Path::new("/nowhere/bin"),
                    TEST_PORTS,
                    Path::new("/nowhere/ws"),
                )
                .expect("sandbox");
                let cli_env = sandbox.cli_env(p, &launch);
                assert_eq!(
                    cli_env.len(),
                    p.env.len() + launch.env.len(),
                    "{}",
                    p.source
                );
                assert!(
                    cli_env.get("NODE_OPTIONS").map(String::as_str) == Some("--no-warnings"),
                    "{}: the launch's own env misses the CLI",
                    p.source
                );
                for (k, v) in p.env {
                    let want = expanded(v, TEST_PORTS);
                    assert_eq!(
                        sandbox.var_os(k),
                        Some(&OsString::from(&want)),
                        "{}: {k} misses `connect`'s children",
                        p.source
                    );
                    // `want` is `expanded`'s own answer, so only this sees a placeholder
                    // it leaves.
                    if let Err(e) = Resolved::try_from(want.as_str()) {
                        panic!("{}: {k}: {e}", p.source);
                    }
                    // The only path past the recorder's `CLAUDE_CODE_*` scrub.
                    assert!(
                        cli_env.get(*k) == Some(&want),
                        "{}: {k} misses the CLI's `cli_env`",
                        p.source
                    );
                }
                for c in p.config {
                    let file = sandbox.var(c.home).expect("a sandboxed home").join(c.path);
                    let text = std::fs::read_to_string(&file).expect("written");
                    if let Err(e) = Resolved::try_from(text) {
                        panic!("{}: {}: {e}", p.source, c.path);
                    }
                }
                for (var, _) in SANDBOX_HOMES {
                    let home = sandbox.var(var).expect("set");
                    assert!(home.starts_with(sandbox.dir.path()), "{var} escapes");
                }
                let path = sandbox.var_os("PATH").expect("PATH");
                assert_eq!(
                    std::env::split_paths(path).next(),
                    Some(PathBuf::from("/nowhere/bin")),
                    "{}: the CLI's own bin comes first",
                    p.source
                );
            }
        }

        #[test]
        fn an_install_points_every_home_its_cli_reads_into_the_install() {
            let dir = Path::new("/tier/cli/x-1.0.0");
            for p in PROFILES {
                let install = npm_install(p, dir, "x@1.0.0");
                let homes: Vec<(&std::ffi::OsStr, Option<&std::ffi::OsStr>)> =
                    install.get_envs().collect();
                for var in p.home_vars() {
                    let at = homes
                        .iter()
                        .find(|(k, _)| *k == var)
                        .and_then(|(_, v)| *v)
                        .unwrap_or_else(|| panic!("{}: {var} is the operator's", p.source));
                    assert!(Path::new(at).starts_with(dir), "{}: {var}", p.source);
                }
            }
        }

        #[test]
        fn npm_and_aimock_keep_npm_config_and_lose_provider_keys() {
            temp_env::with_vars(
                [
                    ("ANTHROPIC_API_KEY", Some("sk-host")),
                    ("npm_config_cache", Some("/npm-cache")),
                ],
                || {
                    // A real child: `get_envs` shows no variable the child would inherit.
                    let runs = |argv: &[&str]| {
                        tool(argv[0])
                            .args(&argv[1..])
                            .status()
                            .expect("the shell runs")
                            .success()
                    };
                    #[cfg(unix)]
                    assert!(runs(&[
                        "sh",
                        "-c",
                        r#"test -z "$ANTHROPIC_API_KEY" && test "$npm_config_cache" = /npm-cache"#,
                    ]));
                    #[cfg(windows)]
                    {
                        let key = [
                            "cmd",
                            "/c",
                            "if",
                            "defined",
                            "ANTHROPIC_API_KEY",
                            "exit",
                            "1",
                        ];
                        assert!(runs(&key), "a provider key reached the child");
                        let npm = [
                            "cmd",
                            "/c",
                            "if",
                            "not",
                            "defined",
                            "npm_config_cache",
                            "exit",
                            "1",
                        ];
                        assert!(runs(&npm), "npm's config missed the child");
                    }
                },
            );
        }

        #[test]
        fn a_variable_is_kept_as_its_platform_spells_names() {
            let list = ["PATH", "SystemRoot"];
            assert!(listed(true, &list, "Path"), "Windows ignores case");
            assert!(listed(true, &list, "SYSTEMROOT"));
            assert!(!listed(false, &list, "Path"), "Unix does not");
            assert!(listed(false, &list, "PATH"));
            assert!(!listed(true, &list, "PATHEXT"));
        }

        #[test]
        fn a_shebang_reads_as_cmd_shim_reads_it() {
            let sb = |l: &str| {
                Shebang::parse(l)
                    .expect("the expression")
                    .expect("a shebang")
            };
            assert_eq!(
                sb("#!/usr/bin/env node"),
                Shebang {
                    program: "node".into(),
                    args: vec![],
                    env: vec![]
                }
            );
            assert_eq!(
                sb("#!/usr/bin/env node --no-warnings --stack-size=8"),
                Shebang {
                    program: "node".into(),
                    args: vec!["--no-warnings".into(), "--stack-size=8".into()],
                    env: vec![]
                }
            );
            assert_eq!(
                sb("#!/usr/bin/env -S NODE_OPTIONS=--x DEBUG=1 node --flag"),
                Shebang {
                    program: "node".into(),
                    args: vec!["--flag".into()],
                    env: vec![
                        ("NODE_OPTIONS".into(), "--x".into()),
                        ("DEBUG".into(), "1".into())
                    ]
                }
            );
            assert_eq!(sb("#!/bin/sh").program, "/bin/sh");
            assert_eq!(
                Shebang::parse("MZ\u{90}\0").expect("the expression"),
                None,
                "a PE has none"
            );
        }

        /// A package as npm lays it out, its `bin` entry holding `head`.
        fn package(d: &Path, bin: serde_json::Value, entry: &str, head: &[u8]) -> PathBuf {
            let pkg = d.join("node_modules/pkg");
            std::fs::create_dir_all(pkg.join("bin")).expect("mkdir");
            std::fs::write(
                pkg.join("package.json"),
                serde_json::json!({ "bin": bin }).to_string(),
            )
            .expect("manifest");
            std::fs::write(pkg.join(entry), head).expect("entry");
            pkg
        }

        #[test]
        fn a_windows_launch_runs_what_npm_s_shim_runs() {
            let d = tempfile::tempdir().expect("tempdir");
            let bin = d.path().join("node_modules/.bin");
            std::fs::create_dir_all(&bin).expect("mkdir");
            let node = package(
                d.path(),
                serde_json::json!({ "cli": "bin/cli.js" }),
                "bin/cli.js",
                b"\n#!/usr/bin/env node --no-warnings\nimport './main.js';\n",
            );
            let l = Launch::from_bin_field(&node, &bin, "cli").expect("launch");
            assert_eq!(l.program, PathBuf::from("node"), "node on PATH");
            assert_eq!(
                l.args,
                [
                    "--no-warnings".to_string(),
                    node.join("bin/cli.js").to_string_lossy().into_owned()
                ]
            );
            std::fs::write(bin.join("node.exe"), "").expect("a node beside the shim");
            let l = Launch::from_bin_field(&node, &bin, "cli").expect("launch");
            assert_eq!(
                l.program,
                bin.join("node.exe"),
                "the shim prefers its sibling"
            );
            let pe = package(
                d.path(),
                serde_json::json!("bin/cli.exe"),
                "bin/cli.exe",
                b"MZ\x90\x00",
            );
            let l = Launch::from_bin_field(&pe, &bin, "cli").expect("launch");
            assert_eq!(
                l,
                Launch {
                    program: pe.join("bin/cli.exe"),
                    args: vec![],
                    env: vec![]
                },
                "a PE runs itself"
            );
            assert!(
                Launch::from_bin_field(&pe, &bin, "other").is_ok(),
                "a string bin is every name's"
            );
        }

        /// A bare name would leave aimock, whose link no run's PATH holds, unfound.
        #[cfg(unix)]
        #[test]
        fn a_unix_launch_is_the_link_npm_made() {
            let l =
                Launch::of(Path::new("/m/pkg"), Path::new("/m/.bin"), "llmock").expect("launch");
            assert_eq!(l.program, PathBuf::from("/m/.bin/llmock"));
            assert!(l.args.is_empty() && l.env.is_empty());
        }

        #[test]
        fn a_script_expands_inside_its_strings_whatever_the_path_holds() {
            let mut script = serde_json::json!({
                "fixtures": [{ "response": { "toolCalls": [{
                    "name": "{shell_tool}",
                    "arguments": { "file_path": "{workspace}/NOTE.txt" }
                }]}}]
            });
            let values = [
                (
                    "{workspace}",
                    r"C:\ProgramData\pixtuoid-capture\proj".to_string(),
                ),
                ("{shell_tool}", "pwsh".to_string()),
            ];
            expand_strings(&mut script, &values);
            let text = serde_json::to_string(&script).expect("serializes");
            let back: serde_json::Value = serde_json::from_str(&text).expect("still JSON");
            let call = &back["fixtures"][0]["response"]["toolCalls"][0];
            assert_eq!(call["name"], "pwsh");
            assert_eq!(
                call["arguments"]["file_path"],
                r"C:\ProgramData\pixtuoid-capture\proj/NOTE.txt"
            );
        }

        #[test]
        fn a_lifecycle_goes_on_only_from_a_judged_scenario() {
            let on = |findings: Vec<(Label, String)>| {
                lifecycle_goes_on(&Verdict::new(findings), ()).is_some()
            };
            assert!(!on(vec![(Label::Blocked, "login wall".into())]));
            assert!(!on(vec![
                (Label::Blocked, "exit 1".into()),
                (Label::Script, "unmatched".into()),
            ]));
            for label in [Label::Pass, Label::Stale, Label::Script, Label::Fail] {
                assert!(on(vec![(label, "judged".into())]), "{label:?}");
            }
            assert!(on(Vec::new()));
        }

        #[test]
        fn only_a_run_that_did_not_pass_keeps_its_drivers_logs() {
            let kept = |findings: Vec<(Label, String)>| {
                let dir = tempfile::tempdir().expect("run dir");
                let log = dir.path().join(DRIVER_COPY).join("daemon.log");
                std::fs::create_dir_all(log.parent().expect("parent")).expect("mkdir");
                std::fs::write(&log, "the gateway's log").expect("log");
                remove_passed_driver_logs(dir.path(), &Verdict::new(findings));
                log.is_file()
            };
            assert!(!kept(Vec::new()), "a Pass");
            assert!(
                !kept(vec![(Label::New, "a decoder arm to review".into())]),
                "a New finding passes"
            );
            for label in [Label::Stale, Label::Blocked, Label::Script, Label::Fail] {
                assert!(kept(vec![(label, "not passed".into())]), "{label:?}");
            }
        }

        #[test]
        fn a_replay_runs_in_a_workspace_of_its_own_and_a_recording_in_the_canonical_one() {
            let (first, a) = run_workspace(false).expect("a replay's workspace");
            let (second, b) = run_workspace(false).expect("another's");
            assert_ne!(a, b, "two replays at once would share their files");
            for ws in [&a, &b] {
                assert!(ws.starts_with(capture_root().expect("the root")), "{ws:?}");
                assert!(
                    pixtuoid_core::harness::capture_base(ws).is_some(),
                    "the recorder clears only a capture base: {ws:?}"
                );
            }
            let root = second
                .as_ref()
                .expect("a replay owns its root")
                .path()
                .to_path_buf();
            assert!(root.is_dir());
            drop(second);
            assert!(!root.exists(), "a replay's root goes with it");
            drop(first);
            let (none, canonical) = run_workspace(true).expect("a recording's workspace");
            assert!(none.is_none());
            assert_eq!(canonical, capture_workspace().expect("the canonical one"));
        }

        /// In this order, a replay wrongly on the fixed lock fails the first
        /// `assert_ne` before a second one would wait on it forever.
        #[test]
        fn a_replay_sandboxes_in_a_dir_of_its_own_and_a_recording_in_the_fixed_one() {
            let root = tempfile::tempdir().expect("a capture root");
            let fixed = capture_sandbox(root.path()).expect("the fixed one");
            let recording = SandboxDir::of_run(true, root.path()).expect("a recording's sandbox");
            assert_eq!(recording.path(), fixed);
            // Resolved on both sides: `capture_sandbox` resolves its root on
            // Unix, and a tempdir's path need not be resolved.
            let resolved = |p: &Path| dunce::canonicalize(p).expect("it exists");
            assert!(
                resolved(recording.path()).starts_with(resolved(root.path())),
                "a recording's sandbox sits under the root it was given, never the real one"
            );
            drop(recording);
            let first = SandboxDir::of_run(false, root.path()).expect("a replay's sandbox");
            assert_ne!(first.path(), fixed, "a replay never waits on a recording");
            let second = SandboxDir::of_run(false, root.path()).expect("another's");
            assert_ne!(
                first.path(),
                second.path(),
                "two replays at once would share their homes"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let own = first.path().to_path_buf();
                let snapshot = own.join("snapshot");
                std::fs::create_dir(&snapshot).expect("a snapshot");
                std::fs::write(snapshot.join("plugin.json"), "{}").expect("its file");
                std::fs::set_permissions(&snapshot, std::fs::Permissions::from_mode(0o500))
                    .expect("read-only");
                drop(first);
                assert!(
                    !own.exists(),
                    "a replay's sandbox goes with it, a CLI's read-only tree and all"
                );
            }
        }

        #[test]
        fn the_lifecycle_runs_where_selected_and_never_records() {
            let codex = hermetic::profile("codex").expect("profiled");
            let record = parse(&args(&["--record", "codex"])).expect("parse");
            assert!(lifecycle_turn(&record, codex, false).is_none());
            let all = parse(&args(&[])).expect("parse");
            assert!(lifecycle_turn(&all, codex, false).is_some());
            let other = parse(&args(&["codex", "tool-run"])).expect("parse");
            assert!(
                lifecycle_turn(&other, codex, false).is_none(),
                "not selected"
            );
        }

        #[test]
        fn a_selection_naming_nothing_runnable_is_refused() {
            let check = |v: &[&str]| parse(&args(v)).expect("parse").check(cfg!(windows));
            assert!(check(&["codex"]).is_ok());
            assert!(check(&["codex", "tool-run"]).is_ok());
            assert!(check(&["codex", "no-such-scenario"]).is_err());
            assert!(check(&["no-such-source"]).is_err());
            let on = |windows| {
                parse(&args(&["grok", "permission"]))
                    .expect("parse")
                    .check(windows)
            };
            assert!(on(false).is_ok());
            let refused = on(true).expect_err("grok's TUI under ConPTY");
            assert!(refused.contains("ConPTY"), "{refused}");
            assert!(check(&["openclaw", "no-such-scenario"]).is_err());
            let turn = |windows| {
                parse(&args(&["openclaw", "tool-run"]))
                    .expect("parse")
                    .check(windows)
            };
            assert!(turn(false).is_ok());
            assert!(turn(true).is_ok(), "a daemon runs on Windows");
            assert!(
                check(&["codex", LIVE]).is_err(),
                "a scenario profile's live run"
            );
            assert!(check(&["codex", LIFECYCLE]).is_ok());
            let lifecycle = |windows| {
                parse(&args(&["openclaw", LIFECYCLE]))
                    .expect("parse")
                    .check(windows)
            };
            assert!(lifecycle(false).is_ok());
            assert!(
                lifecycle(true).is_ok(),
                "a daemon's lifecycle runs on Windows"
            );
            let source = parse(&args(&["openclaw"])).expect("parse");
            assert!(
                source.check(true).is_ok(),
                "a daemon profile runs on Windows"
            );
            let live = |windows| {
                parse(&args(&["openclaw", LIVE]))
                    .expect("parse")
                    .check(windows)
            };
            assert!(live(false).is_ok());
            let refused = live(true).expect_err("a Unix-socket tier on Windows");
            assert!(refused.contains("Unix socket"), "{refused}");
        }

        #[cfg(not(unix))]
        #[test]
        fn record_is_refused_off_unix() {
            let check = |v: &[&str]| parse(&args(v)).expect("parse").check(cfg!(windows));
            let refused = check(&["--record", "dsh"]).expect_err("the corpus pins Unix paths");
            assert!(refused.contains("Unix"), "{refused}");
        }

        #[cfg(unix)]
        #[test]
        fn record_takes_whole_sources() {
            let a = parse(&args(&["--record", "--cli", "pinned", "dsh"])).expect("parse");
            assert!(a.record);
            assert_eq!(a.versions, Versions::Pinned);
            let check = |v: &[&str]| parse(&args(v)).expect("parse").check(cfg!(windows));
            assert!(check(&["--record"]).is_ok());
            assert!(check(&["--record", "dsh"]).is_ok());
            assert!(check(&["--cli", "latest", "--record", "dsh"]).is_ok());
            assert!(
                check(&["--cli", "latest", "--record"]).is_err(),
                "a later source's refusal would strand an earlier one's repin"
            );
            assert!(
                check(&["--record", "dsh", "tool-run"]).is_err(),
                "the census needs all"
            );
            assert!(!parse(&args(&["dsh"])).expect("parse").record);
        }

        fn ok_and_failed() -> (ExitStatus, ExitStatus) {
            #[cfg(unix)]
            use std::os::unix::process::ExitStatusExt;
            #[cfg(windows)]
            use std::os::windows::process::ExitStatusExt;
            // A Unix raw status is a `wait` status, exit code in its high byte
            // (libc's `WEXITSTATUS`:
            // https://github.com/rust-lang/libc/blob/0.2.191/src/unix/linux_like/mod.rs#L1857-L1858,
            // https://github.com/rust-lang/libc/blob/0.2.191/src/unix/bsd/mod.rs#L568-L569); a
            // Windows one is the exit code itself.
            let exit_1 = if cfg!(unix) { 1 << 8 } else { 1 };
            (ExitStatus::from_raw(0), ExitStatus::from_raw(exit_1))
        }

        const BODY: &str = "whole";

        /// An HTTP response promising [`BODY`] and sending `sent` of it.
        fn response(status: &str, sent: &str) -> String {
            let len = BODY.len();
            format!("HTTP/1.1 {status}\r\nContent-Length: {len}\r\n\r\n{sent}")
        }

        /// A server's URL, and word of each request as it comes: the first gets
        /// `first`, its connection then `held` open or closed, and the second
        /// all of [`BODY`].
        fn serve(first: String, held: bool) -> (String, std::sync::mpsc::Receiver<()>) {
            let server = TcpListener::bind("127.0.0.1:0").expect("bind");
            let url = format!("http://{}/", server.local_addr().expect("bound"));
            let (asked, requests) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut open = Vec::new();
                for reply in [first, response("200 OK", BODY)] {
                    let (mut client, _) = server.accept().expect("a request");
                    assert_ne!(client.read(&mut [0; 1024]).expect("its head"), 0);
                    // Before the reply: curl can exit once it has it, and a test
                    // counts the requests then.
                    asked.send(()).expect("the test holds the receiver");
                    client.write_all(reply.as_bytes()).expect("reply");
                    if held {
                        open.push(client);
                    }
                }
            });
            (url, requests)
        }

        /// [`curl_command`] for `url`'s body, written to `answer` in `dir`, with
        /// no proxy and no config of the developer's.
        fn curl_alone(url: &str, dir: &Path) -> Command {
            std::fs::write(dir.join(".curlrc"), "").expect("no config");
            let to = dir.join("answer");
            let mut c = curl_command(url, Curl::Body, &to, Duration::from_secs(1));
            c.env_remove("no_proxy")
                .env("NO_PROXY", "*")
                .env("CURL_HOME", dir);
            c
        }

        #[test]
        fn a_transfer_that_stalls_or_drops_is_retried() {
            for held in [true, false] {
                let (url, _requests) = serve(response("200 OK", ""), held);
                let dir = tempfile::tempdir().expect("tempdir");
                let out = curl_alone(&url, dir.path()).output().expect("curl runs");
                assert!(out.status.success(), "held: {held}");
                let got = std::fs::read_to_string(dir.path().join("answer")).expect("the body");
                assert_eq!(got, BODY, "held: {held}");
            }
        }

        #[test]
        fn a_file_that_is_not_there_is_asked_for_once() {
            let (url, requests) = serve(response("404 Not Found", BODY), false);
            let dir = tempfile::tempdir().expect("tempdir");
            let out = curl_alone(&url, dir.path()).output().expect("curl runs");
            let why =
                curl_answer(&url, out.status, &out.stdout, &out.stderr).expect_err("an HTTP error");
            assert!(why.to_string().contains("HTTP 404"), "{why}");
            assert_eq!(requests.try_iter().count(), 1);
        }

        #[test]
        fn a_recorder_logs_last_line_survives_bytes_that_are_not_utf8() {
            assert_eq!(last_line(b"\xff\nwhy it failed\n\n"), "why it failed");
            assert_eq!(last_line(b""), "");
        }

        #[test]
        fn a_curl_answer_is_held_to_its_http_status_as_well_as_its_exit() {
            let (ok, failed) = ok_and_failed();
            let url = "https://example.invalid/x";
            let answer = |status, stdout: &str| curl_answer(url, status, stdout.as_bytes(), b"");
            assert!(answer(ok, "200").is_ok(), "a success");
            assert!(answer(ok, "302").is_ok(), "a redirect, unfollowed");
            let why = answer(ok, "404").expect_err("an HTTP error");
            assert!(why.to_string().contains("404"), "{why}");
            assert!(answer(failed, "404").is_err(), "curl's own failure");
            assert!(
                answer(failed, "200").is_err(),
                "curl's own failure, a success written out"
            );
            let last_success = (HTTP_ERROR - 1).to_string();
            assert!(answer(ok, &last_success).is_ok(), "{last_success}");
            let first_error = HTTP_ERROR.to_string();
            assert!(answer(ok, &first_error).is_err(), "{first_error}");
            assert!(answer(ok, "").is_err(), "nothing written out");
            let why = answer(ok, "000").expect_err("no response");
            assert!(why.to_string().contains("no response code"), "{why}");
        }

        #[test]
        fn a_pin_installs_only_where_its_sums_file_lists_the_platforms_asset() {
            let Some(Profile {
                package:
                    jcode @ Package::GithubRelease {
                        repo, assets, sums, ..
                    },
                ..
            }) = hermetic::profile("jcode")
            else {
                panic!("jcode installs a GitHub release's asset");
            };
            let (linux_alone, every) = (
                sums_line("jcode-linux-x86_64.tar.gz"),
                assets
                    .iter()
                    .map(|(_, _, a)| sums_line(a))
                    .collect::<String>(),
            );
            let serves = |version: Version, text: String| {
                move |url: &str| {
                    assert_eq!(url, release_file(repo, &version, sums));
                    Ok(text.clone().into_bytes())
                }
            };
            let v112 = Version::new(1, 1, 2);
            let why = installs_everywhere(*jcode, Some(&v112), serves(v112.clone(), linux_alone))
                .expect_err("v1.1.2 lists a Linux asset alone");
            assert!(
                why.to_string().contains(
                    "jcode-macos-aarch64.tar.gz, jcode-macos-x86_64.tar.gz, \
                     jcode-linux-aarch64.tar.gz, jcode-windows-aarch64.exe, \
                     jcode-windows-x86_64.exe"
                ),
                "{why}"
            );
            let v103 = Version::new(1, 0, 3);
            assert!(
                installs_everywhere(*jcode, Some(&v103), serves(v103.clone(), every)).is_ok(),
                "v1.0.3 lists every platform's"
            );
            let unread = |_: &str| Err(std::io::Error::other("fetched"));
            for (why, package, repin) in [
                ("a pin that stays", *jcode, None),
                ("an npm package", Package::Npm("jcode"), Some(&v112)),
            ] {
                assert!(
                    installs_everywhere(package, repin, unread).is_ok(),
                    "{why}, its sums file unread"
                );
            }
        }

        #[test]
        fn a_pointer_pin_installs_only_where_every_platform_serves_its_sums_line() {
            let Some(Profile {
                package: grok @ Package::VersionPointer { base, .. },
                ..
            }) = hermetic::profile("grok")
            else {
                panic!("grok installs the unified feed's binary");
            };
            let serves = |windows: bool| {
                move |url: &str| {
                    let object = url
                        .strip_prefix(&format!("{base}/"))
                        .and_then(|u| u.strip_suffix(".sha256"))
                        .expect("a pin reads each object's sums file alone");
                    if object.contains("windows") && !windows {
                        return Err(std::io::Error::other("HTTP 404"));
                    }
                    Ok(sums_line(object).into_bytes())
                }
            };
            let v2021 = Version::new(2, 0, 21);
            let why = installs_everywhere(*grok, Some(&v2021), serves(false))
                .expect_err("no Windows build is published yet");
            assert!(
                why.to_string().contains(
                    "agent-host-2.0.21-windows-x86_64.exe, agent-host-2.0.21-windows-aarch64.exe"
                ),
                "{why}"
            );
            assert!(
                installs_everywhere(*grok, Some(&v2021), serves(true)).is_ok(),
                "every platform's is published"
            );
            let elsewhere = |_: &str| Ok(sums_line("another-object").into_bytes());
            assert!(
                installs_everywhere(*grok, Some(&v2021), elsewhere).is_err(),
                "a sums file vouches for its own object alone"
            );
        }

        #[test]
        fn npm_answers_a_release_or_says_why_not() {
            let (ok, failed) = ok_and_failed();
            let spec = "@openai/codex@latest";
            assert_eq!(
                npm_release(spec, ok, b"0.162.1\n", b""),
                Ok(Version::new(0, 162, 1))
            );
            for bad in [&b"0.162.1\""[..], b"latest", b"", b"  \n"] {
                assert!(npm_release(spec, ok, bad, b"").is_err(), "{bad:?}");
            }
            assert!(
                npm_release(spec, ok, b"\n", b"").is_err_and(|why| why.contains("no version")),
                "an absent `latest` exits 0 with nothing on stdout"
            );
            let stderr = b"npm warn config ignoring a setting\nnpm error code E404\n\
                           npm error 404 Not Found - GET https://registry.npmjs.org/nope - Not found\n\
                           npm error A complete log of this run can be found in: /Users/op/x.log\n";
            let why = npm_release(spec, failed, b"", stderr).expect_err("npm failed");
            assert!(why.contains("E404") && why.contains("Not Found"), "{why}");
            assert!(!why.contains("warn"), "npm's errors alone: {why}");
            assert!(
                !why.contains("/Users/op"),
                "the code and summary alone: {why}"
            );
            assert!(
                npm_release(spec, failed, b"", b"\x1b[31mERR!\x1b[0m\n")
                    .is_err_and(|why| why.contains(&format!("exited {failed}"))),
                "no npm error line still says why"
            );
        }

        #[test]
        fn a_get_is_no_model_request_and_a_websocket_request_is_one() {
            let journal = serde_json::json!([
                {"method": "GET", "path": "/api/v1/models", "response": {"status": 200, "fixture": null}},
                {"method": "POST", "path": "/v1/chat/completions", "response": {"status": 200, "fixture": {"match": {}}}},
                {"method": "POST", "path": "/v1/chat/completions", "response": {"status": 404, "fixture": null}},
                {"method": "WS", "path": "/v1/responses", "response": {"status": 404, "fixture": null}},
            ]);
            assert_eq!(model_requests(journal.as_array().expect("entries")), (3, 2));
        }

        #[test]
        fn a_payload_matches_only_its_own_sha512() {
            // FIPS 180-2's one-block example.
            let abc = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                       2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";
            assert!(matches_sha512(b"abc", abc));
            assert!(!matches_sha512(b"abd", abc));
        }

        #[test]
        fn a_lock_pinning_the_version_records_again_without_the_updater() {
            let build = Build {
                version: "1.4.2".into(),
                url: "https://example.invalid/agy.tar.gz".into(),
                sha512: "00".into(),
            };
            let lock = ManifestLock {
                version: "1.4.2".into(),
                platforms: [("darwin_arm64".to_string(), build)].into(),
            };
            let platforms: &[(&str, &str, &'static str)] = &[("macos", "aarch64", "darwin_arm64")];
            let again = lock_of(
                Some(lock),
                "https://example.invalid/{platform}.json",
                platforms,
                &Version::new(1, 4, 2),
            )
            .expect("the committed lock");
            assert_eq!(again.version, "1.4.2");
        }

        #[test]
        fn a_lock_pinning_the_version_installs_without_the_updater() {
            let build = Build {
                version: "1.4.2".into(),
                url: "https://example.invalid/agy.tar.gz".into(),
                sha512: "00".into(),
            };
            let lock = ManifestLock {
                version: "1.4.2".into(),
                platforms: [("darwin_arm64".to_string(), build.clone())].into(),
            };
            let got = build_of(
                Some(&lock),
                "https://example.invalid/{platform}.json",
                "darwin_arm64",
                &Version::new(1, 4, 2),
            )
            .expect("the lock's build");
            assert_eq!(got, build);
        }

        #[test]
        fn a_result_counts_only_where_aimock_read_a_tool_message() {
            let journal = serde_json::json!([
                {"method": "POST", "body": {"messages": [{"role": "user"}]}},
                {"method": "POST", "body": {"messages": [{"role": "assistant"}, {"role": "assistant"}]}},
                {"method": "POST", "body": {"messages": [{"role": "assistant"}, {"role": "tool"}]}},
            ]);
            assert_eq!(results_seen(journal.as_array().expect("entries")), 1);
        }

        #[test]
        fn the_latest_release_is_the_tag_its_redirect_names() {
            let headers = "HTTP/2 302\r\ndate: x\r\n\
                           Location: https://github.com/o/r/releases/tag/v18.12.1\r\n\r\n";
            assert_eq!(latest_tag(headers), Some(Version::new(18, 12, 1)));
            let retried = "HTTP/2 503\r\n\
                           location: https://github.com/o/r/releases/tag/v1.0.0\r\n\r\n\
                           HTTP/2 302\r\n\
                           location: https://github.com/o/r/releases/tag/v18.12.1\r\n\r\n";
            assert_eq!(
                latest_tag(retried),
                Some(Version::new(18, 12, 1)),
                "the last attempt's"
            );
            for bad in [
                "HTTP/2 200\r\n\r\n",
                "location: https://github.com/o/r/releases\r\n",
                "location: https://github.com/o/r/releases/tag/nightly\r\n",
            ] {
                assert_eq!(latest_tag(bad), None, "{bad:?}");
            }
        }

        #[test]
        fn a_release_tag_is_a_v_and_a_version() {
            assert_eq!(release_tag("v1.0.3"), Some(Version::new(1, 0, 3)));
            assert_eq!(
                release_tag("v1.1.4-rc.1"),
                Version::parse("1.1.4-rc.1").ok()
            );
            for bad in ["1.0.3", "readme-assets", "nightly", "v", "v1.0"] {
                assert_eq!(release_tag(bad), None, "{bad:?}");
            }
        }

        const MACOS: &str = "jcode-macos-aarch64.tar.gz";
        const LINUX: &str = "jcode-linux-x86_64.tar.gz";
        /// A listed release: its tag, whether a draft, whether a prerelease,
        /// and its assets.
        type Row = (&'static str, bool, bool, &'static [&'static str]);
        /// Shaped like jcode's listing around v1.1.2, whose marked v1.1.2
        /// carries a Linux asset alone: one row per filter, and v1.0.1 listed
        /// above v1.0.3 so the two fallbacks part.
        const ROWS: &[Row] = &[
            ("v1.2.0", true, false, &[MACOS, LINUX]),
            ("v1.1.4-rc.1", false, false, &[MACOS, LINUX]),
            ("v1.1.5+linux", false, false, &[MACOS, LINUX]),
            ("v1.1.3", false, true, &[MACOS, LINUX]),
            ("v1.1.2", false, false, &[LINUX]),
            ("v1.1.1", false, false, &[LINUX]),
            ("readme-assets", false, false, &[MACOS]),
            ("v1.0.1", false, false, &[MACOS, LINUX]),
            ("v1.0.3", false, false, &[MACOS, LINUX]),
        ];
        /// How many of [`ROWS`] lead it with no stable release.
        const NO_STABLE: usize = 4;
        /// How many lead it with no stable release carrying [`MACOS`].
        const NONE_CARRYING: usize = 7;
        const LINUX_ONLY: Row = ("v1.1.1", false, false, &[LINUX]);
        const SELFDEV: Row = ("selfdev-linux-a43cd3e1c", false, true, &[LINUX]);

        fn page(rows: &[Row]) -> Result<Vec<ListedRelease>, String> {
            Ok(rows
                .iter()
                .map(|(tag, draft, prerelease, _)| ListedRelease {
                    tag_name: (*tag).to_owned(),
                    draft: *draft,
                    prerelease: *prerelease,
                })
                .collect())
        }

        fn full(row: Row) -> Result<Vec<ListedRelease>, String> {
            page(&vec![row; RELEASES_PER_PAGE])
        }

        fn after(
            pages: usize,
            filler: impl Fn() -> Result<Vec<ListedRelease>, String>,
        ) -> Vec<Result<Vec<ListedRelease>, String>> {
            std::iter::repeat_with(filler)
                .take(pages)
                .chain([page(ROWS)])
                .collect()
        }

        fn carries_macos(v: &Version) -> bool {
            ROWS.iter().any(|(tag, _, _, assets)| {
                tag.strip_prefix('v') == Some(v.to_string().as_str()) && assets.contains(&MACOS)
            })
        }

        #[test]
        fn the_newest_fallback_takes_each_pages_newest_stable_release_carrying_the_asset() {
            let asked = std::cell::RefCell::new(Vec::new());
            let carries = |v: &Version| {
                asked.borrow_mut().push(v.clone());
                carries_macos(v)
            };
            let (marked, newest) = (Version::new(1, 1, 2), Version::new(1, 0, 3));
            let resolve = |pages: Vec<Result<Vec<ListedRelease>, String>>| {
                carrying_release(Fallback::Newest, &marked, pages, carries)
            };
            assert_eq!(resolve(vec![page(ROWS)]), Ok(newest.clone()));
            assert_eq!(
                asked.take(),
                [marked.clone(), Version::new(1, 1, 1), newest.clone()],
                "the marked release once, then the others newest first"
            );
            assert_eq!(
                resolve(vec![
                    page(&ROWS[..NONE_CARRYING]),
                    page(&ROWS[NONE_CARRYING..])
                ]),
                Ok(newest.clone()),
                "a page with none reads on"
            );
            assert_eq!(
                resolve(vec![page(&ROWS[..NO_STABLE]), page(ROWS)]),
                Ok(marked.clone()),
                "a page with no stable release ends the listing"
            );
            assert_eq!(
                resolve(vec![full(SELFDEV), page(ROWS)]),
                Ok(marked.clone()),
                "a full page of prereleases ends it too"
            );
            let filler = || page(&ROWS[..NONE_CARRYING]);
            assert_eq!(
                resolve(after(RELEASE_PAGES - 1, filler)),
                Ok(newest),
                "the last page read"
            );
            assert_eq!(
                resolve(after(RELEASE_PAGES, filler)),
                Ok(marked.clone()),
                "a page past the last one read"
            );
            assert_eq!(
                resolve(vec![Err("listed".to_owned())]),
                Err("listed".to_owned()),
                "a listing error once the marked release lacks it"
            );
            let carried = Version::new(1, 0, 1);
            assert_eq!(
                carrying_release(
                    Fallback::Newest,
                    &carried,
                    [Err("listed".to_owned())],
                    carries
                ),
                Ok(carried),
                "a marked release that carries it, the listing unread"
            );
        }

        #[test]
        fn the_first_fallback_takes_the_first_stable_release_listed_carrying_the_artifact() {
            let asked = std::cell::RefCell::new(Vec::new());
            let carries = |v: &Version| {
                asked.borrow_mut().push(v.clone());
                carries_macos(v)
            };
            let (marked, first) = (Version::new(1, 1, 2), Version::new(1, 0, 1));
            let resolve = |pages: Vec<Result<Vec<ListedRelease>, String>>| {
                carrying_release(Fallback::First, &marked, pages, carries)
            };
            assert_eq!(resolve(vec![page(ROWS)]), Ok(first.clone()));
            assert_eq!(
                asked.take(),
                [marked.clone(), Version::new(1, 1, 1), first.clone()],
                "the marked release once, then the others in listing order"
            );
            assert_eq!(
                resolve(vec![full(SELFDEV), page(ROWS)]),
                Ok(first.clone()),
                "a full page of prereleases reads on"
            );
            assert_eq!(
                resolve(vec![page(&ROWS[..NONE_CARRYING]), page(ROWS)]),
                Ok(marked.clone()),
                "a page short of full ends the listing"
            );
            let filler = || full(LINUX_ONLY);
            assert_eq!(
                resolve(after(RELEASE_PAGES - 1, filler)),
                Ok(first),
                "the last page read"
            );
            assert_eq!(
                resolve(after(RELEASE_PAGES, filler)),
                Ok(marked.clone()),
                "a page past the last one read"
            );
            assert_eq!(
                resolve(vec![Err("listed".to_owned())]),
                Err("listed".to_owned()),
                "a listing error once the marked release lacks it"
            );
        }

        const SUMS: &str = "SHA256SUMS";

        /// A release whose [`SUMS`] body reads `sums`, when it can be read,
        /// and whose `asset` answers a probe when `answers` says so.
        fn files<'a>(
            sums: Option<&'a str>,
            asset: &'a str,
            answers: bool,
        ) -> impl Fn(&str, Curl) -> std::io::Result<Vec<u8>> + 'a {
            move |name, part| match (part, sums) {
                (Curl::Body, Some(text)) if name == SUMS => Ok(text.as_bytes().to_vec()),
                (Curl::Probe, _) if name == asset && answers => Ok(Vec::new()),
                _ => Err(std::io::Error::other("HTTP 404")),
            }
        }

        fn sums_line(name: &str) -> String {
            format!("{}  {name}\n", "0".repeat(64))
        }

        #[test]
        fn the_newest_fallback_takes_a_release_whose_sums_line_and_asset_both_answer() {
            let takes = |sums: Option<&str>, answers| {
                carries(Fallback::Newest, MACOS, SUMS, files(sums, MACOS, answers))
            };
            let (line, other) = (sums_line(MACOS), sums_line(LINUX));
            assert!(!takes(None, true), "sums unreadable");
            assert!(!takes(Some(&other), true), "sums without its line");
            assert!(!takes(Some(&line), false), "its line, the asset erring");
            assert!(takes(Some(&line), true), "both");
        }

        #[test]
        fn the_first_fallback_takes_a_release_whose_sums_file_names_the_artifact() {
            const WINDOWS: &str = "jcode-windows-x86_64.exe";
            let takes = |sums: Option<&str>| {
                carries(Fallback::First, WINDOWS, SUMS, files(sums, WINDOWS, false))
            };
            assert!(!takes(None), "sums unreadable");
            for extension in ["zip", "tar.gz", "exe"] {
                let line = sums_line(&format!("jcode-windows-x86_64.{extension}"));
                assert!(takes(Some(&line)), "{line:?}, the asset unasked");
            }
            for other in [
                "jcode-windows-x86_64.exe2",
                "jcode-windows-x86_64-baseline.exe",
                LINUX,
            ] {
                assert!(!takes(Some(&sums_line(other))), "{other}");
            }
        }

        // GNU tar reads an archive path's `C:` as a remote host.
        #[cfg(unix)]
        #[test]
        fn release_payload_installs_a_raw_binary_or_a_whole_tarball() {
            let dir = tempfile::tempdir().expect("sandbox");
            let payload = dir.path().join("payload");
            let program = dir.path().join("installed");
            std::fs::write(&payload, b"raw executable").unwrap();
            install_payload(&payload, None, &program).unwrap();
            assert_eq!(std::fs::read(&program).unwrap(), b"raw executable");

            let (member, beside) = ("cli-linux-x86_64", "cli-linux-x86_64.bin");
            std::fs::write(dir.path().join(member), b"archived launcher").unwrap();
            std::fs::write(dir.path().join(beside), b"what it execs").unwrap();
            let mut pack = tool(TAR);
            pack.arg("-czf")
                .arg(&payload)
                .arg("-C")
                .arg(dir.path())
                .args([member, beside]);
            succeed(pack).unwrap();
            std::fs::remove_file(dir.path().join(member)).unwrap();
            std::fs::remove_file(dir.path().join(beside)).unwrap();
            install_payload(&payload, Some(member), &program).unwrap();
            assert_eq!(std::fs::read(&program).unwrap(), b"archived launcher");
            assert_eq!(
                std::fs::read(dir.path().join(beside)).unwrap(),
                b"what it execs"
            );
            assert!(install_payload(&payload, Some("absent"), &program).is_err());
        }

        /// Each OS leg of the tier runs every profile on its own host.
        #[test]
        fn every_release_profile_names_this_hosts_binary() {
            for p in PROFILES {
                if let Package::GithubRelease { assets, .. }
                | Package::VersionPointer {
                    objects: assets, ..
                } = p.package
                {
                    let asset = asset_here(assets).expect(p.source);
                    assert_eq!(asset.ends_with(".exe"), cfg!(windows), "{asset}");
                }
            }
        }
    }
}
