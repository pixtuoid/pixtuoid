//! codewhale's cites are `codewhale-hq/Codewhale` at `v0.10.5`.

use super::event_field;
use crate::harness::hermetic::{
    ConfigFile, HostConfig, Latest, Package, PerOs, Profile, Scenario, Shape, Surface, Turn, tui,
};

/// Its TUI, the one surface that fires a session's lifecycle: `exec --hooks`
/// fires `tool_call_before` and `shell_env` alone (`docs/HOOKS.md:39-52`).
const TUI: tui::Tui = tui::Tui {
    args: &[],
    composer: tui::Composer {
        marker: "│❯",
        border: tui::Border::Rule {
            glyph: '─',
            corners: Some(('╭', '╮')),
        },
    },
    gates: &[tui::Gate {
        // The approval band's deny pill (`crates/tui/src/tui/widgets/mod.rs:2223-2229`).
        shows: "✕ Deny",
        // `n` denies; the band's `[d]` beside it toggles details
        // (`crates/tui/src/tui/approval/view.rs:671-677`, `:607-610` at `v0.10.6`).
        keys: &[tui::Key::Text("n")],
        // `ENTER_ARMING_DELAY`, which it is ignored for once the band can be
        // answered (`:39`, `:592-603` at `v0.10.6`).
        dwell: std::time::Duration::from_millis(750),
    }],
    // `crates/tui/src/tui/composer_ui.rs:18-44`.
    cancel: &[tui::Key::Esc],
    // A graceful shutdown, which fires `session_end` (`docs/HOOKS.md:244`,
    // `crates/tui/src/commands/groups/core/exit.rs:7-12`).
    quit: &[tui::Key::Text("/exit"), tui::Key::Enter],
    conpty: tui::ConPty::Renders,
};

pub(crate) const PROFILE: Profile = Profile {
    source: crate::source::codewhale::SOURCE_NAME,
    // What its installer fetches and checks against the release's sums
    // (`web/public/install.sh:239-249`, `:264-266`, `:428`).
    package: Package::GithubRelease {
        repo: "codewhale-hq/Codewhale",
        assets: &[
            ("macos", "aarch64", "codewhale-macos-arm64"),
            ("macos", "x86_64", "codewhale-macos-x64"),
            ("linux", "aarch64", "codewhale-linux-arm64"),
            ("linux", "x86_64", "codewhale-linux-x64"),
            ("windows", "aarch64", "codewhale-windows-arm64.exe"),
            ("windows", "x86_64", "codewhale-windows-x64.exe"),
        ],
        sums: "codewhale-artifacts-sha256.txt",
        // `releases/latest/download` (`web/public/install.sh:254-260`).
        latest: Latest::Marked,
    },
    plugin_types: &[],
    invocation: &["codewhale"],
    second_turn: None,
    // `docs/CONFIGURATION.md:1101`, `:1663`.
    env: &[
        ("CODEWHALE_NO_UPDATE_CHECK", "1"),
        ("CODEWHALE_TELEMETRY", "0"),
        // The step meter (`CHANGELOG.md:24`) follows each tool result with a
        // user message (`crates/engine/src/core/engine/turn_loop/preparation.rs:1213-1234`),
        // and aimock reads a result only after a request's last user message
        // (`@copilotkit/aimock` `dist/router.js:58-65`, `:272-281` at 1.49.2),
        // so no script line could wait on one.
        ("CODEWHALE_HARNESS_METER", "0"),
    ],
    homes: &[],
    // `docs/CONFIGURATION.md:4502-4508` at `v0.10.6`.
    system_config: PerOs {
        unix: &[
            HostConfig::Path("/etc/codewhale/managed_config.toml"),
            HostConfig::Path("/etc/codewhale/requirements.toml"),
        ],
        windows: &[
            HostConfig::Path(r"{FOLDERID_ProgramData}\Codewhale\managed_config.toml"),
            HostConfig::Path(r"{FOLDERID_ProgramData}\Codewhale\requirements.toml"),
        ],
    },
    // Instructions stop at the git root (`crates/engine/src/project_context.rs:1487-1553`),
    // which the recorder's `git init` makes the workspace.
    ancestor_config: &[],
    // A loopback endpoint needs no key (`docs/CONFIGURATION.md:615-616`, `:742-748`).
    config: &[ConfigFile {
        home: "HOME",
        path: ".codewhale/config.toml",
        template: r#"provider = "{provider}"

[providers.{provider}]
kind = "openai-compatible"
base_url = "http://127.0.0.1:{port}/v1"
model = "hermetic"

# The TUI opens on a trust dialog for a workspace no entry trusts
# (`crates/tui/src/tui/app.rs:327-343`), matched on its canonical path
# (`crates/runtime/src/config.rs:8081-8100`).
[projects.'{workspace}']
trust_level = "trusted"
"#,
    }],
    scenarios: &[
        Scenario {
            name: "tool-run",
            shape: Shape::ToolRun,
            surface: Surface::Tui { row: &TUI },
            expects: &[
                "session_start",
                "message_submit",
                "tool_call_before",
                "tool_call_after",
                "session_idle",
                "session_end",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "permission",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI },
            expects: &[
                "session_start",
                "message_submit",
                "tool_call_before",
                "waiting_for_user",
                "session_busy",
                "tool_call_after",
                "session_idle",
                "session_end",
            ],
            turn: Turn::PROFILE,
        },
        // Not a `Subagent`: a child's own tools fire no hook
        // (`docs/HOOKS.md:32`), so no run shows one on the child.
        Scenario {
            name: "child-error",
            shape: Shape::ChildError,
            surface: Surface::Tui { row: &TUI },
            expects: &[
                "session_start",
                "message_submit",
                "tool_call_before",
                "tool_call_after",
                "subagent_spawn",
                "subagent_complete",
                "session_idle",
                "session_end",
            ],
            turn: Turn::PROFILE,
        },
        // Esc while the parent waits on its child: no `tool_call_after` ends
        // that wait (`crates/tui/src/tui/ui.rs:1249-1264`).
        Scenario {
            name: "child-cancel",
            shape: Shape::ChildCancel,
            surface: Surface::Tui { row: &TUI },
            expects: &[
                "session_start",
                "message_submit",
                "tool_call_before",
                "tool_call_after",
                "subagent_spawn",
                "subagent_complete",
                "session_idle",
                "session_end",
            ],
            turn: Turn::PROFILE,
        },
    ],
    script_vars: &[],
    not_yet: &[],
    event_name: event_field,
    not_yet_fields: &[],
    not_yet_literals: &[],
    children_inherit_cwd: false,
    result_unseen: false,
    live: None,
    daemon: None,
    server_stop: None,
    turn_exits: &[],
};
