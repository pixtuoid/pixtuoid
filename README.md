<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/banner/banner-dark.svg" />
    <img alt="pixtuoid: a neon office sign, a cat asleep on it and a coworker holding a coffee" src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/banner/banner-light.svg" />
  </picture>
</p>

<!-- tagline:start · generated from Cargo.toml's `description` by `just gen-readme` — edit Cargo.toml, not this line -->
<p align="center">
  <samp>A cozy pixel office where your AI coding agents come to life.</samp>
</p>
<!-- tagline:end -->

<p align="center">
  <sub><samp><b>pix</b>el + <b>tu</b>i + (agent-)<b>oid</b></samp></sub>
</p>

<p align="center">
  <a href="https://github.com/pixtuoid/pixtuoid/releases"><img src="https://img.shields.io/github/v/release/pixtuoid/pixtuoid?label=version&style=flat-square" alt="Version" /></a>
<!-- agents-badge:start · generated from site/src/sources.json by `just gen-readme` — edit the JSON, not this badge -->
  <a href="https://pixtuoid.dev/#tools"><img src="https://img.shields.io/badge/agents%20supported-14-8957e5?style=flat-square" alt="Supported agents" /></a>
<!-- agents-badge:end -->
  <a href="https://github.com/pixtuoid/pixtuoid/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/pixtuoid/pixtuoid/ci.yml?style=flat-square&label=CI" alt="CI" /></a>
  <a href="https://github.com/pixtuoid/pixtuoid/actions/workflows/github-code-scanning/codeql"><img src="https://img.shields.io/github/actions/workflow/status/pixtuoid/pixtuoid/github-code-scanning/codeql?style=flat-square&label=CodeQL" alt="CodeQL" /></a>
  <a href="https://codecov.io/github/pixtuoid/pixtuoid"><img src="https://img.shields.io/codecov/c/github/pixtuoid/pixtuoid?style=flat-square&label=coverage" alt="Codecov" /></a>
  <a href="https://scorecard.dev/viewer/?uri=github.com/pixtuoid/pixtuoid"><img src="https://api.scorecard.dev/projects/github.com/pixtuoid/pixtuoid/badge?style=flat-square" alt="OpenSSF Scorecard" /></a>
  <a href="https://github.com/pixtuoid/pixtuoid/blob/HEAD/LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg?style=flat-square" alt="License" /></a>
</p>

<!-- media:demo:start · generated from scripts/media.json by `just gen-readme` — edit the JSON, not this block -->
<p align="center"><a href="https://pixtuoid.dev/"><img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/demo.gif" alt="pixtuoid.dev" width="768" /></a><br /><sub>Agents walk in, get to work and doze off as the day turns into a snowy night.</sub></p>
<!-- media:demo:end -->

<p align="center">
  <a href="https://pixtuoid.dev/"><img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/window.svg" alt="" width="20" height="20" align="top" />&nbsp;<strong>Live demo ↗</strong></a>
  &nbsp;·&nbsp; <a href="https://pixtuoid.dev/how-it-works/">How it works</a>
  &nbsp;·&nbsp; <a href="https://pixtuoid.dev/config/">Configuration</a>
  &nbsp;·&nbsp; <a href="https://pixtuoid.dev/contributing/">Contributing</a>
  &nbsp;·&nbsp; <a href="https://pixtuoid.dev/how-we-build/">How we build</a>
  &nbsp;·&nbsp; <a href="https://discord.gg/hCGX8WRggN">Discord</a>
</p>

<p align="center">
  <a href="https://buymeacoffee.com/IvanWng97">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/pixtuoid/pixtuoid/bmc-button/bmc-button-dark.svg" />
      <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/pixtuoid/pixtuoid/bmc-button/bmc-button-light.svg" />
      <img alt="Buy me a coffee, with the live supporter count" src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/bmc-button/bmc-button-light.svg" />
    </picture>
  </a>
</p>

## Why?

Running several coding agents means alt-tabbing between terminals to find out who's stuck, who's waiting on a permission prompt, and who finished ten minutes ago. **pixtuoid** puts them all in one tiny pixel-art office you can watch from above — every session is a character at a desk: typing while it works, raising a `?` when it needs you, dozing off when it's done.

A little bit *Black Mirror*, a little bit *The Sims* — and the most glanceable multi-agent dashboard you'll ever use.

## Quick Start

Pick one:

<!-- install:start · generated from site/src/install.json by `just gen-readme` — edit the JSON, not this block -->
**Homebrew** (Linux, macOS, or WSL2):

```bash
brew install pixtuoid
```

**npm** (macOS or Windows):

```bash
npm install -g pixtuoid
```
<!-- install:end -->

Then:

1. Run `pixtuoid`.
2. Press <kbd>s</kbd> and connect your agent CLI — pixtuoid sets it up for you, and `pixtuoid doctor` checks it if something's off.
3. Start that agent in another terminal and send it a prompt — a coworker walks in from the elevator within a second.

<kbd>Tab</kbd> agent dashboard · <kbd>t</kbd> themes, and the look where the terminal draws the cutaway · <kbd>m</kbd> sound · click a coworker to bring its terminal, or its session in the Claude desktop app, to the front · <kbd>?</kbd> every other key

**More ways to install** are on the **[install guide ↗](https://pixtuoid.dev/#install)**.

**Uninstalling?** First disconnect each agent CLI, in the Sources panel (<kbd>s</kbd>) or with `pixtuoid disconnect <ids>` (`pixtuoid sources` lists them), so none keeps calling the removed binary.

## Features

<!-- features:start · generated from site/src/features.json by `just gen-readme` — edit the JSON, not this table -->
| &nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp; | Feature | Description |
|---|---|---|
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/cutaway.svg" alt="" width="20" height="20"> | **Cutaway office** | Terminals that can show images (kitty, iTerm2, or SIXEL) can draw the cutaway, a detailed pixel view of the office; others get the classic look, drawn with text blocks |
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/multiagent.svg" alt="" width="20" height="20"> | **Multi-agent office** | Every agent session gets its own desk — when a floor fills up, a new floor opens automatically |
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/spaces.svg" alt="" width="20" height="20"> | **Office spaces** | Cubicles, a meeting lounge, and a pantry — the office is laid out in distinct furnished zones, not just a grid of identical desks |
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/walk.svg" alt="" width="16" height="24"> | **Animated characters** | Coworkers type, raise a `?` when they need you, nap under little z's, and walk between desks |
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/palette.svg" alt="" width="20" height="20"> | **Team palette** | Agents in the same working directory wear the same colors, so you can see who works together at a glance |
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/glow.svg" alt="" width="20" height="20"> | **Per-tool monitor glow** | Each desk's monitor glows in the color of the tool in use, so you can read the whole room at a glance |
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/tokens.svg" alt="" width="20" height="20"> | **Token meter** | Paper piles up on a desk as its session uses tokens, where its CLI reports them; hover for the total pixtuoid has counted |
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/tree.svg" alt="" width="20" height="20"> | **Agent tree dashboard** | Press Tab to see every agent: which CLI it runs and what it's doing |
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/pets.svg" alt="" width="20" height="20"> | **Office pets** | A cat or dog (one per floor) roams desks, pantry, sofas; sleeps near idle agents. Click to pet — pixel-art hearts float up |
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/vibes.svg" alt="" width="20" height="20"> | **Office vibes** | Day turns to night outside the windows, the weather changes, and each theme gives the office a new look |
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/note.svg" alt="" width="20" height="20"> | **Lofi soundtrack** | A lofi soundtrack, made entirely in code, follows the office's time, weather and activity; `m` mutes, `+`/`-` sets the volume |
| <img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/pix-icons/window.svg" alt="" width="20" height="20"> | **Floating desktop window** | `pixtuoid floating` opens the office in a frameless window, always on top except on Wayland — on your desktop, not just in your terminal |
<!-- features:end -->

<!-- media:looks-composite:start · generated from scripts/media.json by `just gen-readme` — edit the JSON, not this block -->
<p align="center"><img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/looks-composite.png" alt="" width="768" /><br /><sub>The same moment as the detailed cutaway (left) and the simpler classic look (right).</sub></p>
<!-- media:looks-composite:end -->

<p align="center">
  <a href="https://pixtuoid.dev/#showcase"><strong>▶ See every feature live — floors, themes, weather, pets, the office tour →</strong></a>
</p>

## Supported Tools

<!-- tools:start · generated from site/src/sources.json by `just gen-readme` — edit the JSON, not this table -->
<table>
<tr><td width="50%"><a href="https://code.claude.com">Claude Code</a></td><td width="50%"><a href="https://github.com/openai/codex">Codex CLI</a></td></tr>
<tr><td width="50%"><a href="https://github.com/google-antigravity/antigravity-cli">Antigravity CLI</a></td><td width="50%"><a href="https://github.com/esengine/DeepSeek-Reasonix">Reasonix</a></td></tr>
<tr><td width="50%"><a href="https://github.com/codewhale-hq/Codewhale">CodeWhale</a></td><td width="50%"><a href="https://github.com/github/copilot-cli">Copilot CLI</a></td></tr>
<tr><td width="50%"><a href="https://github.com/anomalyco/opencode">opencode</a></td><td width="50%"><a href="https://hermes-agent.nousresearch.com">Hermes Agent</a></td></tr>
<tr><td width="50%"><a href="https://omp.sh">Oh My Pi</a></td><td width="50%"><a href="https://github.com/openclaw/openclaw">OpenClaw</a></td></tr>
<tr><td width="50%"><a href="https://github.com/xai-org/grok-build">Grok Build</a></td><td width="50%"><a href="https://github.com/MoonshotAI/kimi-code">Kimi Code CLI</a></td></tr>
<tr><td width="50%"><a href="https://github.com/1jehuang/jcode">Jcode</a></td><td width="50%"><a href="https://github.com/deepseek-ai/deepseek-harness">DeepSeek Harness</a></td></tr>
</table>

**→ [Every tool × OS on the site](https://pixtuoid.dev/#tools)**

_Windows support is experimental — limited testing, unsigned binaries._
<!-- tools:end -->

## Configuration

Press <kbd>t</kbd> to preview every theme live, and the look where the terminal draws the cutaway; your pick is saved.

<!-- media:themes-composite:start · generated from scripts/media.json by `just gen-readme` — edit the JSON, not this block -->
<p align="center"><img src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/HEAD/docs/images/themes-composite.png" alt="" width="768" /><br /><sub>Every built-in theme, one slice each.</sub></p>
<!-- media:themes-composite:end -->

Every other setting — desks per floor, pet names, cutaway or classic — lives in `~/.config/pixtuoid/config.toml` by default: see **[docs/CONFIGURATION.md](https://github.com/pixtuoid/pixtuoid/blob/HEAD/docs/CONFIGURATION.md)**.

## How It Works

pixtuoid learns what each agent is doing from a tiny hook it installs, which never holds up your agent, and from the agent's own session logs. It turns that into office life and draws it in your terminal.

**[Follow one hook from your agent to its sprite →](https://pixtuoid.dev/how-it-works/)**

## Privacy & Security

pixtuoid is **telemetry-free and local by default**: it makes no outbound connections, and
accepts none unless you run `pixtuoid serve`, which announces this machine on your local network
and sends the devices you pair there a fixed allowlist of fields. What leaves, what never does and
what a paired device may change: **[SECURITY.md](https://github.com/pixtuoid/pixtuoid/blob/HEAD/SECURITY.md)**.

## Contributing

PRs welcome — especially new themes, art polish, and support for more agent CLIs. **[CONTRIBUTING.md](https://github.com/pixtuoid/pixtuoid/blob/HEAD/docs/CONTRIBUTING.md)** shows how to build, test and [add an agent CLI](https://github.com/pixtuoid/pixtuoid/blob/HEAD/docs/CONTRIBUTING.md#adding-a-new-agent-cli).

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/pixtuoid/pixtuoid/star-history/star-history-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="https://raw.githubusercontent.com/pixtuoid/pixtuoid/star-history/star-history-light.svg" />
    <img alt="star history chart for pixtuoid/pixtuoid" src="https://raw.githubusercontent.com/pixtuoid/pixtuoid/star-history/star-history-light.svg" width="640" />
  </picture>
</p>

<p align="center">
  <sub>Inspired by <a href="https://github.com/pablodelucca/pixel-agents"><code>pixel-agents</code></a> (VS Code), <a href="https://github.com/rullerzhou-afk/clawd-on-desk"><code>clawd-on-desk</code></a> (desktop pet) and Claude Code's <a href="https://dev.to/picklepixel/how-i-reverse-engineered-claude-codes-hidden-pet-system-8l7">Buddy</a> · <a href="https://github.com/pixtuoid/pixtuoid/blob/HEAD/LICENSE">MIT</a> licensed</sub>
</p>
