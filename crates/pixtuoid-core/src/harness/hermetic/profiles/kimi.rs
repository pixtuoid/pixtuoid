//! kimi's cites are `MoonshotAI/kimi-code` at `@moonshot-ai/kimi-code@2.2.0`
//! unless a cite names its own ref.

use super::{AIMOCK_V1, hook_event_name};
use crate::harness::hermetic::{
    ConfigFile, Package, PerOs, Profile, Scenario, Shape, Surface, Turn, tui,
};
use crate::harness::plan::Placeholder;

/// kimi's TUI. Always Ask, its default mode, asks before a command
/// (`docs/en/guides/interaction.md:67`); `-p` never asks (`docs/en/reference/kimi-command.md:43`).
const TUI: tui::Tui = tui::Tui {
    args: &[],
    composer: tui::Composer {
        marker: " │ >",
        border: tui::Border::Rule {
            glyph: '─',
            corners: Some(('╭', '╮')),
        },
    },
    gates: &[GATE],
    // Esc cancels a streaming turn
    // (`apps/kimi-code/src/tui/controllers/editor-keyboard.ts:259-262` at
    // `@moonshot-ai/kimi-code@2.5.3`).
    cancel: &[tui::Key::Esc],
    quit: &[tui::Key::Text("/exit"), tui::Key::Enter],
    conpty: tui::ConPty::Renders,
};

/// The dialog a shell call raises. Esc rejects the call outright
/// (`apps/kimi-code/src/tui/components/dialogs/approval-panel.ts:970-978` at
/// `@moonshot-ai/kimi-code@2.12.0`).
const GATE: tui::Gate = tui::Gate {
    shows: "Run this command?",
    keys: &[tui::Key::Esc],
    dwell: std::time::Duration::ZERO,
};

/// [`TUI`] approving the call once, the choice its dialog opens on
/// (`kimi/screens/gate.txt`).
const TUI_APPROVE: tui::Tui = tui::Tui {
    gates: &[tui::Gate {
        keys: &[tui::Key::Enter],
        ..GATE
    }],
    ..TUI
};

/// The second Enter submits the review that follows the answer
/// (`apps/kimi-code/src/tui/components/dialogs/question-dialog.ts:479-483`,
/// `:526-534` at `@moonshot-ai/kimi-code@2.10.1`).
const TUI_ASK: tui::Tui = tui::Tui {
    gates: &[tui::Gate {
        shows: "↵ choose",
        keys: &[tui::Key::Enter, tui::Key::Enter],
        dwell: std::time::Duration::ZERO,
    }],
    ..TUI
};

pub(crate) const PROFILE: Profile = Profile {
    source: crate::source::kimi::SOURCE_NAME,
    package: Package::Npm("@moonshot-ai/kimi-code"),
    plugin_types: &[],
    invocation: &["kimi", "-p", Placeholder::Prompt.as_str()],
    second_turn: None,
    // `KIMI_MODEL_NAME` builds a provider from the environment
    // (`docs/en/configuration/env-vars.md:106-124`); the telemetry and
    // update-check switches (`:27`, `:185`).
    env: &[
        ("KIMI_MODEL_NAME", "kimi-k2"),
        ("KIMI_MODEL_BASE_URL", AIMOCK_V1),
        ("KIMI_MODEL_API_KEY", "{key}"),
        ("KIMI_DISABLE_TELEMETRY", "1"),
        ("KIMI_CODE_NO_AUTO_UPDATE", "1"),
        // The TUI otherwise asks to trust the folder at boot (`:168`).
        ("KIMI_CODE_TRUST_WORKSPACE", "1"),
    ],
    homes: &[],
    system_config: PerOs {
        unix: &[],
        windows: &[],
    },
    // AGENTS.md and project skills stop at the git work tree
    // (`packages/agent-core-v2/src/agent/profile/context.ts:173`,
    // `packages/agent-core-v2/src/features/skill/catalog/skillRoots.ts:73`),
    // which the recorder's `git init` makes the workspace.
    ancestor_config: &[],
    // A user's hooks come from here alone, no project's
    // (`docs/en/customization/hooks.md:55` at `@moonshot-ai/kimi-code@2.12.0`), so
    // this Stop hook runs the script a scenario seeds, and allows the stop where
    // none is.
    config: &[ConfigFile {
        home: "HOME",
        path: ".kimi-code/config.toml",
        template: r#"[[hooks]]
event = "Stop"
command = '''node -e "const s='./.kimi-code/stop-once.js';require('fs').existsSync(s)&&require(s)"'''
"#,
    }],
    scenarios: &[
        Scenario {
            name: "tool-run",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            // No Stop: the Stop hook runs off the ended turn
            // (`packages/agent-core-v2/src/features/externalHooks/agent/agentExternalHooksService.ts:429-433`),
            // and `-p` disposes the agent once its loop settles, which can abort it
            // first (`:93-99`, `apps/kimi-code/src/cli/v2/run-v2-print.ts:177-189`),
            // at `@moonshot-ai/kimi-code@2.7.2`.
            expects: &["SessionStart", "TurnStarted", "PreToolUse", "PostToolUse"],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "subagent",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "TurnStarted",
                "PreToolUse",
                "PostToolUse",
                "Stop",
            ],
            turn: Turn::PROFILE,
        },
        // `-p` outlives its turn while a background task runs
        // (`docs/en/configuration/config-files.md:471` at
        // `@moonshot-ai/kimi-code@2.12.0`), and the child's reply is held past its
        // parent's.
        Scenario {
            name: "background-subagent",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "TurnStarted",
                "PreToolUse",
                "PostToolUse",
                "Stop",
            ],
            turn: Turn::PROFILE,
        },
        // The seed's Stop hook blocks the child's first stop, which starts a further
        // turn (`docs/en/customization/hooks.md:135` at
        // `@moonshot-ai/kimi-code@2.12.0`). Its dispatch returned with the first, so
        // the parent's reply is held past the second.
        Scenario {
            name: "subagent-stop-hook",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "TurnStarted",
                "PreToolUse",
                "PostToolUse",
                "Stop",
            ],
            turn: Turn {
                seed: Some("subagent-stop-hook"),
                ..Turn::PROFILE
            },
        },
        Scenario {
            name: "permission",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI },
            expects: &[
                "SessionStart",
                "TurnStarted",
                "PreToolUse",
                "PermissionRequest",
                "PermissionResult",
                "PostToolUseFailure",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "approve",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_APPROVE },
            expects: &[
                "SessionStart",
                "TurnStarted",
                "PreToolUse",
                "PermissionRequest",
                "PermissionResult",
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
                "TurnStarted",
                "PreToolUse",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "cancel",
            shape: Shape::Cancel,
            surface: Surface::Tui { row: &TUI },
            expects: &["SessionStart", "TurnStarted", "Interrupt", "SessionEnd"],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "model-error",
            shape: Shape::ModelError,
            surface: Surface::Headless,
            expects: &["SessionStart", "TurnStarted", "StopFailure"],
            turn: Turn::PROFILE,
        },
    ],
    script_vars: &[],
    not_yet: &[],
    event_name: hook_event_name,
    not_yet_fields: &[],
    not_yet_literals: &[],
    children_inherit_cwd: false,
    result_unseen: false,
    live: None,
    daemon: None,
    server_stop: None,
    turn_exits: &[],
};
