# site — single-sourced content

Every rendered copy on the site and where it is generated FROM. Hand-editing
the rendered copy is the recurring failure — the next `just gen-*` silently
reverts it. Rows whose drift a gate already catches are one line here; prose
only carries what no gate can.

## Generated artifacts (edit the source, never the output)

| Rendered output                                                                   | Source of truth                                                                                                                                                                                                    | Regen             | Drift gate                                                                                                |
| --------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------- | --------------------------------------------------------------------------------------------------------- |
| Root `README.md`: tagline, features, install, tools glimpse, agents badge, images | `src/features.json` / `src/install.json` / `src/sources.json`; each image's `caption` in `scripts/media.json`; its tagline and its site links' origin from the workspace `Cargo.toml` `description` and `homepage` | `just gen-readme` | `just gen-readme-check` (`ci-lint`)                                                                       |
| Graphics protocol names (README features table, the site's roster)                | `src/features.json` `protocols`, filled by `config/feature-text.mjs`                                                                                                                                               | `just gen-readme` | `gen-readme-check`; Rust `the_site_names_every_image_protocol` holds it to `ImageProtocol`                |
| `public/demos/*` stills + clips                                                   | `scripts/media.json` → `gen-media.py` (real TuiRenderer; wasm `hero_still` for `hero-wide.png` / `vibing-poster.png`)                                                                                              | `just site-demos` | none: gitignored, rendered per CI build (`.github/actions/gen-demos`)                                     |
| `src/assets/pix-icons/*.png`                                                      | sprite pack palette (`pack.toml`) → `gen-pix-icons.py`                                                                                                                                                             | `just gen-icons`  | `just gen-icons-check` (decode-compared); `config/pix-icons.test.mjs` bridges `features.json` `pix` names |

Notes no gate carries:

- The §3 proof media (`demos/proof*`) renders over the session in
  `crates/pixtuoid/examples/snapshot/proof-session/` — retime it, not the component.

## Manifest seams (build-guarded)

- **`features.json` is the total feature collection, partitioned by
  `channel`**: a `channel`-bearing row joins `showcase.json` and drives the
  studio dial (`consts.ts` `featureForChannel`); channel↔id is a BIJECTION
  enforced by the `astro.config.mjs` guard — build fails loud on the offending
  id. Rows without `channel` render as the quiet roster grid.
- The floor vocabulary (`data-floor`/`data-floor-label`) stamps from the
  ONE `FLOORS` manifest (`src/floors.json`, numbered in `config/floors.mjs`); the statusline's lift and
  scrollspy read it. `#features` is an anchor-compat shim atop the merged studio
  band. `data-keys-scope="channels"` on `#showcase` claims digits locally.
- `__GH_STARS__` is a build-time `vite.define`, null on offline builds: a
  consumer then omits its ★ segment, but the plaque keeps the bare star
  (`config/plaque-stars.mjs`, unit-tested on the null arm).

## Sharp edges (each pinned; don't "simplify")

- **`OfficeBackdrop`'s reveal roll is FRAME-driven, never clock-driven.**
  Safari can stall the whole main thread ~1.4s in tab-snapshot IPC right as
  the roll starts; a wall-clock ramp froze mid-roll and SNAPPED. So `revealAt()`
  accumulates `reveal.elapsed` per PAINTED frame (step clamped to
  `REVEAL_MAX_STEP_MS`, DERIVED from `FRAME_MS` — a hardcoded twin silently
  disarms the clamp), holds the start for `REVEAL_READY_FRAMES` on-budget
  frames (bounded by `REVEAL_READY_MAX_WAIT`), and defers `is-live` /
  `pix:onair` / ♩ until then. The four reveal fields share ONE `reveal` object
  because reduced-motion must rewind them together (pinned by the un-reduce
  e2e test). The stall is intermittent and invisible to Playwright — pin
  changes here with repeated interleaved trials, never a single A/B.
- **The caption overlay (`#office-overlay`)** lays DOM spans over the
  pixelated canvas from `Office.overlay_json()`, the painters' badge/neon_sign
  model (the web `labels == badges` test): a badge's name in its activity tone
  on its plate, ringed in its CLI's hue and framed by the engine's
  `badge_insets`, never a copy of its numbers. Rules: captions pop in only after
  the roll settles; `.textContent` never `innerHTML` (cwds are untrusted);
  reduced-motion is `display:none`; the board's legibility is HALO-carried by
  design (raw hues are deliberately not WCAG-gated against office pixels).
  Pinned by `smoke.spec.ts` "crisp AA captions overlay the live office".
- **Contrast has FOUR populations**, each swept: bare-over-office, over the live
  office ("bare text over the office clears WCAG AA…", a list) and its still poster
  ("bare text over the still poster clears WCAG AA…", every bare text of the page; one
  the list lacks is graded there alone, so add it), where `officeGrounds` scrolls the
  element in AND asserts the read hit painted office, else `getImageData` grades
  "dimmer over black"; opaque plates + translucent `--screen` chips ("plate and chip
  text clears WCAG AA…"); a wing's callout window; a wing's diagrams (each its own sweep). `paintedContrast` composites ancestor backgrounds
  down and FOLDS ancestor `opacity` into the ink. Corollary: de-emphasis
  comes from SIZE, never sub-AA ink or an opacity multiplier. Office-ground
  hues need theme-aware tokens (`--office-ink*`, `--led-ink`, `--grad-*`) measured
  against the real composite.
  A focus ring needs no token (global.css's `:focus-visible`). Its sweep ("every focus ring
  clears…") meets only what its pages show at rest: a plate a click opens joins `OPENED_PLATES`,
  and a control shown only with a live office joins the live-office test's list.
- **♩ audio**: muted-by-default, gesture-gated (`AudioContext` only on first
  click); the office host synthesizes the foley (when: OfficeBackdrop's
  `prewarm`), music streams from `public/music-worker.js`
  into `public/music-worklet.js`, silent where either can't run; buffers COPIED out
  of wasm memory (views dangle on `memory.grow`); sound rides the render's
  pause-shifted `nowMs`. **iOS silent-switch bypass is DELIBERATE (#664)**:
  `navigator.audioSession.type = 'playback'` before the context, else the Ring/Silent switch mutes a deliberate ♩ tap.
- **Every live office on a page shares ONE office host (`public/office-host.js`)**, which
  `public/office-driver.js`'s `officeHost` places and memoizes (#671). VIBING's
  SECOND `Office` (#468) keeps its own weather; its rAF loop runs only active +
  in-view + not paused + not reduced-motion, and joins the `pix:paused` set.
- **Scoped `<style>` does not reach `set:html` content** — runtime-injected
  markup carries no Astro scope hash; target it with `:global(...)`. Caught
  only by rendering, never the static gates.
- **The nav/footer logo mark IS the favicon** (`public/favicon-32*.png`, via
  `.js-brand-mark`; `Base.astro`'s `syncBrand` swaps tab + marks together).
  Don't reintroduce a separate mark asset; size at 32 or an integer fraction.
