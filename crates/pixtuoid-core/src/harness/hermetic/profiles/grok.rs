//! grok's `NN-*.md` cites are the user guide 2.0.31 unpacks into
//! `$GROK_HOME/docs/user-guide/`; a `crates/` cite is `xai-org/grok-build` at
//! the ref the cite names.

use crate::harness::plan::Placeholder;
use std::borrow::Cow;

use serde_json::Value;

use super::{AIMOCK_V1, SECOND_TURN};
use crate::harness::hermetic::{
    ConfigFile, HostConfig, Package, PerOs, Profile, Scenario, Second, Shape, Surface, Turn, tui,
};

/// grok's TUI. Its default mode asks before a shell command off the read-only
/// list (`22-permissions-and-safety.md:35`, `:185-211`).
const TUI: tui::Tui = tui::Tui {
    args: &["--permission-mode", "default"],
    composer: tui::Composer {
        marker: "  │ ❯",
        border: tui::Border::Rule {
            glyph: '─',
            corners: Some(('╭', '╮')),
        },
    },
    gates: &[tui::Gate {
        shows: "No, reject (type to add feedback)",
        keys: &[tui::Key::Text("4")],
        dwell: std::time::Duration::ZERO,
    }],
    cancel: &[],
    // `/exit` is `/quit`'s alias (`04-slash-commands.md:75-77`).
    quit: &[tui::Key::Text("/exit"), tui::Key::Enter],
    // It clears the alternate screen and paints nothing more (`hermetic.yml`'s
    // Windows leg, run 39177894288's `grok/permission/tui.log`).
    conpty: tui::ConPty::PaintsNothing,
};

/// [`TUI`] letting the turn start its subagent, then answering "Yes, proceed" to
/// that subagent's own question, whose dialog names it
/// (<https://github.com/xai-org/grok-build/blob/2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8/crates/codegen/xai-grok-pager/src/app/acp_handler/permissions.rs#L175-L190>).
const TUI_APPROVE: tui::Tui = tui::Tui {
    gates: &[
        tui::Gate {
            shows: "Yes, start this subagent",
            keys: &[tui::Key::Text("2")],
            dwell: std::time::Duration::ZERO,
        },
        tui::Gate {
            shows: "(general-purpose):",
            keys: &[tui::Key::Text("2")],
            dwell: std::time::Duration::ZERO,
        },
    ],
    ..TUI
};

/// The registration a grok payload's `hookEventName` answers to: the wire
/// spells each key in snake_case (`10-hooks.md:797`).
fn event(v: &Value) -> Option<Cow<'_, str>> {
    let wire = v.get(crate::source::grok::HOOK_EVENT_NAME)?.as_str()?;
    let key = wire
        .split('_')
        .flat_map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|c| c.to_ascii_uppercase())
                .into_iter()
                .chain(chars)
        })
        .collect();
    Some(Cow::Owned(key))
}

pub(crate) const PROFILE: Profile = Profile {
    source: crate::source::grok::SOURCE_NAME,
    // The unified build, the one the docs install
    // (https://docs.grok.com/build/overview, https://x.ai/cli/unified/install.sh).
    package: Package::VersionPointer {
        base: "https://x.ai/cli/unified",
        pointer: PerOs {
            unix: "latest",
            windows: "latest-windows",
        },
        // `install.sh:179`'s `${os}-${arch}`, and `install.ps1:123-127`'s.
        objects: &[
            ("macos", "aarch64", "agent-host-{version}-macos-aarch64"),
            ("macos", "x86_64", "agent-host-{version}-macos-x86_64"),
            ("linux", "x86_64", "agent-host-{version}-linux-x86_64"),
            ("linux", "aarch64", "agent-host-{version}-linux-aarch64"),
            (
                "windows",
                "x86_64",
                "agent-host-{version}-windows-x86_64.exe",
            ),
            (
                "windows",
                "aarch64",
                "agent-host-{version}-windows-aarch64.exe",
            ),
        ],
    },
    plugin_types: &[],
    // A headless run refuses a tool call that needs approval unless it
    // always-approves (`14-headless-mode.md:23`, `22-permissions-and-safety.md:21-24`).
    invocation: &[
        "grok",
        "--always-approve",
        "-p",
        Placeholder::Prompt.as_str(),
    ],
    second_turn: None,
    // What upstream's own run against a mock server sets: every service
    // URL on it, and the telemetry, feedback, update and unscripted
    // side-request switches (at `37949780c144e37df692e3d669051a21fec24f20`:
    // `crates/codegen/xai-grok-test-support/src/sandbox.rs:275-288`, `:329-348`).
    env: &[
        ("XAI_API_KEY", "{key}"),
        ("GROK_XAI_API_BASE_URL", AIMOCK_V1),
        ("GROK_CLI_CHAT_PROXY_BASE_URL", AIMOCK_V1),
        ("GROK_MODELS_BASE_URL", AIMOCK_V1),
        ("GROK_FEEDBACK_BASE_URL", AIMOCK_V1),
        ("GROK_TRACE_UPLOAD_URL", AIMOCK_V1),
        ("GROK_MANAGED_CONFIG_URL", AIMOCK_V1),
        ("GROK_CODE_WEB_URL", AIMOCK_V1),
        ("GROK_CONVERSATIONS_BASE_URL", AIMOCK_V1),
        ("GROK_TELEMETRY_ENABLED", "false"),
        ("GROK_TELEMETRY_MIXPANEL_ENABLED", "false"),
        ("GROK_TELEMETRY_MIXPANEL_TOKEN", ""),
        ("GROK_TELEMETRY_EVENTS_URL", ""),
        ("GROK_TELEMETRY_EVENTS_API_KEY", ""),
        ("GROK_TELEMETRY_TRACE_UPLOAD", "false"),
        ("GROK_FEEDBACK_ENABLED", "false"),
        ("GROK_TRACE_UPLOAD", "false"),
        ("GROK_INSTRUMENTATION", "disabled"),
        ("OTEL_SDK_DISABLED", "true"),
        ("DISABLE_TELEMETRY", "1"),
        ("GROK_DISABLE_AUTOUPDATER", "1"),
        ("GROK_PROMPT_SUGGESTIONS", "false"),
        ("GROK_TURN_SUMMARY", "0"),
    ],
    homes: &[],
    // Its system config, and the Claude Code managed settings it imports (at
    // `37949780c144e37df692e3d669051a21fec24f20`:
    // `crates/codegen/xai-grok-config/src/paths.rs:5-9`, `:23-29`): none
    // on Windows, where every home path is std's, which reads USERPROFILE
    // (at the same ref: `crates/codegen/xai-dirs/src/lib.rs:32-36`).
    system_config: PerOs {
        unix: &[
            HostConfig::Path("/etc/grok"),
            HostConfig::Path("/Library/Application Support/ClaudeCode/managed-settings.json"),
            HostConfig::Path("/etc/claude-code/managed-settings.json"),
        ],
        windows: &[],
    },
    // Instructions, rules and project config stop at the git work tree (at
    // `37949780c144e37df692e3d669051a21fec24f20`:
    // `crates/codegen/xai-grok-agent/src/repo.rs:23-52`), which the
    // recorder's `git init` makes the workspace.
    ancestor_config: &[],
    // The TUI asks to trust a folder its home's trust store does not name, and
    // a project's hooks run only in a trusted one, headless too (`10-hooks.md:86`).
    // The store keys a folder on the git root's realpath (at
    // `2bdd1d6a6369de0e8c68132ea4539e9abd9e14a8`:
    // `crates/codegen/xai-grok-permission-rules/src/trust.rs:7-12`, `:389-397`, `:447-450`).
    config: &[ConfigFile {
        home: "GROK_HOME",
        path: "trusted_folders.toml",
        template: "[folders.'{workspace}']\ntrusted = true\n",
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
        // A tool that fails to dispatch fires PostToolUseFailure, a built-in's
        // logical error PostToolUse (`10-hooks.md:588`): a call to a server
        // that doesn't exist fails to dispatch.
        Scenario {
            name: "tool-error",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUseFailure",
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
                "SubagentStart",
                "PostToolUse",
                "SubagentStop",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        // The parent's turn ends while its background child works, an end that
        // must not walk the child out (grok's `child_end_inference`); the
        // child's finish wakes the parent (`20-background-tasks.md:27`) into a
        // turn no prompt hook starts. The child's reply is held past the minute the
        // settled parent waits before its `idle_prompt` (`10-hooks.md:700`).
        Scenario {
            name: "background-subagent",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "PostToolUse",
                "SubagentStart",
                "Stop",
                "SubagentStop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        // The seed's SubagentStop hook blocks the child's first stop, so the
        // child runs another round in the same turn (`10-hooks.md:397`); grok
        // runs a trusted project's `.grok/hooks/*.json` (`:86`).
        Scenario {
            name: "subagent-stop-hook",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "SubagentStart",
                "PostToolUse",
                "SubagentStop",
                "Stop",
                "SessionEnd",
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
                "UserPromptSubmit",
                "PreToolUse",
                "Notification",
                "PermissionDenied",
                "StopCancelled",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        // It asks before it starts the subagent, then before the second of the
        // two calls the subagent makes at once; the root's session sends both
        // notices.
        Scenario {
            name: "subagent-permission",
            shape: Shape::ChildPermission,
            surface: Surface::Tui { row: &TUI_APPROVE },
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "Notification",
                "SubagentStart",
                "PostToolUse",
                "SubagentStop",
                "Stop",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "model-error",
            shape: Shape::ModelError,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "Notification",
                "StopFailure",
                "SessionEnd",
            ],
            turn: Turn::PROFILE,
        },
        // A question headless cannot answer: it fires the `elicitation_dialog`
        // notification, and the call returns at once
        // (`grok/fixtures/ask-user-hermetic`).
        Scenario {
            name: "ask-user",
            shape: Shape::Permission,
            surface: Surface::Headless,
            expects: &[
                "SessionStart",
                "UserPromptSubmit",
                "PreToolUse",
                "Notification",
                "PostToolUse",
                "Stop",
                "SessionEnd",
            ],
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
    ],
    script_vars: &[],
    not_yet: &[],
    event_name: event,
    not_yet_fields: &[],
    not_yet_literals: &[],
    children_inherit_cwd: false,
    result_unseen: false,
    live: None,
    daemon: None,
    server_stop: None,
    turn_exits: None,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grok_event_is_the_registration_key_its_wire_name_spells() {
        // A key `GROK_EVENTS` adds maps with no edit here, so a run that fires
        // it reads Stale.
        for (wire, key) in [
            ("session_start", "SessionStart"),
            ("post_tool_use_failure", "PostToolUseFailure"),
            ("a_new_hook", "ANewHook"),
        ] {
            let v = serde_json::json!({ "hookEventName": wire });
            assert_eq!(event(&v).as_deref(), Some(key));
        }
        assert_eq!(event(&serde_json::json!({})), None);
    }
}
