# Pixtuoid Changelog

## [Your Terminal's PATH] - {PR_MERGE_DATE}

- **Manage Sources** — a connect finds the agent CLIs your terminal finds.
- **Manage Sources** — with a pixtuoid later than 0.24.0, a connect says what is still yours to do, such as trusting Codex's hooks.
- **Manage Sources** — "Pixtuoid not found" can try again.
- **Manage Sources** — with a pixtuoid later than 0.24.0, a connected CLI you have since uninstalled can be disconnected.
- **Manage Sources** — a CLI that isn't detected no longer offers a connect.

## [Failures Say Why] - 2026-11-15

- **Manage Sources** — a failed connect or disconnect shows its reason, not a bare "failed".
- **Manage Sources** — output this version can't read is an error, never a wrong list.
- **Manage Sources** — disconnecting removes the hooks or plugin pixtuoid installed for that CLI.
- **Start Floating Window** — waits until the window opens, and shows why when it can't (a config error, no GPU adapter).
- **Start Floating Window** — needs pixtuoid 0.23.0 or later, and says so on an older one.

## [Initial Version] - 2026-07-22

- **Manage Sources** — list every agent CLI Pixtuoid knows about and connect/disconnect each one (over `pixtuoid sources --json` + `pixtuoid connect|disconnect`).
- **Start Floating Window** — open the Pixtuoid floating desktop window.
- Auto-detects the `pixtuoid` binary (login-shell PATH → Homebrew / Cargo / `~/.local/bin`), with a binary-path preference override.
