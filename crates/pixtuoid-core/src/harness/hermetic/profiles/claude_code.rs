use super::hook_event_name;
use crate::harness::hermetic::{
    ConfigFile, HostConfig, Package, PerOs, Profile, Scenario, Second, Shape, Surface, Turn,
    TurnExit, TurnExits, tui,
};
use crate::harness::host::Hive;
use crate::harness::plan::Placeholder;

/// Claude Code's TUI. Manual mode asks before a non-read-only Bash call
/// (<https://code.claude.com/docs/en/permission-modes#available-modes>).
const TUI: tui::Tui = tui::Tui {
    args: &["--permission-mode", "manual"],
    composer: tui::Composer {
        marker: "❯",
        border: tui::Border::Rule {
            glyph: '─',
            corners: None,
        },
    },
    gates: &[GATE],
    // Esc interrupts the running turn, a subagent's with it
    // (`claude_code/fixtures/subagent-interrupt-hermetic`).
    cancel: &[tui::Key::Esc],
    quit: &[tui::Key::Text("/exit"), tui::Key::Enter],
    conpty: tui::ConPty::Renders,
};

/// The dialog a Bash call raises, cancelled (`claude_code/screens/gate.txt`).
const GATE: tui::Gate = tui::Gate {
    shows: "Do you want to proceed?",
    keys: &[tui::Key::Esc],
    // Past the 6 s an unanswered dialog waits before it fires `Notification`
    // (`qYt=6000` in `eTe`, the 2.1.302 darwin-arm64 bundle), and so past the
    // 150 ms it ignores keys for (`AM=150`).
    dwell: std::time::Duration::from_secs(7),
};

/// [`TUI`] answering its dialog "Yes", the choice it opens on.
const TUI_APPROVE: tui::Tui = tui::Tui {
    gates: &[tui::Gate {
        keys: &[tui::Key::Enter],
        ..GATE
    }],
    ..TUI
};

/// What a run whose tool call succeeds fires of the hooks pixtuoid registers.
const TOOL_RUN_HOOKS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Stop",
    "SessionEnd",
];

/// What every delegating run that returns fires of the hooks pixtuoid registers.
const SUBAGENT_HOOKS: &[&str] = &[
    "SessionStart",
    "PreToolUse",
    "PostToolUse",
    "SubagentStart",
    "Stop",
    "SessionEnd",
];

pub(crate) const PROFILE: Profile = Profile {
    source: crate::source::claude_code::SOURCE_NAME,
    package: Package::Npm("@anthropic-ai/claude-code"),
    plugin_types: &[],
    invocation: &["claude", "-p", Placeholder::Prompt.as_str()],
    // `--resume` resumes a session by its ID
    // (https://code.claude.com/docs/en/cli-reference#cli-flags).
    second_turn: Some(&[
        "claude",
        "-p",
        Placeholder::Prompt.as_str(),
        "--resume",
        Placeholder::Session.as_str(),
    ]),
    env: &[
        ("ANTHROPIC_BASE_URL", "http://127.0.0.1:{port}"),
        // A bearer token, not `ANTHROPIC_API_KEY`: the TUI asks to approve an API
        // key once (https://code.claude.com/docs/en/env-vars#variables), a dialog no
        // run should answer.
        ("ANTHROPIC_AUTH_TOKEN", "{key}"),
        // Auto-updates, telemetry, error reporting and the fast-mode probe; the
        // plugin marketplace's auto-install has its own switch
        // (https://code.claude.com/docs/en/env-vars#variables).
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
        ("CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL", "1"),
    ],
    homes: &[],
    // Managed settings, managed MCP servers and a managed CLAUDE.md, and
    // on Windows the registry policy beside them
    // (https://code.claude.com/docs/en/managed-settings#where-each-mechanism-stores-the-policy,
    // https://code.claude.com/docs/en/memory#deploy-organization-wide-claude-md).
    system_config: PerOs {
        unix: &[
            HostConfig::Path("/Library/Application Support/ClaudeCode"),
            HostConfig::Path("/etc/claude-code"),
        ],
        windows: &[
            HostConfig::Path(r"C:\Program Files\ClaudeCode"),
            HostConfig::Registry {
                hive: Hive::Hklm,
                sub: r"SOFTWARE\Policies\ClaudeCode",
            },
            HostConfig::Registry {
                hive: Hive::Hkcu,
                sub: r"SOFTWARE\Policies\ClaudeCode",
            },
        ],
    },
    // Memory files up to `/`, and AGENTS.md where none is found
    // (https://code.claude.com/docs/en/memory#how-claude-md-files-load,
    // https://code.claude.com/docs/en/memory#when-claude-code-reads-agents-md).
    ancestor_config: &["CLAUDE.md", "CLAUDE.local.md", ".claude", "AGENTS.md"],
    // The TUI's first launch: onboarding, then a trust dialog per folder.
    config: &[ConfigFile {
        home: "CLAUDE_CONFIG_DIR",
        path: ".claude.json",
        template: r#"{"hasCompletedOnboarding":true,"projects":{"{workspace_slashed}":{"hasTrustDialogAccepted":true}}}"#,
    }],
    scenarios: &[
        Scenario {
            name: "tool-run",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: TOOL_RUN_HOOKS,
            turn: Turn::PROFILE,
        },
        // A Bash call that runs and exits non-zero: a call its validation
        // rejects fires no hook, since "Validation rejections ... happen before
        // hooks run" (<https://code.claude.com/docs/en/hooks#posttoolusefailure>).
        Scenario {
            name: "tool-error",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "PreToolUse",
                "PostToolUseFailure",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        // A push auto mode's classifier blocks, so it never runs. Through a
        // gateway auto mode asks the server for the check, which the scripted
        // model can't give, and a headless run then exits 1 (observed at
        // 2.1.332); the seed's `CLAUDE_CODE_AUTO_MODE_SERVER=0` asks the
        // scripted model instead
        // (<https://code.claude.com/docs/en/permission-modes#server-side-classifier-review>),
        // whose script matches the classifier's system prompt (`ghs`) and
        // answers the top severity (`Kqe`), both in the 2.1.332 darwin-arm64
        // bundle.
        Scenario {
            name: "auto-denied",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "PreToolUse",
                "PermissionDenied",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn {
                args: &["--permission-mode", "auto"],
                seed: Some("auto-denied"),
                ..Turn::PROFILE
            },
        },
        // Ultracode on enters, a prompt naming ultrathink adds a reminder
        // that decodes nothing, and the resumed turn, ultracode off, exits
        // (`GQr`, `jQr` in the 2.1.302 darwin-arm64 bundle).
        Scenario {
            name: "ultra-effort",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: TOOL_RUN_HOOKS,
            turn: Turn {
                args: &["--effort", "ultracode"],
                prompt: Some("ultrathink: read NOTE.txt."),
                second: Some(Second::Prompt("Say done.")),
                ..Turn::PROFILE
            },
        },
        // A session that saves no transcript switches its model, so only its
        // hooks name each: its seed's `model`, then the switch's. The seed's
        // `CLAUDE_CODE_SKIP_PROMPT_HISTORY` does in any mode what `-p`'s
        // `--no-session-persistence` does
        // (<https://code.claude.com/docs/en/cli-reference>), and the TUI's
        // `SessionStart` names its model where a `-p` one names none
        // (`permission-hermetic`'s `SessionStart` against `tool-run-hermetic`'s).
        Scenario {
            name: "model-switch",
            shape: Shape::ModelSwitch,
            surface: Surface::Tui { row: &TUI },
            expects: &["SessionStart", "PostModelSwitch", "SessionEnd"],
            turn: Turn {
                prompt: Some("/model haiku"),
                seed: Some("model-switch"),
                saves_transcript: false,
                ..Turn::PROFILE
            },
        },
        // Its seed is the folder the session moves to, a trusted one's child.
        Scenario {
            name: "move",
            shape: Shape::ToolRun,
            surface: Surface::Tui { row: &TUI },
            expects: TOOL_RUN_HOOKS,
            turn: Turn {
                second: Some(Second::Prompt("/cd moved")),
                seed: Some("move"),
                ..Turn::PROFILE
            },
        },
        // The seed's Stop hook blocks the turn's first stop, as `/goal` does
        // (<https://code.claude.com/docs/en/hooks#stop>), and the turn's call comes
        // past it.
        Scenario {
            name: "stop-hook",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: TOOL_RUN_HOOKS,
            turn: Turn {
                seed: Some("stop-hook"),
                ..Turn::PROFILE
            },
        },
        // The seed's hook refuses the prompt once, and the registry alone says the
        // session rests until it is entered again (`source/cc_probe.rs`).
        Scenario {
            name: "refused-prompt",
            shape: Shape::RefusedPrompt,
            surface: Surface::Tui { row: &TUI },
            expects: TOOL_RUN_HOOKS,
            turn: Turn {
                seed: Some("refused-prompt"),
                ..Turn::PROFILE
            },
        },
        // The model takes 20 s over its answer, through which the registry must not
        // say the session rests.
        Scenario {
            name: "long-think",
            shape: Shape::ToolRun,
            surface: Surface::Tui { row: &TUI },
            expects: TOOL_RUN_HOOKS,
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "subagent",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: SUBAGENT_HOOKS,
            turn: Turn::PROFILE,
        },
        // The seed's SubagentStop hook blocks the child's first stop, which
        // keeps it running (https://code.claude.com/docs/en/hooks#subagentstop), so
        // only its run's notice after its second stop ends it.
        Scenario {
            name: "subagent-stop-hook",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: SUBAGENT_HOOKS,
            turn: Turn {
                seed: Some("subagent-stop-hook"),
                ..Turn::PROFILE
            },
        },
        // The same in the foreground, which the seed's
        // `CLAUDE_CODE_DISABLE_BACKGROUND_TASKS` makes every dispatch
        // (https://code.claude.com/docs/en/sub-agents#let-claude-wait-for-a-subagent),
        // so the end of the call that ran it ends it.
        Scenario {
            name: "subagent-stop-hook-fg",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: SUBAGENT_HOOKS,
            turn: Turn {
                seed: Some("subagent-stop-hook-fg"),
                ..Turn::PROFILE
            },
        },
        // Esc while a foreground child streams its reply: no hook pixtuoid
        // registers reports the child's stop, so the child ends with the call
        // that ran it, at the turn's `Interrupt` or the call's result, whichever
        // lands first.
        Scenario {
            name: "subagent-interrupt",
            shape: Shape::ChildCancel,
            surface: Surface::Tui { row: &TUI },
            expects: &[
                "SessionStart",
                "PreToolUse",
                "SubagentStart",
                "Interrupt",
                "SessionEnd",
            ],
            turn: Turn {
                seed: Some("subagent-interrupt"),
                ..Turn::PROFILE
            },
        },
        // A background child finishes while its parent's own Bash step runs,
        // so it takes the child's notice mid-turn, as an attachment.
        Scenario {
            name: "subagent-busy-parent",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: SUBAGENT_HOOKS,
            turn: Turn {
                seed: Some("subagent-busy-parent"),
                ..Turn::PROFILE
            },
        },
        // A Workflow run's agent, whose first stop the seed's hook blocks,
        // which only the run's journal ends.
        Scenario {
            name: "workflow",
            shape: Shape::Fleet,
            surface: Surface::Headless,
            expects: SUBAGENT_HOOKS,
            turn: Turn {
                seed: Some("workflow"),
                ..Turn::PROFILE
            },
        },
        Scenario {
            name: "permission",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI },
            expects: &[
                "SessionStart",
                "PreToolUse",
                "PermissionRequest",
                "Notification",
                "Interrupt",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        // Its `Notification` names the session alone, where its
        // `PermissionRequest` names the subagent.
        Scenario {
            name: "subagent-permission",
            shape: Shape::ChildPermission,
            surface: Surface::Tui { row: &TUI_APPROVE },
            expects: &[
                "SessionStart",
                "PreToolUse",
                "SubagentStart",
                "PermissionRequest",
                "Notification",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        // A model error Claude Code doesn't retry ends its turn on a
        // `StopFailure` in place of `Stop`
        // (<https://code.claude.com/docs/en/hooks#stopfailure>). In the TUI, since
        // `-p` exits without waiting for that hook (observed at 2.1.358).
        Scenario {
            name: "model-error",
            shape: Shape::ModelError,
            surface: Surface::Tui { row: &TUI },
            expects: &["SessionStart", "StopFailure", "SessionEnd"],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "cancel",
            shape: Shape::Cancel,
            surface: Surface::Tui { row: &TUI },
            expects: &["SessionStart", "Interrupt", "SessionEnd"],
            turn: Turn::PROFILE,
        },
    ],
    script_vars: &[],
    not_yet: &[],
    event_name: hook_event_name,
    not_yet_fields: &[],
    // A Workflow agent that fails, a subagent's own dispatch, and the
    // `Notification` types that change a slot but the recorded prompt's, which
    // no script reaches.
    not_yet_literals: &[
        "failed",
        "parentAgentId",
        "elicitation_dialog",
        "elicitation_url_dialog",
        "elicitation_response",
        "agent_needs_input",
        "quota_auto_resume_stale",
    ],
    children_inherit_cwd: false,
    result_unseen: false,
    live: None,
    daemon: None,
    server_stop: None,
    // Each way a turn can end has its own hook
    // (<https://code.claude.com/docs/en/hooks#hook-lifecycle>).
    turn_exits: Some(TurnExits {
        finished: TurnExit {
            exit: "Stop",
            with: None,
            scenario: "tool-run",
        },
        failed: TurnExit {
            exit: "StopFailure",
            with: None,
            scenario: "model-error",
        },
        cancelled: TurnExit {
            exit: "Interrupt",
            with: None,
            scenario: "cancel",
        },
    }),
};
