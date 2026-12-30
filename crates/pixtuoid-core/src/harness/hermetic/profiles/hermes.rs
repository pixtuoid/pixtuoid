//! hermes's cites are `NousResearch/hermes-agent` at `v0.22.5`.

use super::hook_event_name;
use crate::harness::hermetic::{
    ConfigFile, HostConfig, Package, PerOs, Profile, Scenario, Shape, Surface, Turn, tui,
};
use crate::harness::plan::Placeholder;

/// hermes's classic REPL, where a dangerous terminal command waits on the
/// user.
const TUI: tui::Tui = tui::Tui {
    args: &["--cli", "chat"],
    composer: tui::Composer {
        marker: "❯",
        border: tui::Border::Rules { glyph: '─' },
    },
    gates: &[tui::Gate {
        shows: "Dangerous Command",
        // A digit picks its choice, "4. Deny" here
        // (`hermes_cli/cli_modal_mixin.py:1120`, `hermes_cli/cli_tui_mixin.py:2043`).
        keys: &[tui::Key::Text("4")],
        dwell: std::time::Duration::ZERO,
    }],
    cancel: &[],
    quit: &[tui::Key::Text("/exit"), tui::Key::Enter],
    conpty: tui::ConPty::Renders,
};

/// Enter locks the choice, and the last lock submits
/// (`hermes_cli/cli_modal_mixin.py:1076-1091` at v1.1.1).
const TUI_ASK: tui::Tui = tui::Tui {
    gates: &[tui::Gate {
        shows: "Other (type your answer)",
        keys: &[tui::Key::Enter],
        dwell: std::time::Duration::ZERO,
    }],
    ..TUI
};

pub(crate) const PROFILE: Profile = Profile {
    source: crate::source::hermes::SOURCE_NAME,
    // Its build refuses a wheel (`setup.py:37`), so no index carries a
    // current release; a source checkout tracks the latest `vX.Y.Z` tag
    // (`website/docs/getting-started/updating.md:33-36`). Its installer
    // would rewrite the operator's shell rc files and run `sudo -n -v`
    // (`scripts/install.sh:1032`, `:1076-1090`).
    package: Package::UvLocked("NousResearch/hermes-agent"),
    plugin_types: &[],
    // `-z` is one turn that approves every tool (`hermes_cli/gateway_chat_view.py:52`, `:307`).
    invocation: &["hermes", "-z", Placeholder::Prompt.as_str()],
    second_turn: None,
    env: &[],
    // The managed scope, which otherwise is `/etc/hermes`
    // (`hermes_cli/managed_scope.py:31`, `:45-59`).
    homes: &["HERMES_MANAGED_DIR"],
    // Read there whatever the managed scope is (`hermes_cli/image_provenance.py:16`).
    system_config: PerOs {
        unix: &[HostConfig::Path("/etc/hermes")],
        windows: &[],
    },
    // Context files stop at the git root (`agent/prompt_builder.py:141`,
    // `:1618-1620`), which the recorder's `git init` makes the workspace.
    ancestor_config: &[],
    // `manual` approvals ask the user where the default asks an LLM guardian
    // (`tests/e2e/core/security/test_approval_boundary.py:18`), and an answered
    // shared-metrics offer, one at upstream's `OFFER_VERSION`, never opens before
    // a chat (`hermes_cli/observability/shared_metrics_consent.py:54`, `:57-71`).
    // At v1.0.8, `allow_lazy_installs` keeps out the default plugins, which a live
    // catalog names and no pin holds (`hermes_cli/default_plugins.py:830-831`,
    // `hermes_cli/plugin_catalog.py:47-50`), and `check` the remote lookup that
    // `--version` waits for (`hermes_cli/source_check.py:656-659`).
    config: &[ConfigFile {
        home: "HERMES_HOME",
        path: "config.yaml",
        template: r#"model:
  default: hermetic
  provider: custom
  base_url: http://127.0.0.1:{port}/v1
  api_key: "{key}"
approvals:
  mode: manual
telemetry:
  shared_metrics:
    enabled: false
    offer_version: 2
security:
  allow_lazy_installs: false
updates:
  check: false
"#,
    }],
    scenarios: &[
        Scenario {
            name: "tool-run",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            // No `on_session_finalize`: a one-shot never closes its session, and
            // the gateway's stop finalizes only a turn still running
            // (`gateway/run_shutdown.py:1173-1180`, `:1949-1960`), so its
            // session ends with the gateway's pid.
            expects: &[
                "on_session_start",
                "pre_tool_call",
                "post_tool_call",
                "on_session_end",
            ],
            turn: Turn::PROFILE,
        },
        // A one-shot joins its children before the dispatch returns; an
        // interactive session's dispatch returns at once and its children run
        // on (`tools/delegate_tool_dispatch.py:295-311`, `run_agent.py:1399-1402`
        // at v0.23.3).
        Scenario {
            name: "subagent",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: &[
                "on_session_start",
                "pre_tool_call",
                "subagent_start",
                "post_tool_call",
                "on_session_end",
                "subagent_stop",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "permission",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI },
            expects: &[
                "on_session_start",
                "pre_tool_call",
                "on_human_input_request",
                "on_human_input_resolved",
                "post_tool_call",
                "on_session_end",
                "on_session_finalize",
            ],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "ask",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_ASK },
            expects: &[
                "on_session_start",
                "pre_tool_call",
                "on_human_input_request",
                "on_human_input_resolved",
                "post_tool_call",
                "on_session_end",
                "on_session_finalize",
            ],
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
    // Every turn runs in a gateway the CLI starts and leaves up
    // (`hermes_cli/main.py:2870-2875`, `hermes_cli/gateway_runtime_start.py:35-80`).
    server_stop: Some(&["hermes", "gateway", "stop"]),
    turn_exits: &[],
};
