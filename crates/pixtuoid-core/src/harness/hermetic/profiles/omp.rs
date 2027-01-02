//! omp's cites are `can1357/oh-my-pi` at `v18.12.1`, `src/` its
//! `packages/coding-agent/src/`.

use super::type_field;
use crate::harness::hermetic::{
    ConfigFile, Latest, Package, PerOs, Profile, Scenario, Second, Shape, Surface, Turn, tui,
};
use crate::harness::plan::Placeholder;

const TUI: tui::Tui = tui::Tui {
    args: &[],
    composer: tui::Composer {
        marker: "╰─",
        border: tui::Border::Nothing,
    },
    gates: &[],
    cancel: &[],
    // `src/slash-commands/builtin-lifecycle.ts:835-839`.
    quit: &[tui::Key::Text("/exit"), tui::Key::Enter],
    conpty: tui::ConPty::Renders,
};

/// The approval dialog showing `shows` in its title, which names its tool
/// (`src/tools/approval.ts:699` at `v19.1.0`), answered Approve, the choice
/// it highlights on mount, with Enter
/// (`packages/tui/src/overlays/approval-dialog.ts:1-17` at `v18.13.1`).
const fn approve(shows: &'static str) -> tui::Gate {
    tui::Gate {
        shows,
        keys: &[tui::Key::Enter],
        // `APPROVE_ARM_MS`, which Enter is ignored for after mount (`:44`).
        dwell: std::time::Duration::from_millis(500),
    }
}

/// [`TUI`] approving its turn's one dialog, whatever its tool.
const TUI_APPROVE: tui::Tui = tui::Tui {
    gates: &[approve("Allow tool:")],
    ..TUI
};

/// [`TUI`] approving a bash call, then the edit tool's dialog that call's
/// patch raises.
const TUI_RE_ASK: tui::Tui = tui::Tui {
    gates: &[approve("Allow tool: bash"), approve("Allow tool: edit")],
    ..TUI
};

/// [`TUI`] approving an eval call, then the bash call its cell makes.
const TUI_NESTED: tui::Tui = tui::Tui {
    gates: &[approve("Allow tool: eval"), approve("Allow tool: bash")],
    ..TUI
};

/// [`TUI`] submitting the `ask` tool's one-field form as preselected: Enter
/// picks the focused radio and, with no next field, submits
/// (`packages/tui/src/html-form/dialog.ts:442-443`, `:727-731`, `:1430-1434` at
/// `v19.1.0`).
const TUI_ASK: tui::Tui = tui::Tui {
    gates: &[tui::Gate {
        // The row the form always draws (`:158`, `:1830-1835`), which no
        // startup tip holds (`packages/coding-agent/src/ui/welcome/tips.txt` at
        // `v19.3.0`).
        shows: "Submit",
        keys: &[tui::Key::Enter],
        dwell: std::time::Duration::ZERO,
    }],
    ..TUI
};

/// [`TUI`] dismissing the review its turn's plan opens: Esc cancels it
/// (`packages/coding-agent/src/ui/overlays/panels/plan-review-model.ts:850` at
/// `v19.8.14`).
const TUI_PLAN: tui::Tui = tui::Tui {
    gates: &[tui::Gate {
        shows: "Approve and execute",
        keys: &[tui::Key::Esc],
        dwell: std::time::Duration::ZERO,
    }],
    ..TUI
};

/// The model both turns run, `models.yml`'s one.
const MODEL: &str = "{provider}/gpt-4.1";

pub(crate) const PROFILE: Profile = Profile {
    source: crate::source::omp::SOURCE_NAME,
    // The release's own binaries: the npm package runs only under Bun (its
    // `engines`), and `scripts/install.sh` fetches from build.stencil.so
    // and runs `omp --version` under the operator's home (`:21`, `:331`).
    package: Package::GithubRelease {
        repo: "can1357/oh-my-pi",
        // `scripts/ci-build-upload.ts:39-48`, glibc's on Linux.
        assets: &[
            ("macos", "aarch64", "omp-darwin-arm64"),
            ("macos", "x86_64", "omp-darwin-x64"),
            ("linux", "aarch64", "omp-linux-arm64"),
            ("linux", "x86_64", "omp-linux-x64"),
            ("windows", "aarch64", "omp-windows-arm64.exe"),
            ("windows", "x86_64", "omp-windows-x64.exe"),
        ],
        sums: "SHA256SUMS.txt",
        // Its installers ask build.stencil.so for each target's latest
        // (`scripts/install.sh:296`, `scripts/install.ps1:301` at v19.2.0),
        // never these releases.
        latest: Latest::Marked,
    },
    plugin_types: &["@oh-my-pi/pi-coding-agent"],
    invocation: &["omp", "-p", "--model", MODEL, Placeholder::Prompt.as_str()],
    // `--resume` opens the session whose file name the session key prefixes,
    // in any case (`src/session/session-listing.ts:980-987` at `v18.13.1`).
    second_turn: Some(&[
        "omp",
        "--resume",
        Placeholder::Session.as_str(),
        "-p",
        "--model",
        MODEL,
        Placeholder::Prompt.as_str(),
    ]),
    // The auto-QA report posts to qa.omp.sh (`src/tools/settings.ts:962-978`).
    env: &[("PI_AUTO_QA", "0")],
    homes: &[],
    system_config: PerOs {
        unix: &[],
        windows: &[],
    },
    // Context files stop at the git root when the workspace is outside the
    // home (`src/discovery/helpers.ts:721-735`), and the recorder's
    // `git init` makes the workspace that root; Cline's rules don't stop
    // (`src/discovery/cline.ts:19-35`).
    ancestor_config: &[".clinerules"],
    config: &[
        // A reasoning model on an untyped loopback provider learns its thinking
        // dialect from probe requests no script answers, unless `compat` names
        // one (`docs/models.md:238-249` at `v19.6.0`); `openai` is the one omp
        // defaults to (`:1238`).
        ConfigFile {
            home: "PI_CODING_AGENT_DIR",
            path: "models.yml",
            template: r#"providers:
  {provider}:
    baseUrl: http://127.0.0.1:{port}/v1
    apiKey: "{key}"
    api: openai-completions
    models:
      - id: gpt-4.1
        reasoning: true
        compat:
          thinkingFormat: openai
"#,
        },
        // A headless prompt is refused, and `always-ask` prompts for every
        // tool but a read (`docs/approval-mode.md:18-24`), so only the spawn
        // is allowed. The TUI would open on a setup wizard and fetch the
        // latest release (`src/main.ts:240-254`, `:668-679`).
        ConfigFile {
            home: "PI_CODING_AGENT_DIR",
            path: "config.yml",
            template: r#"tools:
  approvalMode: always-ask
  approval:
    task: allow
startup:
  setupWizard: false
  checkUpdate: false
"#,
        },
    ],
    scenarios: &[
        Scenario {
            name: "tool-run",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &["session_start", "agent_start", "session_shutdown"],
            turn: Turn::PROFILE,
        },
        Scenario {
            name: "permission",
            shape: Shape::Permission,
            surface: Surface::Headless,
            expects: &["session_start", "agent_start", "session_shutdown"],
            turn: Turn::PROFILE,
        },
        // A TUI session's first prompt asks the model for a carded title, and
        // its turn's end for the user's next message; the TUI scripts decline
        // each at `v19.6.0`. The title's `<title/>` parses as none
        // (`src/utils/title-card.ts:113`, at `src/session/agent-session.ts:14074`),
        // so omp falls back to its title model (`:14084`, `:14134`, `:14144`),
        // whose prompt (`src/prompts/system/title-system.md:1`) the scripts'
        // reply answers, and asks for that title's card (`:14151`, `:14370-14371`),
        // declined as `<title>none</title>`
        // (`src/prompts/system/title-marker-instruction.md:1`, which
        // `src/utils/title-generator.ts:366` appends to the card's prompt); the
        // prediction as `NO_PREDICTION` (`src/session/composer-prediction.ts:9`).
        Scenario {
            name: "approve",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_APPROVE },
            expects: &["session_start", "agent_start", "session_shutdown"],
            turn: Turn::PROFILE,
        },
        // bash hands a Codex-style `apply_patch` to the edit tool under its
        // own call id, through that tool's own approval, when no such program
        // is on PATH (`src/tools/bash.ts:1893-1903` at `v19.1.0`): one call
        // waits twice. The edit tool takes that wire name only in its
        // apply-patch mode (`docs/tools/edit.md:28` at `v19.1.0`), which the
        // seed's project config selects.
        Scenario {
            name: "re-ask",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_RE_ASK },
            expects: &["session_start", "agent_start", "session_shutdown"],
            turn: Turn {
                seed: Some("re-ask"),
                ..Turn::PROFILE
            },
        },
        // An eval cell's tool call waits on its own approval, naming the eval
        // call that dispatched it (`docs/tools/eval.md:160`,
        // `src/extensibility/extensions/wrapper.ts:416-418` at `v19.1.0`).
        Scenario {
            name: "nested-approve",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_NESTED },
            expects: &["session_start", "agent_start", "session_shutdown"],
            turn: Turn::PROFILE,
        },
        // omp's question is a tool the model calls, which only a UI answers
        // (`docs/tools/ask.md:39-40` at `v19.3.0`).
        Scenario {
            name: "ask",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_ASK },
            expects: &["session_start", "agent_start", "session_shutdown"],
            turn: Turn::PROFILE,
        },
        // The seed's `plan.defaultOnStartup` opens the session in plan mode, whose
        // turn ends by `propose`, a command its `bash` runs
        // (`packages/coding-agent/src/prompts/system/plan-mode-active.md:7` at
        // `v19.8.14`).
        Scenario {
            name: "plan-review",
            shape: Shape::Permission,
            surface: Surface::Tui { row: &TUI_PLAN },
            expects: &[
                "session_start",
                "agent_start",
                "plan_review_requested",
                "plan_review_resolved",
                "session_shutdown",
            ],
            turn: Turn {
                seed: Some("plan-review"),
                ..Turn::PROFILE
            },
        },
        Scenario {
            name: "resume",
            shape: Shape::ToolRun,
            surface: Surface::Headless,
            expects: &["session_start", "agent_start", "session_shutdown"],
            turn: Turn {
                second: Some(Second::Prompt("Say done.")),
                ..Turn::PROFILE
            },
        },
        // Before a task's child runs, omp has the model judge how open-ended
        // its solution space is, which its script answers
        // (`src/auto-thinking/classifier.ts:2-6`,
        // `src/prompts/judge/auto-thinking.json:20-21` at `v19.1.0`). The task
        // returns once its child is spawned, and `-p` waits for the child, then
        // hands its result to the parent as a new message, which the script
        // answers (`src/task/index.ts:1238-1245`,
        // `src/prompts/tools/task-spawn-feedback.md:5`, `src/modes/print-mode.ts:647-655`,
        // `src/prompts/tools/async-result.md:4` at `v19.6.0`).
        Scenario {
            name: "subagent",
            shape: Shape::Subagent,
            surface: Surface::Headless,
            expects: &["session_start", "agent_start", "session_shutdown"],
            turn: Turn::PROFILE,
        },
        // `/new` is a TUI builtin, which `-p` never runs
        // (`src/slash-commands/builtin-lifecycle.ts:159-167`,
        // `src/session/agent-session.ts:7574-7596`); its switch names the
        // session it leaves (`:10250-10255`).
        Scenario {
            name: "new-session",
            shape: Shape::Succession,
            surface: Surface::Tui { row: &TUI },
            expects: &["session_start", "session_switch", "session_shutdown"],
            turn: Turn {
                prompt: Some("/new"),
                ..Turn::PROFILE
            },
        },
        // `/move`, a TUI builtin too (`src/slash-commands/builtin-lifecycle.ts:895-923`
        // at `v19.9.0`). Its seed is the folder the session moves to.
        Scenario {
            name: "move",
            shape: Shape::ToolRun,
            surface: Surface::Tui { row: &TUI },
            expects: &["session_start", "agent_start", "session_shutdown"],
            turn: Turn {
                second: Some(Second::Prompt("/move moved")),
                seed: Some("move"),
                ..Turn::PROFILE
            },
        },
    ],
    script_vars: &[],
    not_yet: &["session_branch"],
    event_name: type_field,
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
    fn omps_model_is_the_one_its_models_yml_declares() {
        let (_, id) = MODEL.split_once('/').expect("provider/model");
        let file = (PROFILE.config.iter())
            .find(|c| c.path == "models.yml")
            .expect("a models.yml");
        let row = format!("- id: {id}\n");
        assert!(file.template.contains(&row), "no {row:?}");
    }
}
