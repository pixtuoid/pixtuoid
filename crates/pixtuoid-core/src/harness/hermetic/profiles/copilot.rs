//! copilot is closed source: its cites are its docs.github.com pages and
//! `github/copilot-cli` issues, live pages with no versioned form, and the
//! `@github/copilot-<platform>` binaries, at the version each binary cite names.

use crate::harness::hermetic::{
    ConfigFile, HostConfig, Package, PerOs, Profile, Scenario, Second, Shape, Surface, Turn, tui,
};
use crate::harness::host::Hive;
use crate::harness::plan::Placeholder;

/// copilot's TUI, which asks before a shell call
/// (`crates/pixtuoid-core/tests/sources/copilot/screens/gate.txt`).
const TUI: tui::Tui = tui::Tui {
    args: &[],
    composer: tui::Composer {
        marker: "❯",
        border: tui::Border::Rules { glyph: '─' },
    },
    gates: &[GATE],
    // Esc: "Press twice to interrupt the running turn"
    // (https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference#global-shortcuts-in-the-interactive-interface).
    cancel: &[tui::Key::Esc, tui::Key::Esc],
    quit: &[tui::Key::Text("/exit"), tui::Key::Enter],
    conpty: tui::ConPty::Unverified,
};

/// The dialog a shell call raises, answered "No, and tell Copilot what to do
/// differently (Esc to stop)" (`copilot/screens/gate.txt`).
const GATE: tui::Gate = tui::Gate {
    shows: "Do you want to run this command?",
    keys: &[tui::Key::Esc],
    dwell: std::time::Duration::ZERO,
};

/// [`TUI`] answering its dialog "Yes", the choice it opens on.
const TUI_APPROVE: tui::Tui = tui::Tui {
    gates: &[tui::Gate {
        keys: &[tui::Key::Enter],
        ..GATE
    }],
    ..TUI
};

const TUI_ASK: tui::Tui = tui::Tui {
    gates: &[tui::Gate {
        shows: "Copilot needs information.",
        keys: &[tui::Key::Enter],
        dwell: std::time::Duration::ZERO,
    }],
    ..TUI
};

pub(crate) const PROFILE: Profile = Profile {
    source: crate::source::copilot::SOURCE_NAME,
    package: Package::Npm("@github/copilot"),
    plugin_types: &[],
    invocation: &["copilot", "-p", Placeholder::Prompt.as_str()],
    // `--resume` takes a session ID
    // (https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference#command-line-options).
    second_turn: Some(&[
        "copilot",
        "--resume",
        Placeholder::Session.as_str(),
        "-p",
        Placeholder::Prompt.as_str(),
    ]),
    env: &[
        // GitHub's servers kept out
        // (https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-llm-models#running-in-offline-mode).
        ("COPILOT_OFFLINE", "true"),
        // The model `providers.json` declares, spelled as `--model` takes it
        // (https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference#providersjson,
        // https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference#supported-models).
        ("COPILOT_MODEL", "{provider}/gpt-4.1"),
    ],
    homes: &[],
    // Managed settings and the policy directory, and on Windows the
    // registry policy beside them: each a string of its 1.0.98 binary.
    system_config: PerOs {
        unix: &[
            HostConfig::Path("/Library/Application Support/GitHubCopilot/managed-settings.json"),
            HostConfig::Path("/etc/github-copilot/managed-settings.json"),
            HostConfig::Path("/etc/github-copilot/policy.d"),
        ],
        windows: &[
            HostConfig::Registry {
                hive: Hive::Hklm,
                sub: r"SOFTWARE\Policies\GitHubCopilot",
            },
            HostConfig::Registry {
                hive: Hive::Hklm,
                sub: r"Software\Policies\GitHub\Copilot",
            },
            HostConfig::Path(r"{FOLDERID_ProgramData}\GitHub\Copilot\policy.d"),
        ],
    },
    // Instructions stop at the repository root
    // (https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-custom-instructions#types-of-custom-instructions),
    // which the recorder's `git init` makes the workspace.
    ancestor_config: &[],
    config: &[
        // The TUI asks to trust its folder at boot unless the Copilot home's
        // `config.json` lists it in `trustedFolders`
        // (https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference#configjson).
        ConfigFile {
            home: "COPILOT_HOME",
            path: "config.json",
            template: "{\"trustedFolders\": [\"{workspace_slashed}\"]}\n",
        },
        // The scripted model as a BYOK provider, in the file upstream documents;
        // it calls the `COPILOT_PROVIDER_*` variables legacy
        // (https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-config-dir-reference#providersjson).
        ConfigFile {
            home: "COPILOT_HOME",
            path: "providers.json",
            template: r#"{
  "providers": [{ "name": "{provider}", "baseUrl": "http://127.0.0.1:{port}/v1", "apiKey": "{key}" }],
  "models": [{ "id": "gpt-4.1", "provider": "{provider}" }]
}
"#,
        },
    ],
    scenarios: &[
        Scenario {
            name: "tool-run",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "resume",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[],
            turn: Turn {
                second: Some(Second::Prompt("Say done.")),
                ..Turn::PROFILE
            },
        },
        Scenario {
            name: "move",
            shape: Shape::ToolRun,
            surface: Surface::Tui { row: &TUI },
            expects: &[],
            turn: Turn {
                second: Some(Second::Prompt("/cd moved")),
                seed: Some("move"),
                ..Turn::PROFILE
            },
        },
        Scenario {
            name: "effort",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[],
            // The level each of its calls runs at
            // (https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference#command-line-options).
            turn: Turn {
                args: &["--reasoning-effort", "high"],
                ..Turn::PROFILE
            },
        },
        Scenario {
            name: "autopilot",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &[],
            // `--autopilot` works until the `task_complete` tool is called
            // (https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference#command-line-options),
            // a tool plain `-p` does not offer.
            turn: Turn {
                args: &["--autopilot"],
                ..Turn::PROFILE
            },
        },
        Scenario {
            name: "permission",
            shape: Shape::Permission,
            surface: Surface::Headless,
            expects: &[],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "esc-refusal",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI },
            expects: &[],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "approve",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_APPROVE },
            expects: &[],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "cancel",
            shape: Shape::Cancel,
            surface: Surface::Tui { row: &TUI },
            expects: &[],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "ask",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_ASK },
            expects: &[],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "subagent",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: &[],
            turn: Turn::PROFILE,
        },
        // The dispatch returns as its child starts, so only the child's own
        // `subagent.completed` ends it.
        Scenario {
            name: "background-subagent",
            shape: Shape::NestedSubagent,
            surface: Surface::Headless,
            expects: &[],
            turn: Turn::PROFILE,
        },
        // The seed's `subagentStop` hook blocks the child's first stop, which
        // keeps it running
        // (https://docs.github.com/en/copilot/reference/hooks-reference#agentstop--subagentstop-decision-control).
        Scenario {
            name: "subagent-stop-hook",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: &[],
            turn: Turn {
                seed: Some("subagent-stop-hook"),
                ..Turn::PROFILE
            },
        },
        Scenario {
            name: "child-error",
            shape: Shape::ChildError,
            surface: Surface::Headless,
            expects: &[],
            turn: Turn::PROFILE,
        },
    ],
    // The shell tool is `bash` or `powershell`
    // (https://docs.github.com/en/copilot/reference/copilot-cli-reference/cli-command-reference#shell-tools),
    // `powershell` on Windows (https://github.com/github/copilot-cli/issues/4594,
    // https://github.com/github/copilot-cli/issues/4719).
    script_vars: &[(
        Placeholder::ShellTool.as_str(),
        PerOs {
            unix: "bash",
            windows: "powershell",
        },
    )],
    not_yet: &[],
    event_name: |_| None,
    not_yet_fields: &[],
    // A plan's approval, which no shape scripts.
    not_yet_literals: &["exit_plan_mode"],
    // A `subagent.started` child runs in-process, in the parent's transcript,
    // and no event of it names a cwd.
    children_inherit_cwd: true,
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
    fn copilots_model_names_a_model_its_providers_json_declares() {
        let model = PROFILE
            .env
            .iter()
            .find_map(|(k, v)| (*k == "COPILOT_MODEL").then_some(*v))
            .expect("a COPILOT_MODEL");
        let (provider, id) = model.split_once('/').expect("provider/model");
        let file = PROFILE
            .config
            .iter()
            .find(|c| c.path == "providers.json")
            .expect("a providers.json");
        let config: serde_json::Value = serde_json::from_str(file.template).expect("plain JSON");
        let any = |key: &str, want: &dyn Fn(&serde_json::Value) -> bool| {
            config[key]
                .as_array()
                .unwrap_or_else(|| panic!("no {key} array"))
                .iter()
                .any(want)
        };
        assert!(
            any("providers", &|p| p["name"] == provider),
            "no provider named {provider}"
        );
        assert!(
            any("models", &|m| m["id"] == id && m["provider"] == provider),
            "{model} is not among the models"
        );
    }
}
