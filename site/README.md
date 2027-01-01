# pixtuoid — website

The landing page for [pixtuoid](https://github.com/pixtuoid/pixtuoid), an
[Astro](https://astro.build) site in `site/`. It deploys to GitHub Pages at
**https://pixtuoid.dev/**; the old project page,
https://pixtuoid.github.io/pixtuoid/, redirects there.

Two more guides sit beside this one: [`AGENTS.md`](AGENTS.md), the agent
notes, for the site's rules and gates, and
[`SINGLE-SOURCED.md`](SINGLE-SOURCED.md) for the generated content and where
each piece comes from.

## Develop

```sh
npm install        # or, from the repo root: just site-setup, which adds the e2e's browsers
npm run dev        # or, from the repo root: just site-dev
just site-dev-bg   # the dev server in the background, for an agent; just site-dev-stop ends it
```

`just site-dev-bg` waits until the dev server answers on its dev-only
`/_astro/status` endpoint. Stop it before `just site-e2e`: the dev server and
the e2e's preview server share one port.

`dev` and `verify` need the demo art in `public/demos/`
([Demo art](#demo-art)). The repo root's `just` recipes render it first; with
`npm` alone, run `just site-demos` first.

The live office runs from `public/wasm/`, which `just gen-wasm` builds (it
needs Rust and mise) and git ignores. Without it, `dev` and `verify` still work, and
the office shows its poster.

## Checks

```sh
npm run verify     # the static tier: the steps package.json's verify script lists
npm run lighthouse # Lighthouse CI's budgets
```

From the repo root, `just site-check` runs `verify`, `just site-fmt` formats,
and `just site-e2e` runs the Playwright smoke suite. Use `just site-e2e`, not
`npm run e2e`: it builds the wasm, renders the demos and builds the site
first, and `npm run e2e` only previews the `dist/` already there.

- **npm must be in the range `package.json`'s `engines.npm` names**, which
  `.npmrc`'s `engine-strict` enforces
  ([package.json](https://docs.npmjs.com/cli/v12/configuring-npm/package-json/#engines)).
- **Install scripts fail closed.** `.npmrc`'s `strict-allow-scripts` fails
  the install on a dependency script that `package.json`'s `allowScripts`
  neither approves nor denies, and `npm install-scripts ls` lists those
  ([config](https://docs.npmjs.com/cli/v12/using-npm/config/#strict-allow-scripts)).

In CI, `.github/workflows/site.yml` runs `verify`'s checks, the e2e and
Lighthouse. A PR's new dependencies are judged by ci-lint's dependency review,
and
[Dependabot alerts](https://docs.github.com/en/code-security/concepts/supply-chain-security/dependabot-alerts)
judge the rest. `.github/workflows/pages.yml` deploys.

## Design

- **Type.** "Cozy Terminal": Jersey 10 for pixel display, Monaspace Neon for
  UI and code, Lora for body text, and Fusion Pixel 8px for the office's
  captions. ASCII dividers, a blinking cursor and CRT scanlines.
- **Palette.** A warm "Coworking" palette, cream with Claude coral. Day is
  cream and night is after hours. Until the visitor picks one, the site
  follows their local time by `window.__pixNight()`, and a system that
  prefers dark keeps night at noon too. `dracula` is a hidden easter egg:
  type it on a page with the keyboard-shortcuts switch, or open
  `?theme=dracula` on any page.
- **The building (OPEN FLOOR).** The home page is one continuous camera hold
  on the real office.
  `OfficeBackdrop.astro` runs the `pixtuoid-web` wasm engine on a fixed
  full-viewport canvas, which covers the poster with the page's ground
  colour until the office's first frame. Under reduced motion, without
  script, if the engine fails, or while the page is paused before that
  frame, the poster shows instead.
  - Scrolling is the light switch: the `#dimmer` sheet darkens toward a
    statement and lifts in the office gaps (`.office-gap`).
  - Each section is a floor, from the top floor down to 1F. The fixed chrome
    is `Statusline.astro` (the floor readout, scrollspy, the PR feed and the
    install chip) and two switches, `#office-pause` and ♩ `#office-audio`.
  - The floor digits ride to their floors from anywhere on the page, except
    where something claims them: a typing surface, a modifier, the boot
    splash, or a focused `[data-keys-scope]` region. The appearance key
    retints only while focus is on the page, a floor or the statusline, so a
    key pressed while any other control has focus is left to that control. The statusline's
    popover holds the saved off-switch for every character key shortcut,
    `dracula` included, and a page without that switch takes none.
  - The 404 page is the office at 3 a.m.
- **Cross-component seams.**
  - A new section wires `data-lit`, for the dimmer, and a row in
    `src/floors.json`, from which the statusline, the wings' sidebar and the
    section ids derive.
  - The backdrop publishes `window.__pixLights`, `pix:onair` with
    `.is-live`, and `pix:paused`. Every auto-motion longer than five seconds
    listens to `pix:paused`, so one control governs the page's motion.
  - `Install.astro` fires `pix:install-copy`; the backdrop walks a coworker
    in (capped), then `pix:hired` flashes the statusline's receipt.
  - `Base.astro`'s head defines `window.__pixNight()`, `__pixTheme`,
    `__pixStored()`, `__pixScrollspy()`, `__pixTransition()`, `__pixPlay()`,
    `__pixTabs()` and `__pixKeys`. Never derive the night window, the page's
    theme, a saved value, the section being read, a view transition's guard, a
    refused clip's controls, a tab list's keys and mark or a key shortcut's
    guard again inline.
  - At boot, `pix:revealed` (the splash lifting) releases the office's floor
    roll, and `__pixEngineReady` lets the splash lift straight into it.
- **Effects.** The CRT power-on, the hero's pixel dust and the dimmer, all
  safe under `prefers-reduced-motion`. Pause freezes the office's frame and
  stops all ambient motion through `pix:paused`. It still shows on the
  no-wasm poster, where the ticker, the dust and the clips still run.
- **Wing shell.** `layouts/Wing.astro` gives the doc routes and the blog one
  shell: an elevator-panel sidebar, a mini table of contents and a pager,
  each from its own roster. A blockquote becomes a terminal-window callout.

## Demo art

`public/demos/*` is generated and git-ignored, never placed by hand. From the
repo root, `just site-demos` renders it when it is missing, or when
`scripts/gen-media.py`, `scripts/media.json` or a session it names changed, and
`just gen-media --only site` renders it again after a change to the look. Both
run that script over `scripts/media.json`, through the real TuiRenderer, or
pixtuoid-web's `hero_still` for a `wasm-still` job; a clip is encoded to `.mp4`
and `.webm` with a poster.

Pixel art lives in `public/`, which Astro leaves unprocessed
([Images](https://docs.astro.build/en/guides/images/#src-vs-public)), not in `src/assets/`,
whose optimizer would resize and blur it.

## The showcase (Studio Wall)

The `Showcase` and `ChannelStage` components draw what **`src/showcase.json`**
lists, beside `src/themes.json`, `src/weather.json`, `src/features.json` and
`src/install.json`. A channel's kinds and fields are `ShowcaseChannel` in
`src/consts.ts`. `astro.config.mjs` checks `showcase.json`, and its pairing
with `features.json`, whenever Astro loads the config.

- **A new demo channel** is one `showcase.json` entry, a `src/features.json`
  row whose `channel` is the entry's id, and a `scripts/media.json` job
  targeting `site` for each asset it shows, which `just gen-media --only site`
  renders. A `clip` channel's job is `"kind": "clip"`, named by its `asset`.
  No component changes.
- **A new theme** is its file in `crates/pixtuoid-scene/src/theme/`, listed in
  that module's `ALL_THEMES`, and one row in `src/themes.json`, which the chips
  and the retint read. It needs no render: the live office draws it.

## Domain and deploy

The site is served at **pixtuoid.dev** (`base: '/'`; `site` is the
workspace's `homepage` in `Cargo.toml`).

- The domain is set in the repository's **Settings → Pages**. A deploy from
  Actions needs no `CNAME` file
  ([GitHub Pages](https://docs.github.com/en/pages/configuring-a-custom-domain-for-your-github-pages-site/managing-a-custom-domain-for-your-github-pages-site#configuring-an-apex-domain)).
- DNS: the apex's A and AAAA records point at GitHub Pages, and `www` is a
  CNAME to `pixtuoid.github.io`.
- `robots.txt` and the sitemap derive from the config.
- The first deploy needs **Source: GitHub Actions** in Settings → Pages;
  after that, every push to `main` redeploys.
