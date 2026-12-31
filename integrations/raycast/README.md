# Pixtuoid for Raycast

Manage [Pixtuoid](https://github.com/pixtuoid/pixtuoid) without leaving Raycast.

This extension is a thin shell over the `pixtuoid` CLI's `--json` contract; it
does **not** bundle the binary.

## Commands

- **Manage Sources** — lists every agent CLI Pixtuoid knows about (Claude Code,
  Codex, Copilot, …) with its connection state, whether the CLI is
  detected on this machine, and any health warning. Press **Enter** to
  connect/disconnect the selected one (disconnect asks to confirm). For a
  CLI that isn't detected, the only change offered is a disconnect, while it is
  connected.
- **Start Floating Window** — launches `pixtuoid floating`, the always-on-top
  desktop office.

## Requirements

Install the `pixtuoid` binary by any route of its [install guide](https://pixtuoid.dev/#install).

The extension auto-detects it on your shell's `PATH`, then in the common
Homebrew / Cargo / `~/.local/bin` locations. If it lives elsewhere, set
**Pixtuoid Binary** in the extension preferences to its absolute path. Where a
connect runs an agent CLI's own command, Pixtuoid finds it in the same places.

## How it works

| Command               | CLI call                                      |
| --------------------- | --------------------------------------------- |
| Manage Sources (list) | `pixtuoid sources --json`                     |
| Connect / Disconnect  | `pixtuoid connect\|disconnect <id> --json`    |
| Start Floating Window | `pixtuoid floating --notify-ready` (detached) |

Connecting installs any hooks that CLI takes; disconnecting removes them. A Pixtuoid
office already running picks up the change on its next launch (the CLI is the
scriptable, persist-only twin of the in-app Sources panel).
