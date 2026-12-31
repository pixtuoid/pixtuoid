//! Integration coverage for what only the REAL binary shows: the
//! `completions` / `man` packaging dispatch (the generation itself is unit-tested
//! in `cli.rs`) — that the SHELL arg reaches clap_complete and that stdout stays
//! the clean artifact channel homebrew-core captures — the fatal-error exit, the
//! clean exit when a printing command's reader leaves, the DLLs neither binary
//! may import, and the two binaries talking over a real endpoint. Two tests use
//! neither binary: they check this crate's license, which only its own tests get
//! as `CARGO_PKG_LICENSE`.

use clap::ValueEnum;
use pixtuoid_core::source::hook::{self, HookRouter};

mod common;

/// Spawn the built binary with its log env cleared and a scratch state dir: the
/// binary HONORS a non-empty `$RUST_LOG`, so a test asserting a clean channel
/// must clear it rather than assume an inherited dev/CI verbosity is unset, and
/// a crash in a test must log to a scratch state dir, not the developer's real
/// crash.log.
fn run(args: &[&str]) -> std::process::Output {
    let state = tempfile::TempDir::new().expect("tempdir");
    std::process::Command::new(env!("CARGO_BIN_EXE_pixtuoid"))
        .args(args)
        .env_remove("RUST_LOG")
        .env_remove("PIXTUOID_LOG")
        .env("XDG_STATE_HOME", state.path())
        .output()
        .expect("run pixtuoid")
}

/// Iterating `Shell::value_variants()` rather than a hardcoded subset means a
/// shell clap_complete adds later is covered automatically.
#[test]
fn completions_emit_a_clean_script_for_every_supported_shell() {
    let shells = clap_complete::Shell::value_variants();
    // Negative control: with 0 or 1 shell the per-shell loop AND the pairwise
    // distinctness tooth below would pass vacuously.
    assert!(
        shells.len() >= 2,
        "clap_complete exposes < 2 shells ({}) — the per-shell + distinctness coverage below is vacuous",
        shells.len()
    );

    let mut scripts = std::collections::HashSet::new();
    for shell in shells {
        let name = shell
            .to_possible_value()
            .expect("every Shell variant has a value name")
            .get_name()
            .to_owned();
        let out = run(&["completions", &name]);
        assert!(
            out.status.success(),
            "completions {name} exited non-zero: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stderr.is_empty(),
            "completions {name} wrote to stderr — the artifact channel must stay clean: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("pixtuoid"),
            "completions {name} script omits the binary name"
        );
        assert!(
            scripts.insert(out.stdout),
            "completions {name} produced a script identical to another shell's — the shell arg is ignored"
        );
    }
}

/// homebrew-core's formula writes this stdout as its man page
/// (<https://github.com/Homebrew/homebrew-core/blob/0ce7fa3412710debd67d6bb1a0a124b155af1e7c/Formula/p/pixtuoid.rb#L38>).
#[test]
fn man_emits_clean_roff_to_stdout() {
    let out = run(&["man"]);
    assert!(
        out.status.success(),
        "man exited non-zero: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "man wrote to stderr — the artifact channel must stay clean: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .any(|line| line.starts_with(".TH")),
        "man output is not roff (.TH header missing)"
    );
}

/// A theme name carrying an ESC and a bidi override: `run` and `floating`
/// refuse it with an error that quotes it.
const HOSTILE_THEME: &str = "x\u{1b}[31m\u{202e}";

/// `command` refused for `HOSTILE_THEME`, its config read from an empty
/// `config` dir, so the developer's own config.toml plays no part.
fn refused(command: &[&str], config: &std::path::Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_pixtuoid"));
    cmd.args(command)
        .args(["--theme", HOSTILE_THEME])
        .env_remove("RUST_LOG")
        .env_remove("PIXTUOID_LOG")
        .env("XDG_CONFIG_HOME", config)
        .env("XDG_STATE_HOME", config);
    cmd
}

#[test]
fn a_fatal_error_reaches_stderr_stripped_and_exits_1() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let out = refused(&["run", "--headless"], tmp.path())
        .output()
        .expect("run pixtuoid");
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("Error: "), "{stderr:?}");
    assert!(
        !stderr.contains('\u{1b}') && !stderr.contains('\u{202e}'),
        "{stderr:?}"
    );
}

/// A pipe whose reader is gone, not a closed fd: std swallows EBADF on
/// stdout/stderr, so only a write that fails reaches the panic this guards.
fn reader_gone() -> std::io::PipeWriter {
    let (reader, writer) = std::io::pipe().expect("pipe");
    drop(reader);
    writer
}

#[test]
fn a_fatal_error_into_a_broken_pipe_still_exits_1() {
    // A regression crashes, and the crash hook must not log into the real
    // state dir.
    let state = tempfile::TempDir::new().expect("tempdir");
    let status = refused(&["run", "--headless"], state.path())
        .stderr(reader_gone())
        .status()
        .expect("run pixtuoid");
    assert_eq!(status.code(), Some(1), "{status:?}");
}

/// A failed run's report waits on stderr only so long: with stderr into a
/// paused pipe, the run still exits 1, its report unwritten.
#[cfg(unix)]
#[test]
fn a_fatal_error_into_a_stalled_stderr_still_exits_1() {
    let state = tempfile::TempDir::new().expect("tempdir");
    let (_reader, stalled) = pixtuoid_core::harness::host::full_pipe().expect("a full pipe");
    let mut run = refused(&["run", "--headless"], state.path())
        .stderr(stalled)
        .spawn()
        .expect("run pixtuoid");
    let ended =
        pixtuoid_core::harness::wait_until("its exit", pixtuoid_core::harness::BOOT, || {
            Ok(run.try_wait()?.is_some())
        });
    if ended.is_err() {
        let _ = run.kill();
    }
    ended.expect("the report waited on a stalled stderr");
    assert_eq!(run.wait().expect("its status").code(), Some(1));
}

/// A detached `floating`'s stderr goes unread once its launcher lets go, so a
/// painter that logs to a file records its fatal error there too.
#[test]
fn a_file_logging_painters_fatal_error_reaches_its_log() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let log = tmp.path().join("pixtuoid.log");
    let status = refused(&["floating"], tmp.path())
        .env("PIXTUOID_LOG", &log)
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run pixtuoid");
    assert_eq!(status.code(), Some(1), "{status:?}");
    let logged = std::fs::read_to_string(&log).expect("the run's log");
    assert!(
        logged.contains(" ERROR ") && logged.contains("unknown theme"),
        "{logged:?}"
    );
}

/// A terminal the office can't paint is refused before it is touched, and the
/// refusal is a failure: `pixtuoid && …` must not go on, nor a terminal profile
/// close as on a clean exit, as if the office had run.
#[test]
fn a_refused_office_exits_1_with_its_reason() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    for (var, value, reason) in [
        ("NO_COLOR", "1", "$NO_COLOR is set"),
        ("TERM", "dumb", "$TERM=dumb"),
        // `output` pipes stdout.
        ("TERM", "xterm-256color", "stdout is not a terminal"),
    ] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_pixtuoid"))
            .arg("run")
            .env_remove("RUST_LOG")
            .env_remove("PIXTUOID_LOG")
            .env_remove("NO_COLOR")
            .env_remove("CLICOLOR_FORCE")
            .env_remove("FORCE_COLOR")
            .env("TERM", "xterm-256color")
            .env(var, value)
            .env("XDG_CONFIG_HOME", tmp.path())
            .env("XDG_STATE_HOME", tmp.path())
            .output()
            .expect("run pixtuoid");
        assert_eq!(out.status.code(), Some(1), "{var}={value}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.starts_with("Error: ") && stderr.contains(reason),
            "{stderr:?}"
        );
    }
}

/// Every platform: these read no home, so they need no env isolation, and
/// Windows reports a gone reader through its own error code.
#[test]
fn artifact_commands_exit_0_when_their_reader_leaves() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    for args in [&["man"][..], &["completions", "bash"]] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_pixtuoid"))
            .args(args)
            .env_remove("RUST_LOG")
            .env_remove("PIXTUOID_LOG")
            .env("XDG_STATE_HOME", tmp.path())
            .stdout(reader_gone())
            .output()
            .expect("run pixtuoid");
        assert!(
            out.status.success(),
            "{args:?}: {:?}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[cfg(unix)]
#[test]
fn home_reading_commands_exit_0_when_their_reader_leaves() {
    let home = tempfile::TempDir::new().expect("tempdir");
    // Claude Code counts as detected by its `~/.claude` dir alone, and only a
    // detected CLI reaches `setup --yes`'s apply-loop rows.
    std::fs::create_dir_all(home.path().join(".claude")).expect("seed ~/.claude");
    for args in [
        &["sources", "--json"][..],
        &["sources"],
        &["setup"],
        &["doctor"],
        &["connect", "claude-code", "--json"],
        &["disconnect", "claude-code"],
        &["sources", "set", "claude-code"],
        &["setup", "--yes"],
    ] {
        let out = common::isolated(args, home.path())
            .stdout(reader_gone())
            .output()
            .expect("run pixtuoid");
        assert!(
            out.status.success(),
            "{args:?}: {:?}\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[cfg(unix)]
#[test]
fn doctor_lists_every_config_warning_a_launch_prints() {
    let home = tempfile::TempDir::new().expect("tempdir");
    let config = home.path().join(".config/pixtuoid");
    std::fs::create_dir_all(&config).expect("config dir");
    std::fs::write(
        config.join("config.toml"),
        "theme = \"Dracula\"\nmax-desks = 0\nlook = \"clasic\"\nmotion = \"off\"\n\n\
         [[pets]]\nkind = \"rabbit\"\n",
    )
    .expect("config");
    let out = common::isolated(&["doctor"], home.path())
        .output()
        .expect("run pixtuoid");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let missing: Vec<&str> = [
        "unknown theme \"Dracula\"",
        "max-desks = 0 in config",
        "unknown look \"clasic\"",
        "unknown motion \"off\"",
        "unknown pet `kind` \"rabbit\"",
    ]
    .into_iter()
    .filter(|warning| !stdout.contains(*warning))
    .collect();
    assert!(missing.is_empty(), "{missing:?} not in:\n{stdout}");
}

/// The tracing sink's own report of a failed write is an `eprintln!` onto the
/// stream that failed; `PIXTUOID_LOG` naming a directory makes `sources` log a
/// warning on stderr.
#[cfg(unix)]
#[test]
fn a_tracing_warning_into_a_gone_stderr_exits_0() {
    let home = tempfile::TempDir::new().expect("tempdir");
    // The positive control: with stderr kept, the warning this test relies on
    // is there.
    let kept = common::isolated(&["sources"], home.path())
        .env("PIXTUOID_LOG", home.path())
        .output()
        .expect("run pixtuoid");
    let stderr = String::from_utf8_lossy(&kept.stderr);
    assert!(stderr.contains("log unreadable"), "{stderr}");

    let gone = reader_gone();
    let status = common::isolated(&["sources"], home.path())
        .env("PIXTUOID_LOG", home.path())
        .stdout(gone.try_clone().expect("clone pipe"))
        .stderr(gone)
        .status()
        .expect("run pixtuoid");
    assert_eq!(status.code(), Some(0), "{status:?}");
}

/// A log on stderr colors as `doctor`'s report on stdout does: not into a
/// pipe (`2>file`, `| grep`) unless `$CLICOLOR_FORCE` or its alias `$FORCE_COLOR`
/// forces it without `$NO_COLOR`, and never for `$TERM=dumb`.
#[cfg(unix)]
#[test]
fn a_log_on_stderr_colors_by_the_one_stream_rule() {
    let home = tempfile::TempDir::new().expect("tempdir");
    for (env, colored) in [
        (&[][..], false),
        (&[("CLICOLOR_FORCE", "1")][..], true),
        (&[("CLICOLOR_FORCE", "1"), ("TERM", "dumb")][..], false),
        (&[("CLICOLOR_FORCE", "1"), ("NO_COLOR", "1")][..], false),
        (&[("FORCE_COLOR", "0")][..], true),
        (&[("FORCE_COLOR", "1"), ("NO_COLOR", "1")][..], false),
        (&[("FORCE_COLOR", "1"), ("TERM", "dumb")][..], false),
    ] {
        let out = common::isolated(&["sources"], home.path())
            .env("PIXTUOID_LOG", home.path())
            .envs(env.iter().copied())
            .output()
            .expect("run pixtuoid");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("log unreadable"), "{env:?}: {stderr:?}");
        assert_eq!(stderr.contains('\u{1b}'), colored, "{env:?}: {stderr:?}");
    }
}

/// The binary holds what that crate embeds.
#[test]
fn this_crates_license_covers_pixtuoid_scenes() {
    let manifest = std::fs::read_to_string(
        pixtuoid_core::harness::repo_root().join("crates/pixtuoid-scene/Cargo.toml"),
    )
    .expect("pixtuoid-scene's manifest");
    let manifest: toml::Table = manifest.parse().expect("TOML");
    let scene = manifest["package"]["license"].as_str().expect("a license");
    let ours: Vec<&str> = env!("CARGO_PKG_LICENSE").split(" AND ").collect();
    for id in scene.split(" AND ") {
        assert!(
            ours.contains(&id),
            "crates/pixtuoid/Cargo.toml must list {id}, as crates/pixtuoid-scene/Cargo.toml does"
        );
    }
}

/// The formula builds this crate, and `all_of` is Homebrew's `AND`
/// (<https://docs.brew.sh/Formula-Cookbook>).
#[test]
fn the_homebrew_formula_states_this_crates_license() {
    let formula = std::fs::read_to_string(
        pixtuoid_core::harness::repo_root().join(".github/actions/packaging-build/pixtuoid.rb"),
    )
    .expect("the formula");
    let ids: Vec<String> = (env!("CARGO_PKG_LICENSE").split(" AND "))
        .map(|id| format!("{id:?}"))
        .collect();
    let license = format!("license all_of: [{}]", ids.join(", "));
    assert!(
        formula.lines().any(|line| line.trim() == license),
        "pixtuoid.rb must say `{license}`, as crates/pixtuoid/Cargo.toml does"
    );
}

/// Start Floating spawns the contract's `args`, reads an exit with `usage_exit`
/// as a binary too old for them, and shows a failed boot's stderr from its last
/// line starting with `error_prefix`. So this binary accepts the args, exits
/// `usage_exit` on an unknown flag, and starts its fatal report with the prefix.
#[test]
fn the_floating_launch_contract_holds() {
    let path = pixtuoid_core::harness::repo_root()
        .join("integrations/raycast/contract/floating-launch.json");
    let contract: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("the contract")).expect("json");
    let args: Vec<&str> = contract["args"]
        .as_array()
        .expect("args")
        .iter()
        .map(|a| a.as_str().expect("an arg"))
        .collect();
    let help = run(&[&args[..], &["--help"]].concat());
    assert!(help.status.success(), "{help:?}");
    let unknown = run(&[args[0], "--no-such-flag"]);
    assert_eq!(
        unknown.status.code().map(i64::from),
        contract["usage_exit"].as_i64(),
        "{unknown:?}"
    );
    let prefix = contract["error_prefix"].as_str().expect("error_prefix");
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let failed = refused(&[args[0]], tmp.path())
        .output()
        .expect("run pixtuoid");
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        stderr.lines().any(|line| line.starts_with(prefix)),
        "{stderr:?}"
    );
}

/// The shim a workspace `just test` builds beside the binary.
fn built_shim() -> std::path::PathBuf {
    let shim = std::path::Path::new(env!("CARGO_BIN_EXE_pixtuoid"))
        .with_file_name(format!("pixtuoid-hook{}", std::env::consts::EXE_SUFFIX));
    assert!(
        shim.exists(),
        "{} is not built: `-p pixtuoid` alone doesn't build it",
        shim.display()
    );
    shim
}

/// A CI runner has these DLLs, [the VC++ runtime](https://github.com/actions/runner-images/blob/win25-vs2026/20261213.340/images/windows/Windows2025-VS2026-Readme.md#microsoft-visual-c)
/// installed and [OpenGL's](https://learn.microsoft.com/en-us/windows/win32/api/wingdi/nf-wingdi-wglcreatecontext#requirements)
/// from Windows, so a binary that needs one still starts there and only its
/// import table shows it.
#[cfg(all(windows, target_env = "msvc"))]
#[test]
fn neither_binary_imports_the_vc_runtime_or_opengl() {
    for exe in [env!("CARGO_BIN_EXE_pixtuoid").into(), built_shim()] {
        let image = std::fs::read(&exe).expect("read the binary");
        // An import comes in either case: `pixtuoid.exe` has `kernel32.dll` and
        // `KERNEL32.dll`.
        let image = String::from_utf8_lossy(&image).to_ascii_lowercase();
        for (dll, cause) in [
            ("vcruntime140", "did `.cargo/config.toml`'s flags reach it?"),
            ("opengl32", "does wgpu build its `gles` backend?"),
        ] {
            assert!(
                !image.contains(dll),
                "{} imports {dll}: {cause}",
                exe.display()
            );
        }
    }
}

/// Claude Code's hooks run the shim by its bare name, so a connect that put it nowhere a
/// CLI finds it is one whose hooks never run.
#[cfg(unix)]
#[test]
fn a_connect_warns_while_the_shim_is_off_path() {
    let home = tempfile::TempDir::new().expect("tempdir");
    let shim = built_shim();
    let connect = || {
        let out = common::isolated(&["connect", "claude-code"], home.path())
            .output()
            .expect("run pixtuoid");
        assert!(out.status.success(), "{out:?}");
        String::from_utf8_lossy(&out.stdout).contains("under no absolute PATH entry")
    };
    assert!(connect(), "beside pixtuoid is not on PATH");
    std::os::unix::fs::symlink(shim, home.path().join(".fake-bin/pixtuoid-hook"))
        .expect("put the shim on PATH");
    assert!(!connect(), "a shim on PATH needs no warning");
}

/// A classic console prints a color code as text until a program that writes to it
/// turns the codes on
/// (<https://learn.microsoft.com/en-us/windows/console/console-virtual-terminal-sequences#output-sequences>).
#[cfg(windows)]
#[test]
fn a_command_turns_on_its_consoles_color_codes() {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Console::{
        AllocConsole, ENABLE_PROCESSED_OUTPUT, ENABLE_VIRTUAL_TERMINAL_PROCESSING, FreeConsole,
        GetConsoleMode, SetConsoleMode,
    };
    // The console this test starts in is every other test's too.
    // SAFETY: neither call takes a pointer.
    let allocated = unsafe {
        FreeConsole();
        AllocConsole()
    };
    assert_ne!(allocated, 0, "a console of our own");
    let screen = std::fs::File::options()
        .read(true)
        .write(true)
        .open("CONOUT$")
        .expect("the console's screen");
    // SAFETY: `screen` is a live console handle.
    let off = unsafe { SetConsoleMode(screen.as_raw_handle(), ENABLE_PROCESSED_OUTPUT) };
    assert_ne!(off, 0, "the codes off");
    assert!(run(&["--version"]).status.success());
    let mut mode = 0;
    // SAFETY: `screen` is a live console handle, `mode` a live out-param.
    let read = unsafe { GetConsoleMode(screen.as_raw_handle(), &mut mode) };
    assert_ne!(read, 0, "the console's mode");
    assert_ne!(mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING, 0, "{mode:#x}");
}

/// `pixtuoid doctor` with `home` as every home the environment can name.
fn doctor(home: &std::path::Path, endpoint: &std::path::Path) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_pixtuoid"));
    // Cleared: an install that a CLI's own home variable leads to would stand in
    // for the built shim. Windows starts no process and finds no temp dir without
    // these.
    command.arg("doctor").env_clear();
    for kept in [
        "PATH",
        "SystemRoot",
        "TEMP",
        "TMP",
        "TMPDIR",
        "LLVM_PROFILE_FILE",
    ] {
        if let Some(value) = std::env::var_os(kept) {
            command.env(kept, value);
        }
    }
    // `pixtuoid_core::source::codex::codex_home` defaults under the Windows profile
    // dir, which no variable moves, and takes `CODEX_HOME` only when it names an existing dir.
    let codex = home.join(".codex");
    std::fs::create_dir_all(&codex).expect("codex home");
    command
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", home)
        .env("XDG_STATE_HOME", home)
        .env("CODEX_HOME", &codex)
        .env(hook::SOCKET_ENV, endpoint)
        .env("PIXTUOID_HOOK", built_shim());
    command
}

/// By its path: on Windows Jcode's home ignores the environment, so an install
/// there can stand in for the built shim.
fn assert_the_built_shim_delivered(stdout: &str) {
    let shim = built_shim().display().to_string();
    assert!(
        stdout
            .lines()
            .any(|row| row.contains(&shim) && row.contains("delivered a test event")),
        "{stdout}"
    );
}

#[test]
fn doctor_proves_the_built_shim_delivers_with_no_office_open() {
    let home = tempfile::TempDir::new().expect("tempdir");
    let out = doctor(home.path(), &hook::private_endpoint(home.path(), "none"))
        .output()
        .expect("run pixtuoid doctor");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert_the_built_shim_delivered(&stdout);
    assert!(stdout.contains("no instance on"), "{stdout}");
}

/// The probe meets the endpoint's own conditions, not TMPDIR's: a TMPDIR too
/// deep for a socket's path says nothing of an endpoint that binds elsewhere.
#[cfg(unix)]
#[test]
fn doctor_proves_the_built_shim_delivers_under_a_deep_tmpdir() {
    let home = tempfile::TempDir::new().expect("tempdir");
    // SAFETY: `sockaddr_un` is plain old data, for which all-zero is a valid value.
    let sun_path = unsafe { std::mem::zeroed::<libc::sockaddr_un>() }
        .sun_path
        .len();
    let deep = home.path().join("d".repeat(sun_path));
    std::fs::create_dir_all(&deep).expect("deep TMPDIR");
    let out = doctor(home.path(), &hook::private_endpoint(home.path(), "none"))
        .env("TMPDIR", &deep)
        .output()
        .expect("run pixtuoid doctor");
    assert!(out.status.success(), "{out:?}");
    assert_the_built_shim_delivered(&String::from_utf8_lossy(&out.stdout));
}

// The whole chain: a shim's hook reaches a live owner, and doctor reads it there.
#[tokio::test(flavor = "multi_thread")]
async fn doctor_reads_what_the_built_shim_delivered_to_a_live_owner() {
    use std::io::Write;
    use std::process::Stdio;

    let home = tempfile::TempDir::new().expect("tempdir");
    let endpoint = hook::private_endpoint(home.path(), "live");
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let owner = tokio::spawn(pixtuoid_core::Source::run(
        Box::new(HookRouter::new(endpoint.clone())),
        tx,
    ));
    // Not `endpoint_status`: it binds a free endpoint, which would race this owner.
    let at = pixtuoid_core::harness::tap::Endpoint::at(endpoint.clone());
    pixtuoid_core::harness::wait_until("the owner", pixtuoid_core::harness::BOOT, || {
        Ok(at.accepting())
    })
    .expect("the owner takes the endpoint");

    let mut shim = std::process::Command::new(built_shim())
        .env(hook::SOCKET_ENV, &endpoint)
        .args(["--source", "claude-code"])
        .stdin(Stdio::piped())
        .spawn()
        .expect("run the shim");
    shim.stdin
        .take()
        .expect("piped")
        .write_all(br#"{"hook_event_name":"SessionStart","session_id":"s","cwd":""}"#)
        .expect("feed the shim");
    assert!(shim.wait().expect("the shim exits").success());
    rx.recv().await.expect("the hook reaches the owner");

    let (home_path, at) = (home.path().to_path_buf(), endpoint.clone());
    let out = tokio::task::spawn_blocking(move || doctor(&home_path, &at).output())
        .await
        .expect("doctor ran")
        .expect("run pixtuoid doctor");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_the_built_shim_delivered(&stdout);
    assert!(stdout.contains("instance live on"), "{stdout}");
    assert!(stdout.contains("last hook"), "{stdout}");
    owner.abort();
}

/// `doctor`'s stdout with no office open, `extra` added to its environment.
fn doctor_stdout(home: &std::path::Path, extra: &[(&str, &std::ffi::OsStr)]) -> String {
    let out = doctor(home, &hook::private_endpoint(home, "none"))
        .envs(extra.iter().copied())
        .output()
        .expect("run pixtuoid doctor");
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A stand-in CLI at `dir/name` running `body`.
#[cfg(unix)]
fn fake_cli(dir: &std::path::Path, name: &str, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("fake CLI");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// A `PATH` that finds `bin`'s stand-ins first, and `sleep` after them.
#[cfg(unix)]
fn path_to(bin: &std::path::Path) -> std::ffi::OsString {
    format!("{}:/usr/bin:/bin", bin.display()).into()
}

#[test]
fn doctor_renders_each_category_plain_when_piped() {
    let home = tempfile::TempDir::new().expect("tempdir");
    let stdout = doctor_stdout(home.path(), &[]);
    assert!(stdout.starts_with("pixtuoid doctor\n"), "{stdout}");
    for row in [
        "log    ",
        "config ",
        "] terminal — TERM=",
        "COLORTERM=",
        "] sources — ",
        "] decode drift — ",
        "] focus-jump — ",
    ] {
        assert!(stdout.contains(row), "{row:?} is missing:\n{stdout}");
    }
    assert!(
        stdout.contains("\n\n["),
        "categories are separated by a blank line: {stdout}"
    );
    assert!(
        !stdout.contains('\u{1b}'),
        "piped output stays plain: {stdout}"
    );
}

/// The report never asserts clean drift off a log it could not read.
#[test]
fn doctor_reports_drift_unread_off_an_unreadable_log() {
    let home = tempfile::TempDir::new().expect("tempdir");
    let stdout = doctor_stdout(home.path(), &[("PIXTUOID_LOG", home.path().as_os_str())]);
    assert!(
        stdout.contains("[!] decode drift — log unreadable"),
        "{stdout}"
    );
}

#[cfg(unix)]
#[test]
fn doctor_never_spawns_a_version_probe_for_a_cli_it_has_no_evidence_of() {
    let home = tempfile::TempDir::new().expect("tempdir");
    let bin = home.path().join(".fake-bin");
    std::fs::create_dir_all(&bin).expect("fake bin dir");
    let spawned = home.path().join("spawned");
    fake_cli(
        &bin,
        "opencode",
        &format!(": > '{}'\necho 1.0.0", spawned.display()),
    );
    doctor_stdout(home.path(), &[("PATH", &path_to(&bin))]);
    assert!(
        !spawned.exists(),
        "doctor ran an undetected opencode's --version"
    );
}

/// A CLI pixtuoid only watches has no hooks to go by, so its folder alone is the
/// evidence.
#[cfg(unix)]
#[test]
fn doctor_asks_an_unconnected_copilot_its_version_once_its_folder_is_there() {
    let home = tempfile::TempDir::new().expect("tempdir");
    let bin = home.path().join(".fake-bin");
    std::fs::create_dir_all(&bin).expect("fake bin dir");
    fake_cli(&bin, "copilot", "echo it-was-asked");
    let asked = || doctor_stdout(home.path(), &[("PATH", &path_to(&bin))]).contains("it-was-asked");
    assert!(!asked(), "no folder, no evidence");
    std::fs::create_dir_all(home.path().join(".copilot/session-state")).expect("copilot home");
    assert!(asked());
}

/// A CLI's own runtime can run a project's code when it starts there, as Bun runs a
/// `bunfig.toml`'s `preload`.
#[cfg(unix)]
#[test]
fn doctor_probes_versions_from_the_home_not_the_folder_it_is_typed_in() {
    let home = tempfile::TempDir::new().expect("tempdir");
    let project = tempfile::TempDir::new().expect("tempdir");
    std::fs::create_dir_all(home.path().join(".codex")).expect("codex home");
    std::fs::write(home.path().join(".codex/config.toml"), "").expect("codex config");
    let bin = home.path().join(".fake-bin");
    std::fs::create_dir_all(&bin).expect("fake bin dir");
    let ran_in = home.path().join("ran-in");
    fake_cli(&bin, "codex", &format!("pwd -P > '{}'", ran_in.display()));
    let out = doctor(home.path(), &hook::private_endpoint(home.path(), "none"))
        .env("PATH", path_to(&bin))
        .current_dir(project.path())
        .output()
        .expect("run pixtuoid doctor");
    assert!(out.status.success(), "{out:?}");
    let ran_in = std::fs::read_to_string(&ran_in).expect("the probe ran");
    assert_eq!(
        std::path::Path::new(ran_in.trim_end()),
        home.path().canonicalize().expect("canonical home")
    );
}

/// A CLI whose `--version` never exits costs doctor its deadline, and its row
/// says why its version is unknown.
#[cfg(unix)]
#[test]
fn doctor_gives_up_on_a_version_probe_that_never_exits() {
    let home = tempfile::TempDir::new().expect("tempdir");
    let codex = home.path().join(".codex");
    std::fs::create_dir_all(&codex).expect("codex home");
    std::fs::write(codex.join("config.toml"), "").expect("codex config");
    let bin = home.path().join(".fake-bin");
    std::fs::create_dir_all(&bin).expect("fake bin dir");
    fake_cli(&bin, "codex", "exec sleep 600");
    let stdout = doctor_stdout(home.path(), &[("PATH", &path_to(&bin))]);
    assert!(
        stdout
            .lines()
            .any(|row| row.contains("codex") && row.contains("did not exit within")),
        "{stdout}"
    );
}

/// A probe leads its own process group, which a terminal's Ctrl-C never
/// reaches: interrupted mid-probe, doctor takes the probe's group down with it
/// and dies by the interrupt.
#[cfg(unix)]
#[test]
fn an_interrupted_doctor_takes_its_hung_probes_down() {
    let home = tempfile::TempDir::new().expect("tempdir");
    let codex = home.path().join(".codex");
    std::fs::create_dir_all(&codex).expect("codex home");
    std::fs::write(codex.join("config.toml"), "").expect("codex config");
    let bin = home.path().join(".fake-bin");
    std::fs::create_dir_all(&bin).expect("fake bin dir");
    let job = home.path().join("job.pid");
    fake_cli(&bin, "codex", &launcher(&job));
    let doctor = doctor(home.path(), &hook::private_endpoint(home.path(), "none"))
        .env("PATH", path_to(&bin))
        .stdout(std::process::Stdio::null())
        .spawn()
        .expect("run pixtuoid doctor");
    assert_an_interrupt_takes_down(doctor, &job);
}

/// A connect's host CLI leads its own process group too: interrupted while the
/// CLI runs, `connect` takes its group down with it and dies by the interrupt.
#[cfg(unix)]
#[test]
fn an_interrupted_connect_takes_its_hung_cli_down() {
    let home = tempfile::TempDir::new().expect("tempdir");
    let mut connect = common::isolated(&["connect", "claude-code"], home.path());
    let job = home.path().join("job.pid");
    fake_cli(&home.path().join(".fake-bin"), "claude", &launcher(&job));
    let connect = connect
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("run pixtuoid connect");
    assert_an_interrupt_takes_down(connect, &job);
}

/// A CLI that starts a job, writes its pid to `job`, and waits on it.
#[cfg(unix)]
fn launcher(job: &std::path::Path) -> String {
    format!("sleep 600 &\necho $! > '{}'\nwait", job.display())
}

/// Interrupt `run` once its CLI's [`launcher`] wrote `job`: `run` dies by the
/// interrupt, and the job dies with it.
#[cfg(unix)]
fn assert_an_interrupt_takes_down(mut run: std::process::Child, job: &std::path::Path) {
    use std::os::unix::process::ExitStatusExt;
    let started =
        pixtuoid_core::harness::wait_until("the CLI's job", pixtuoid_core::harness::BOOT, || {
            Ok(std::fs::read_to_string(job).is_ok_and(|pid| !pid.trim().is_empty()))
        });
    let signal = |name: &str, pid: &str| {
        std::process::Command::new("kill")
            .args([name, pid])
            .status()
            .is_ok_and(|status| status.success())
    };
    assert!(signal("-INT", &run.id().to_string()), "interrupt pixtuoid");
    let status = run.wait().expect("pixtuoid ends");
    started.expect("the CLI started its job");
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");
    let pid = std::fs::read_to_string(job).expect("its pid");
    let gone =
        pixtuoid_core::harness::wait_until("its reaping", pixtuoid_core::harness::BOOT, || {
            Ok(!signal("-0", pid.trim()))
        });
    assert!(
        gone.is_ok(),
        "the CLI's job {} outlived pixtuoid",
        pid.trim()
    );
}
