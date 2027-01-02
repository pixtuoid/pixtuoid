use super::{SECOND_TURN, hook_event_name};
use crate::harness::hermetic::{
    ConfigFile, HostConfig, Package, PerOs, Profile, Scenario, Second, Shape, Surface, Turn,
    TurnExit, TurnExits, tui,
};
use crate::harness::host::Hive;
use crate::harness::plan::Placeholder;

/// codex's TUI flags, its cites at `rust-v0.163.0`. On-request lets the model
/// ask (`codex-rs/protocol/src/protocol.rs:1099-1102`), and the script's call
/// asks to run unsandboxed (`core/src/tools/handlers/shell_spec.rs:239-243`).
const TUI_ARGS: [&str; 3] = [
    "--dangerously-bypass-hook-trust",
    "--ask-for-approval",
    "on-request",
];

const TUI: tui::Tui = tui::Tui {
    args: &TUI_ARGS,
    composer: tui::Composer {
        marker: "›",
        border: tui::Border::Nothing,
    },
    gates: &[GATE],
    // `chat.interrupt_turn` (`tui/src/keymap.rs:1695` at `rust-v0.164.0`),
    // while a turn runs (`tui/src/bottom_pane/mod.rs:1822-1835`).
    cancel: &[tui::Key::Esc],
    quit: &[tui::Key::Text("/exit"), tui::Key::Enter],
    conpty: tui::ConPty::Renders,
};

/// The exec approval dialog, answered "No, and tell Codex what to do
/// differently", which aborts the turn
/// (`tui/src/bottom_pane/approval_overlay.rs:952-956` at `rust-v0.172.0`).
const GATE: tui::Gate = tui::Gate {
    shows: "Would you like to run the following command?",
    keys: &[tui::Key::Esc],
    // It loses a key sent the moment it shows (measured; the cause in
    // codex is unverified).
    dwell: std::time::Duration::from_millis(500),
};

/// [`TUI`] answering its dialog "Yes, proceed", its choices' keys at
/// `rust-v0.164.0` (`tui/src/bottom_pane/approval_overlay.rs:852-934`,
/// `tui/src/keymap.rs:1979-1983`).
const TUI_APPROVE: tui::Tui = tui::Tui {
    gates: &[tui::Gate {
        keys: &[tui::Key::Text("y")],
        ..GATE
    }],
    ..TUI
};

/// [`TUI`] where the seed's own PermissionRequest hook denies every prompt
/// before a dialog shows: hooks decide ahead of the user
/// (`core/src/tools/approvals.rs:483-505` at `rust-v0.164.0`).
const TUI_POLICY: tui::Tui = tui::Tui { gates: &[], ..TUI };

/// [`TUI`] where codex's own reviewer, a model, decides every approval, so no
/// dialog shows. Set, it is taken as it is; the default wants OpenAI's own
/// provider and a workspace-write sandbox
/// (`codex-rs/core/src/config/mod.rs:4775-4803` at `rust-v0.180.0`).
const TUI_AUTO_REVIEW: tui::Tui = tui::Tui {
    args: &{
        let [bypass, ask, policy] = TUI_ARGS;
        [
            bypass,
            ask,
            policy,
            "-c",
            "approvals_reviewer=\"auto_review\"",
        ]
    },
    gates: &[],
    ..TUI
};

/// Code mode: the model's `exec` cell runs JavaScript whose tools are nested
/// calls (`code-mode-protocol/src/description.rs:23-48` at `rust-v0.164.0`),
/// off by default for the profile's model (at `rust-v0.172.0`:
/// `features/src/lib.rs:1356-1359`, `core/src/tools/mod.rs:69-79`, and
/// `models-manager/models.json:1877` giving `gpt-5.5` no `tool_mode`).
const CODE_MODE: [&str; 2] = ["-c", "features.code_mode=true"];

/// [`TUI`] in code mode.
const TUI_CODE_MODE: tui::Tui = tui::Tui {
    // Destructured whole, so a flag added to either list fails to compile here.
    args: &{
        let [bypass, ask, policy] = TUI_ARGS;
        let [set, code_mode] = CODE_MODE;
        [bypass, ask, policy, set, code_mode]
    },
    ..TUI
};

/// [`TUI_CODE_MODE`] answering its dialog as [`TUI_APPROVE`] does.
const TUI_CODE_MODE_APPROVE: tui::Tui = tui::Tui {
    gates: TUI_APPROVE.gates,
    ..TUI_CODE_MODE
};

/// [`TUI`] in code mode, where all but one listed model asks
/// (`codex-rs/models-manager/models.json`). The default mode offers
/// `request_user_input` only under this feature
/// (`codex-rs/tools/src/tool_config.rs:6-15`), and Enter submits a lone question
/// (`codex-rs/tui/src/bottom_pane/request_user_input/mod.rs:625-632`), all at
/// `rust-v0.180.0`.
const TUI_ASK: tui::Tui = tui::Tui {
    args: &{
        let [bypass, ask, policy] = TUI_ARGS;
        let [set, code_mode] = CODE_MODE;
        [
            bypass,
            ask,
            policy,
            set,
            code_mode,
            "-c",
            "features.default_mode_request_user_input=true",
        ]
    },
    gates: &[tui::Gate {
        shows: "to submit answer",
        keys: &[tui::Key::Enter],
        ..GATE
    }],
    ..TUI
};

pub(crate) const PROFILE: Profile = Profile {
    source: crate::source::codex::SOURCE_NAME,
    package: Package::Npm("@openai/codex"),
    plugin_types: &[],
    // A hook runs only once trusted, and trust is a hash of codex's own
    // normalized hook identity (`codex-rs/hooks/src/engine/discovery.rs:992-1008`)
    // that seeding would have to re-implement; this flag is upstream's path
    // for "automation that already vets hook sources"
    // (`codex-rs/utils/cli/src/shared_options.rs:62-64`), both at rust-v0.172.0.
    invocation: &[
        "codex",
        "exec",
        "--dangerously-bypass-hook-trust",
        Placeholder::Prompt.as_str(),
    ],
    second_turn: None,
    env: &[("HERMETIC_API_KEY", "{key}")],
    homes: &[],
    // System config and requirements, and on Unix the managed config; `CODEX_HOME`
    // never reaches them (`codex-rs/config/src/loader/mod.rs:83`, `:116-120`,
    // `layer_io.rs:223-228`). On Windows the first two default to the known
    // ProgramData (`mod.rs:86`, `:849-880`, `:883-934`) unless HKLM's policy key
    // moves requirements (`mod.rs:861-874`), a managed config is never read
    // (`layer_io.rs:65-66`, `:106-107`), and skills come from the known profile,
    // which no variable moves (`ext/skills/src/host_roots.rs:71-72`, `:160-166`,
    // through `dirs` 6.0.0 per `codex-rs/Cargo.lock:7100-7101`, whose `home_dir` asks
    // SHGetKnownFolderPath: https://docs.rs/dirs/6.0.0/dirs/fn.home_dir.html); all
    // at rust-v0.172.0.
    system_config: PerOs {
        unix: &[HostConfig::Path("/etc/codex")],
        windows: &[
            HostConfig::Path(r"{FOLDERID_ProgramData}\OpenAI\Codex"),
            HostConfig::Registry {
                hive: Hive::Hklm,
                sub: r"SOFTWARE\Policies\OpenAI\Codex",
            },
            HostConfig::Path(r"{FOLDERID_Profile}\.agents\skills"),
        ],
    },
    // Its project config and AGENTS.md stop at the project root
    // (`codex-rs/config/src/loader/mod.rs:1829-1834`, `core/src/agents_md.rs:7-13`
    // at rust-v0.172.0), which the recorder's `git init` makes the workspace.
    ancestor_config: &[],
    // `[windows]` is what codex's own setup writes for its non-admin
    // sandbox (`codex-rs/core/src/windows_sandbox.rs:400-404`, `:500-505`),
    // without which read-only exec is Forbidden (`core/src/exec_policy.rs:887-904`);
    // only Windows reads it (`sandboxing/src/manager.rs:46-60`); all at
    // rust-v0.172.0.
    config: &[ConfigFile {
        home: "CODEX_HOME",
        path: "config.toml",
        template: r#"# Cites at codex `rust-v0.163.0`.
model = "gpt-5.5"
model_provider = "{provider}"
model_reasoning_effort = "high"
# A trust decision would make the sandbox workspace-write
# (`codex-rs/config/src/config_toml.rs:855-861`).
sandbox_mode = "read-only"

[model_providers.{provider}]
name = "{provider}"
base_url = "http://127.0.0.1:{port}/v1"
env_key = "HERMETIC_API_KEY"
wire_api = "responses"

[windows]
sandbox = "unelevated"

# The TUI asks to trust a folder no entry names, matched on the cwd's own
# text (`config/src/loader/mod.rs:1416-1437`).
[projects.'{workspace}']
trust_level = "trusted"

# The TUI offers the catalog's upgrade from this model unless it was seen
# (`tui/src/app/startup_prompts.rs:165-168`, `models-manager/models.json:1401`).
[notice.model_migrations]
"gpt-5.5" = "gpt-6-sol"
"#,
    }],
    scenarios: &[
        Scenario {
            name: "tool-run",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "custom-tool",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            // A trusted project's default `on-request` asks to apply a patch
            // the read-only sandbox can't write, and exec fails its own request
            // (the script's "approval request failed"), so no PostToolUse fires
            // and the transcript's `custom_tool_call_output` ends the call and
            // its request (`codex-rs/core/src/config/mod.rs:4236-4239`,
            // `core/src/safety.rs:106-123`, `exec/src/lib.rs:2607-2617`,
            // `app-server/src/bespoke_event_handling.rs:1974-1976` at
            // rust-v0.177.4).
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PermissionRequest",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        // The same patch as a shell command's own, which codex takes out of it and
        // runs as a call of its own: refused, only its command's output ends it.
        Scenario {
            name: "patch-in-command",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PermissionRequest",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "subagent",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "SubagentStart",
                "SubagentStop",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "permission",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI },
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PermissionRequest",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "cancel",
            shape: Shape::Cancel,
            surface: Surface::Tui { row: &TUI },
            expects: &["SessionStart", "UserPromptSubmit", "SessionEnd"],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "model-error",
            shape: Shape::ModelError,
            surface: Surface::Headless,
            expects: &["SessionStart", "UserPromptSubmit", "SessionEnd"],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "two-turn",
            shape: Shape::ToolRun,
            surface: Surface::Tui { row: &TUI },
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn {
                second: Some(Second::Prompt(SECOND_TURN)),
                ..Turn::PROFILE
            },
        },
        // A turn refused, then the next prompt's own call gated before the
        // refused turn's rollout lines are read: its lagging end must not
        // answer the new request.
        Scenario {
            name: "refuse-then-prompt",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI },
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PermissionRequest",
                "SessionEnd",
            ],
            turn: Turn {
                second: Some(Second::Prompt(SECOND_TURN)),
                ..Turn::PROFILE
            },
        },
        Scenario {
            name: "approve",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_APPROVE },
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PermissionRequest",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "ask",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_ASK },
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        // The default mode refuses the cell's question without asking anybody
        // (`codex-rs/core/src/tools/handlers/request_user_input.rs:70-72` at
        // `rust-v0.180.0`), and no hook says so.
        Scenario {
            name: "ask-refused",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn {
                args: &CODE_MODE,
                ..Turn::PROFILE
            },
        },
        Scenario {
            name: "auto-review",
            shape: Shape::ToolRun,
            surface: Surface::Tui {
                row: &TUI_AUTO_REVIEW,
            },
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PermissionRequest",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "code-mode-failure",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn {
                args: &CODE_MODE,
                ..Turn::PROFILE
            },
        },
        // The one way an exec is denied and its turn goes on: a policy hook's
        // deny (`protocol/src/approvals.rs:379-412` at `rust-v0.172.0` offers the
        // user no such choice), so its request clears through the rollout's output
        // alone.
        Scenario {
            name: "policy-deny",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_POLICY },
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PermissionRequest",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn {
                seed: Some("policy-deny"),
                ..Turn::PROFILE
            },
        },
        // The dialog offers no "No, continue without running it" for an exec
        // (`protocol/src/approvals.rs:377-410`,
        // `core/src/tools/approvals.rs:710-726` at `rust-v0.164.0`), so a
        // gated nested call is refused the one way a user can: aborting.
        Scenario {
            name: "code-mode-gate",
            shape: Shape::Permission,
            surface: Surface::Tui {
                row: &TUI_CODE_MODE,
            },
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PermissionRequest",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "code-mode-approve",
            shape: Shape::Permission,
            surface: Surface::Tui {
                row: &TUI_CODE_MODE_APPROVE,
            },
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PermissionRequest",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "code-mode-yield",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &["SessionStart", "UserPromptSubmit", "Stop", "SessionEnd"],
            turn: Turn {
                args: &CODE_MODE,
                ..Turn::PROFILE
            },
        },
        // The seed's own Stop hook blocks the turn's first stop, which goes on
        // (`codex-rs/hooks/src/events/stop.rs:330-339`,
        // `codex-rs/core/src/session/turn.rs:852-894`); codex reads a trusted
        // project's `.codex/hooks.json` (`codex-rs/config/src/loader/mod.rs:1909-1922`,
        // `codex-rs/hooks/src/engine/discovery.rs:177-182`, `:391-432`); all at
        // rust-v0.172.0.
        Scenario {
            name: "stop-hook",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn {
                seed: Some("stop-hook"),
                ..Turn::PROFILE
            },
        },
        // The seed's SubagentStop hook blocks the child's first stop, whose turn
        // goes on, as the `stop-hook` scenario's does.
        Scenario {
            name: "subagent-stop-hook",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "SubagentStart",
                "SubagentStop",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn {
                seed: Some("subagent-stop-hook"),
                ..Turn::PROFILE
            },
        },
    ],
    script_vars: &[],
    not_yet: &[],
    event_name: hook_event_name,
    not_yet_fields: &[],
    // A `write_stdin` approval, a granular approval policy and a plugin's
    // install, which no shape scripts.
    not_yet_literals: &["approval_id", "granular", "request_plugin_install"],
    children_inherit_cwd: false,
    result_unseen: false,
    live: None,
    daemon: None,
    server_stop: None,
    // A finished task writes `task_complete`, its error inside when it
    // failed, and an aborted one `turn_aborted`
    // (`core/src/tasks/mod.rs:645-669`, `:831-870` at rust-v0.164.0).
    turn_exits: Some(TurnExits {
        finished: TurnExit {
            exit: "task_complete",
            with: None,
            scenario: "tool-run",
        },
        failed: TurnExit {
            exit: "task_complete",
            with: Some("error"),
            scenario: "model-error",
        },
        cancelled: TurnExit {
            exit: "turn_aborted",
            with: None,
            scenario: "cancel",
        },
    }),
};
