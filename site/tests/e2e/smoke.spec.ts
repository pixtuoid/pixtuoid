import { devices, expect, test, type Locator, type Page } from '@playwright/test';
import media from '../../../scripts/media.json' with { type: 'json' };
import docs from '../../src/docs.json' with { type: 'json' };
import sourcesData from '../../src/sources.json' with { type: 'json' };
import officeThemes from '../../src/themes.json' with { type: 'json' };
import { readFileSync } from 'node:fs';
import { BLOG_ROUTE, markdownPages, readingRoutes } from '../../config/blog.mjs';
import { E2E_STAR_COUNT, REPO } from '../../config/github.mjs';
import { FLOORS, floorById } from '../../config/floors.mjs';
import { DISCORD } from '../../config/discord.mjs';
import { VALID_THEMES } from '../../config/page-themes.mjs';
import { JOURNEY_STOPS } from '../../config/rehype-figures.mjs';
import { workspacePackageField } from '../../config/workspace-package.mjs';
import { MOTION_LIMIT_S, SYNC_MOTION } from './motion';

// WCAG 2.2's AA floors: text (SC 1.4.3, https://www.w3.org/TR/WCAG22/#contrast-minimum) and non-text
// (SC 1.4.11, https://www.w3.org/TR/WCAG22/#non-text-contrast).
const AA_TEXT = 4.5;
const AA_LARGE_TEXT = 3;
const AA_NON_TEXT = 3;

type SourceRow = { badge: string; badge_color: string; name: string; status: string };
const supportedSources = (sourcesData as SourceRow[]).filter((s) => s.status === 'supported');

function relLuminance([r, g, b]: [number, number, number]): number {
  const lin = (c: number) => {
    const s = c / 255;
    return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}
function contrastRatio(a: [number, number, number], b: [number, number, number]): number {
  const [la, lb] = [relLuminance(a), relLuminance(b)];
  const [hi, lo] = la > lb ? [la, lb] : [lb, la];
  return (hi + 0.05) / (lo + 0.05);
}
function compositeOver(
  [r, g, b, a]: [number, number, number, number],
  under: [number, number, number]
): [number, number, number] {
  const [ur, ug, ub] = under;
  return [r * a + ur * (1 - a), g * a + ug * (1 - a), b * a + ub * (1 - a)];
}
function parseRgb(css: string): [number, number, number, number] {
  const rgb = css.match(/rgba?\(([^)]+)\)/);
  if (rgb) {
    const [r, g, b, a] = rgb[1].split(',').map((s) => parseFloat(s));
    return [r, g, b, a ?? 1];
  }
  // Chromium resolves a color-mix() result to the `color(srgb r g b [/ a])`
  // form (0-1 components), not rgb() — the hero badge-code hue takes this path.
  const srgb = css.match(/color\(srgb\s+([\d.]+)\s+([\d.]+)\s+([\d.]+)(?:\s*\/\s*([\d.]+))?\)/);
  if (srgb) {
    const [r, g, b, a] = srgb.slice(1, 5).map((s) => (s === undefined ? undefined : parseFloat(s)));
    return [r! * 255, g! * 255, b! * 255, a ?? 1];
  }
  throw new Error(`unparseable color: ${css}`);
}

/** The page's own paint gate, in ms. */
const frameMs = async (page: Page) =>
  Number(await page.locator('[data-frame-ms]').getAttribute('data-frame-ms'));

/** Waits as long as a running office takes to paint a dozen frames. */
const aDozenFrames = async (page: Page) => page.waitForTimeout(12 * (await frameMs(page)));

/** The stops of a two-stop `linear-gradient()`. */
function gradientInks(image: string): [number, number, number, number][] {
  const stops = [...image.matchAll(/rgba?\([^)]+\)/g)].map(([css]) => parseRgb(css));
  expect(stops, `not two stops: ${image}`).toHaveLength(2);
  return stops;
}

/** Brings `target` into view at once, and waits out the two frames in which the dimmer, which polls scrollY, follows. */
async function settleInView(target: Locator): Promise<void> {
  await target.evaluate(() => (document.documentElement.style.scrollBehavior = 'auto'));
  await target.scrollIntoViewIfNeeded();
  await target.evaluate(async () => {
    for (let frame = 0; frame < 2; frame++) await new Promise(requestAnimationFrame);
  });
}

/** The observer adds `.in` once, then unobserves — `.in` IS the settled state. */
async function settleReveals(page: Page): Promise<void> {
  await page.evaluate(() =>
    document.querySelectorAll('.reveal').forEach((el) => el.classList.add('in'))
  );
  await page.waitForFunction(() =>
    [...document.querySelectorAll('.reveal')].every(
      (el) => parseFloat(getComputedStyle(el).opacity) === 1
    )
  );
}

/** Ends every finite CSS animation and transition (the hero's `rise` entrance, a typed reveal) instead of waiting it out. */
async function settleAnimations(page: Page): Promise<void> {
  await page.evaluate(async () => {
    await new Promise((r) => requestAnimationFrame(r));
    document
      .getAnimations()
      .filter((a) => a.effect?.getComputedTiming().iterations !== Infinity)
      .forEach((a) => a.finish());
  });
}

/**
 * The office moments anything graded against the REAL office composite must meet, in UTC. The office is lit by the sun (its
 * height follows local time, `body_at`) and by the weather (a hash of the absolute `WEATHER_CYCLE_MS` slot, `transmission`),
 * so the moments are chosen by those drivers, not by hour label: a Clear slot with the sun highest (the brightest), an
 * Overcast slot in the deep night (not Storm: a pure non-Storm slot has no storm share for `strikes` to draw against, so
 * no frame depends on a lightning phase), a Clear slot mid-slope of the morning sun and one at low evening sun. Found by
 * sweeping `first_transition_into` over January 2026. `the office moments still span the light range` checks only that
 * the sun-highest moment is far brighter than the rest and the overcast night is no brighter than morning and evening.
 */
const OFFICE_MOMENTS = [
  { at: '2026-01-03T12:30:00Z', what: 'sun highest, Clear' },
  { at: '2026-01-04T02:00:00Z', what: 'deep night, Overcast' },
  { at: '2026-01-02T08:00:00Z', what: 'morning sun, Clear' },
  { at: '2026-01-02T19:30:00Z', what: 'low evening sun, Clear' },
] as const;

/** Pins the clock to `at` (UTC) and seeds `theme`. `setSystemTime`, not `setFixedTime`: a frozen Date stalls the office host's own wait on the clock. */
async function pinOfficeMoment(page: Page, at: string, theme: string): Promise<void> {
  await page.clock.setSystemTime(new Date(at));
  await page.addInitScript((t) => {
    sessionStorage.setItem('pix-booted', '1');
    localStorage.setItem('pix-theme', t);
  }, theme);
}

/** One test per theme x office moment. `timezoneId: 'UTC'` fixes the browser's local hour, which the office reads through the page's `Date` for the sun's height. */
function atOfficeMoments(
  title: string,
  themes: readonly string[],
  run: (..._args: [page: Page, theme: string, moment: string]) => Promise<void>
): void {
  for (const theme of themes) {
    for (const { at, what } of OFFICE_MOMENTS) {
      test.describe(`${title}: ${theme} at ${at} (${what})`, () => {
        test.use({ timezoneId: 'UTC' });
        test('grades', async ({ page }) => {
          await pinOfficeMoment(page, at, theme);
          await run(page, theme, `${at} (${what})`);
        });
      });
    }
  }
}

/**
 * Brightest and darkest office pixel under an element's box, each composited with the dimmer; `null` on a page with no office.
 * Both extremes, never an average: day's dimmer lightens the composite toward `--paper`, night's darkens it toward `--bg`.
 * The scroll is load-bearing — the office is a viewport-fixed backdrop, so an off-screen box is clamped to its edge pixels and grades those, with no failure.
 */
async function officeGrounds(
  page: Page,
  selector: string,
  nth = 0
): Promise<[number, number, number][] | null> {
  if ((await page.locator('#office-live').count()) === 0) return null;
  // The covered canvas is blank until the office host's frames land: wait for the settled office, or for the canvas to
  // give way to the still poster under it.
  await page.waitForFunction(
    () =>
      document.getElementById('office-overlay')!.classList.contains('is-on') ||
      getComputedStyle(document.getElementById('office-live')!).opacity === '0',
    undefined,
    { timeout: 20_000 }
  );
  await settleInView(page.locator(selector).nth(nth));
  const sampled = await page.evaluate(
    ([sel, i]) => {
      const live = document.getElementById('office-live') as HTMLCanvasElement;
      const poster = document.querySelector<HTMLImageElement>('.backdrop__poster')!;
      const isLive = parseFloat(getComputedStyle(live).opacity) !== 0;
      // A failed boot leaves the poster up too, and it clears what a live office might not.
      if (!isLive && !matchMedia('(prefers-reduced-motion: reduce)').matches)
        throw new Error('the live office never came up');
      const office = isLive ? live : poster;
      const [width, height] = isLive
        ? [live.width, live.height]
        : [poster.naturalWidth, poster.naturalHeight];
      const r = document.querySelectorAll(sel)[i as number].getBoundingClientRect();
      // Both are `object-fit: cover`: one scale, the overflow cut evenly at both sides.
      const box = office.getBoundingClientRect();
      const scale = Math.max(box.width / width, box.height / height);
      const left = box.left + (box.width - width * scale) / 2;
      const top = box.top + (box.height - height * scale) / 2;
      // The canvas hands its drawing to the office host, so it is read through a copy.
      const copy = document.createElement('canvas');
      copy.width = width;
      copy.height = height;
      const ctx = copy.getContext('2d', { willReadFrequently: true })!;
      ctx.drawImage(office, 0, 0);
      const x0 = Math.min(width - 1, Math.max(0, Math.floor((r.left - left) / scale)));
      const y0 = Math.min(height - 1, Math.max(0, Math.floor((r.top - top) / scale)));
      const w = Math.min(Math.max(1, Math.ceil(r.width / scale)), width - x0);
      const h = Math.min(Math.max(1, Math.ceil(r.height / scale)), height - y0);
      const data = ctx.getImageData(x0, y0, w, h).data;
      const relLum = ([rr, gg, bb]: number[]) => {
        const lin = (c: number) => {
          const s = c / 255;
          return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
        };
        return 0.2126 * lin(rr) + 0.7152 * lin(gg) + 0.0722 * lin(bb);
      };
      let maxLum = -1,
        maxPx = [0, 0, 0],
        minLum = 2,
        minPx = [0, 0, 0],
        painted = 0;
      for (let k = 0; k < data.length; k += 4) {
        if (data[k + 3] === 0) continue;
        painted++;
        const px = [data[k], data[k + 1], data[k + 2]];
        const lum = relLum(px);
        if (lum > maxLum) {
          maxLum = lum;
          maxPx = px;
        }
        if (lum < minLum) {
          minLum = lum;
          minPx = px;
        }
      }
      const dimmer = document.getElementById('dimmer') as HTMLElement;
      return {
        maxPx,
        minPx,
        painted,
        total: data.length / 4,
        dimmerBg: getComputedStyle(dimmer).backgroundColor,
        dimmerOpacity: parseFloat(getComputedStyle(dimmer).opacity),
      };
    },
    [selector, nth] as const
  );
  expect(
    sampled.painted,
    `${selector}[${nth}]: sampled ${sampled.total} office pixels, none painted — the office was still blank, so the grade below would be "dimmer over black", not the office`
  ).toBeGreaterThan(0);
  const dim = [
    ...(parseRgb(sampled.dimmerBg).slice(0, 3) as [number, number, number]),
    sampled.dimmerOpacity,
  ] as [number, number, number, number];
  return [
    compositeOver(dim, sampled.maxPx as [number, number, number]),
    compositeOver(dim, sampled.minPx as [number, number, number]),
  ];
}

/**
 * The worst contrast ratio the element's text ACTUALLY renders at: every ancestor background composited down and every ancestor
 * `opacity` folded into the ink beside its own alpha, over the office composite where the office, live or still, is the ground and the page's own plate where it is not.
 * Folding `opacity` is the difference between graded and rendered — a group at `opacity: .7` shows 30% of its ground through the glyph.
 */
async function paintedContrast(page: Page, selector: string, nth = 0): Promise<number> {
  // A `fade` block's opacity, read below, follows the scroll.
  const el = page.locator(selector).nth(nth);
  if (await el.evaluate((n) => n.closest('[data-lit="fade"]') !== null)) await settleInView(el);
  const { ink, inkGradient, chain } = await page.evaluate(
    ([sel, i]) => {
      const el = document.querySelectorAll(sel)[i as number];
      // `background-clip: text` paints the background as the glyphs, so it is the ink and no ground.
      const clipped = getComputedStyle(el).backgroundClip === 'text';
      const chain: { bg: string; image: string; opacity: number; isPageRoot: boolean }[] = [];
      for (let n: Element | null = el; n; n = n.parentElement) {
        const cs = getComputedStyle(n);
        const isInk = clipped && n === el;
        chain.push({
          bg: isInk ? 'rgba(0, 0, 0, 0)' : cs.backgroundColor,
          image: isInk ? 'none' : cs.backgroundImage,
          opacity: parseFloat(cs.opacity),
          isPageRoot: n === document.body || n === document.documentElement,
        });
      }
      const { color, backgroundImage } = getComputedStyle(el);
      return { ink: color, inkGradient: clipped ? backgroundImage : null, chain };
    },
    [selector, nth] as const
  );
  expect(
    chain.filter((c) => c.image !== 'none').map((c) => c.image),
    `${selector}[${nth}]: a background-image lies under the ink, and only background-color is composited`
  ).toEqual([]);
  const inks = inkGradient === null ? [parseRgb(ink)] : gradientInks(inkGradient);
  // `opacity` fades a node's OWN background and everything inside it, never an
  // ancestor's — so a layer's group factor is the product from the ROOT down.
  const inkOpacity = chain.reduce((p, c) => p * c.opacity, 1);
  const groupAt = chain.map((_, k) => chain.slice(k).reduce((p, c) => p * c.opacity, 1));
  // An opaque plate makes whatever is under the page immaterial, so only a
  // chain translucent all the way out pays for the office sample's scroll.
  const plated = chain.some((c, k) => !c.isPageRoot && parseRgb(c.bg)[3] * groupAt[k] >= 1);
  const grounds = plated ? null : await officeGrounds(page, selector, nth);
  const seeds: [number, number, number][] = grounds ?? [[255, 255, 255]];
  let worst = Infinity;
  for (const seed of seeds) {
    let ground = seed;
    for (let k = chain.length - 1; k >= 0; k--) {
      // the office backdrop is a fixed sibling painting OVER the page background
      if (grounds && chain[k].isPageRoot) continue;
      const [r, g, b, a] = parseRgb(chain[k].bg);
      if (a * groupAt[k] > 0) ground = compositeOver([r, g, b, a * groupAt[k]], ground);
    }
    for (const [r, g, b, a] of inks)
      worst = Math.min(
        worst,
        contrastRatio(compositeOver([r, g, b, a * inkOpacity], ground), ground)
      );
  }
  return worst;
}

/** A page function that names an element in a failure message. */
function elementNamer(page: Page) {
  return page.evaluateHandle(() => (el: Element) => {
    const text = el.textContent!.trim() || el.ariaLabel || '';
    return `${el.tagName.toLowerCase()}.${el.className} "${text.slice(0, 30)}"`;
  });
}

// The least C40's tests ask of a focus ring's two bands (https://www.w3.org/WAI/WCAG22/Techniques/css/C40#tests). On any
// one colour, one band of a pair this far apart clears WCAG 1.4.11's 3:1, so the sweep grades no ground.
const RING_BAND_PX = 2;
const RING_BANDS_APART = 9;

/**
 * That every shown control at or under `within` that a keyboard can focus shows both bands of its focus ring, neither cut nor
 * faded. `label` prefixes each failure message: give it the page and its state.
 */
async function sweepRings(page: Page, within: string, label: string): Promise<void> {
  const given = { within, nameOf: await elementNamer(page) };
  const rings = await page.evaluate(({ within, nameOf }) => {
    const rings = [];
    // What a press left focused shows no ring, and focusing it again changes nothing.
    (document.activeElement as HTMLElement).blur();
    for (const el of document.querySelectorAll<HTMLElement>(`:is(${within}), :is(${within}) *`)) {
      if (el.tabIndex < 0) continue;
      // A demo's clip takes focus while its stage is hidden, and shows no ring to grade.
      if (!el.checkVisibility()) continue;
      el.focus({ focusVisible: true } as FocusOptions);
      // A disabled button, say, takes none.
      if (document.activeElement !== el) continue;
      // In a box that scrolls, a reader can bring the ring into view.
      el.scrollIntoView({ block: 'center', inline: 'center' });
      // The focus itself starts transitions: `.btn`'s shadow, `.office-ctl`'s opacity.
      el.getAnimations().forEach((a) => a.finish());
      const style = getComputedStyle(el);
      const width = style.outlineStyle === 'none' ? 0 : parseFloat(style.outlineWidth);
      const reach = parseFloat(style.outlineOffset) + width;
      const [, shadow = style.outlineColor, spread = '0'] =
        /^(rgb\(.+?\)) 0px 0px 0px ([\d.]+)px$/.exec(style.boxShadow) ?? [];
      const edge = parseFloat(spread);
      const box = el.getBoundingClientRect();
      const spoiltBy: string[] = [];
      if (style.getPropertyValue('box-decoration-break') !== 'clone')
        spoiltBy.push('no box-decoration-break: clone');
      for (let n: Element | null = el; n; n = n.parentElement) {
        const { opacity, overflowX, overflowY, position } = getComputedStyle(n);
        if (opacity !== '1') spoiltBy.push(`the opacity of ${nameOf(n)}`);
        // No scroll brings a fixed box's edge into view.
        const { innerWidth: right, innerHeight: bottom } = window;
        if (
          position === 'fixed' &&
          Math.min(box.left, box.top, right - box.right, bottom - box.bottom) < edge
        )
          spoiltBy.push("the window's edge");
        if (n === el || n.contains(document.body)) continue;
        const clip = n.getBoundingClientRect();
        const roomX = Math.min(box.left - clip.left, clip.right - box.right) - n.clientLeft;
        const roomY = Math.min(box.top - clip.top, clip.bottom - box.bottom) - n.clientTop;
        if ((overflowX !== 'visible' && roomX < edge) || (overflowY !== 'visible' && roomY < edge))
          spoiltBy.push(`the overflow of ${nameOf(n)}`);
      }
      rings.push({
        name: nameOf(el),
        // The outline paints over the shadow, which shows only past it.
        outline: style.outlineColor,
        shadow,
        thinnest: Math.min(width, edge - reach),
        spoiltBy,
      });
    }
    return rings;
  }, given);
  expect(rings.length, `${label}: nothing to focus`).toBeGreaterThan(0);
  const faults = rings.flatMap(({ name, outline, shadow, thinnest, spoiltBy }) => {
    const dark = parseRgb(shadow).slice(0, 3) as [number, number, number];
    const apart = contrastRatio(compositeOver(parseRgb(outline), dark), dark);
    if (thinnest < RING_BAND_PX) spoiltBy.push(`a band ${thinnest}px wide`);
    if (apart < RING_BANDS_APART) spoiltBy.push(`bands ${apart.toFixed(2)}:1 apart`);
    return spoiltBy.map((fault) => `${name}: ${fault}`);
  });
  expect.soft(faults, `${label}: what spoils a focus ring`).toEqual([]);
}

/**
 * An office canvas's shot once two in a row agree, taken after the office host has drawn every frame the page had
 * asked it for: it draws in order (office-host.js), so its reply to one more request follows them, however late a
 * busy machine gets to them.
 */
async function settledShot(page: Page, shot: () => Promise<string>): Promise<string> {
  await page.evaluate(async () => {
    const host = (await window.__pixOfficeHost) as {
      open(_seed: number, _canvas: HTMLCanvasElement): Promise<unknown>;
    };
    await host.open(0, document.createElement('canvas'));
  });
  let last = await shot();
  await expect
    .poll(async () => {
      await new Promise((resolve) => setTimeout(resolve, 100));
      const now = await shot();
      const same = now === last;
      last = now;
      return same;
    })
    .toBe(true);
  return last;
}

/**
 * How many colours the canvas `selector` names shows, transparent black aside, so 0 is unpainted; read through a
 * copy: the office host holds its drawing.
 */
async function canvasColours(page: Page, selector: string): Promise<number> {
  return page.evaluate((sel) => {
    const c = document.querySelector(sel) as HTMLCanvasElement | null;
    if (!c) return 0;
    const copy = document.createElement('canvas');
    copy.width = c.width;
    copy.height = c.height;
    const ctx = copy.getContext('2d')!;
    ctx.drawImage(c, 0, 0);
    const seen = new Set(new Uint32Array(ctx.getImageData(0, 0, c.width, c.height).data.buffer));
    seen.delete(0);
    return seen.size;
  }, selector);
}

function watchErrors(page: Page): () => string[] {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(`pageerror: ${e.message}`));
  page.on('console', (msg) => {
    if (msg.type() === 'error') errors.push(`console.error: ${msg.text()}`);
  });
  return () => errors;
}

/**
 * The scroll is INSIDE the retry: Chromium's async scroll restoration after
 * reload() and late layout settling both keep moving the page under a slow
 * load, parking the viewport where the head never intersects the threshold.
 */
async function expectSectionReveal(page: Page, sectionId: string): Promise<void> {
  await expect(async () => {
    await page.evaluate(
      (id) => document.getElementById(id)!.scrollIntoView({ block: 'center', behavior: 'instant' }),
      sectionId
    );
    await expect(page.locator(`#${sectionId} .section-head.reveal`)).toHaveClass(/\bin\b/, {
      timeout: 500,
    });
  }).toPass({ timeout: 10_000 });
}

/**
 * The narrowest viewport width, from 320px to 1440px at `height`, at which `holds` holds, the page
 * left at it: `holds` is false at 320px, true at 1440px, and turns true once as the width grows.
 */
async function firstWidthWhere(
  page: Page,
  height: number,
  holds: () => Promise<boolean>
): Promise<number> {
  const at = async (width: number) => {
    await page.setViewportSize({ width, height });
    return holds();
  };
  let [no, yes] = [320, 1440];
  expect(await at(no)).toBe(false);
  expect(await at(yes)).toBe(true);
  while (yes - no > 1) {
    const mid = Math.floor((no + yes) / 2);
    if (await at(mid)) yes = mid;
    else no = mid;
  }
  await page.setViewportSize({ width: yes, height });
  return yes;
}

async function gotoLive(page: Page): Promise<void> {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  // A timeout here is the ABI-mismatch / loader-regression signal.
  await expect(page.locator('.backdrop.is-live')).toBeAttached({ timeout: 15_000 });
}

function keysToggle(page: Page): Locator {
  return page.getByRole('switch', { name: 'keyboard shortcuts', exact: true });
}

// Printable ASCII but Space, whose default action scrolls the page
// (https://webaim.org/techniques/keyboard/).
const PRINTABLE_KEYS = Array.from({ length: 0x7e - 0x20 }, (_, i) =>
  String.fromCharCode(0x21 + i)
).join('');

/** Everything a character shortcut changes. */
function shortcutState(page: Page) {
  return page.evaluate(() => ({
    theme: document.documentElement.dataset.theme,
    style: document.documentElement.getAttribute('style'),
    scrollY: window.scrollY,
    hash: location.hash,
    stages: Array.from(document.querySelectorAll<HTMLElement>('[data-stage]'), (s) => s.hidden),
    focus: document.activeElement && (document.activeElement.id || document.activeElement.tagName),
  }));
}

/** How it works at `query`, once its journey's hooks are ready, which it returns. */
async function gotoJourney(page: Page, query = ''): Promise<Locator> {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto(`./how-it-works/${query}`);
  const hooks = page.locator('.fig-journey__hook');
  // The first hook enables once the office wasm opens: a timeout here is gotoLive's signal.
  await expect(hooks.first()).toBeEnabled({ timeout: 15_000 });
  return hooks;
}

test('the office goes live and the statusline truth-light agrees', async ({ page }) => {
  const errors = watchErrors(page);
  await gotoLive(page);
  await expect(page.locator('[data-sl-onair]')).toHaveText('● LIVE', { timeout: 10_000 });
  const units = () => page.locator('#office-live').getAttribute('data-units');
  const before = await units();
  await page.setViewportSize({ width: 500, height: 900 });
  await expect.poll(units).not.toBe(before);
  await expectWholeDevicePixels(page);
  expect(errors()).toEqual([]);
});

/** The canvas box measured in device pixels against the office the engine fitted it to. */
async function officeBox(page: Page) {
  return page.evaluate(() => {
    const c = document.getElementById('office-live') as HTMLCanvasElement;
    const r = c.getBoundingClientRect();
    const [uw] = c.dataset.units!.split('x').map(Number);
    const dpr = devicePixelRatio;
    return {
      dpr,
      left: r.left * dpr,
      top: r.top * dpr,
      width: r.width * dpr,
      height: r.height * dpr,
      viewW: innerWidth * dpr,
      viewH: innerHeight * dpr,
      uw,
      upscale: Number(c.dataset.upscale),
    };
  });
}

/**
 * The grain a CSS box reports, in CSS px: `LayoutUnit = FixedPoint<6, int32_t>`
 * (https://chromium.googlesource.com/chromium/src/+/refs/tags/159.0.8154.6/third_party/blink/renderer/platform/geometry/layout_unit.h#473).
 */
const LAYOUT_UNIT_CSS_PX = 1 / 64;

/**
 * Whether the canvas `selector` names lays out as its frame at a whole upscale, measured: each side a whole CSS px,
 * and each frame pixel `upscale` device pixels a side, within a layout unit.
 */
async function wholeUpscaleBox(page: Page, selector: string): Promise<boolean> {
  return page.locator(selector).evaluate((c: HTMLCanvasElement, unit) => {
    const r = c.getBoundingClientRect();
    const dpr = devicePixelRatio;
    const upscale = Number(c.dataset.upscale);
    const off =
      Math.abs(r.width * dpr - c.width * upscale) + Math.abs(r.height * dpr - c.height * upscale);
    return upscale % 1 === 0 && r.width % 1 === 0 && r.height % 1 === 0 && off <= 2 * dpr * unit;
  }, LAYOUT_UNIT_CSS_PX);
}

/** A whole upscale box ({@link wholeUpscaleBox}) on whole device pixels, within a layout unit, that covers the backdrop. */
async function expectWholeDevicePixels(page: Page) {
  await expect.poll(() => wholeUpscaleBox(page, '#office-live')).toBe(true);
  const b = await officeBox(page);
  const grain = b.dpr * LAYOUT_UNIT_CSS_PX;
  for (const edge of [b.left, b.top]) {
    expect(Math.abs(edge - Math.round(edge))).toBeLessThanOrEqual(grain);
  }
  expect(b.left).toBeLessThanOrEqual(grain);
  expect(b.top).toBeLessThanOrEqual(grain);
  expect(b.left + b.width).toBeGreaterThanOrEqual(b.viewW - grain);
  expect(b.top + b.height).toBeGreaterThanOrEqual(b.viewH - grain);
  // The fit crops under one unit and a whole CSS px adds under the ratio's numerator, `dpr` at a whole ratio.
  if (Number.isInteger(b.dpr)) {
    const unit = b.width / b.uw;
    expect(b.width - b.viewW).toBeLessThan(unit * b.dpr);
    expect(b.height - b.viewH).toBeLessThan(unit * b.dpr);
  }
}

/** The office host's replies to `fit` calls, passed through, failed, or held until the test releases them. */
async function interceptFits(page: Page) {
  // Plain JS: it patches `Worker` before office-driver.js constructs the host.
  await page.addInitScript({
    content: `(() => {
      const fits = (window.__fits = { mode: 'pass', held: [], asks: 0 });
      const Real = window.Worker;
      window.Worker = class extends Real {
        fitSeqs = new Set();
        postMessage(msg, transfer) {
          if (msg && msg.op === 'call' && msg.method === 'fit') {
            this.fitSeqs.add(msg.seq);
            fits.asks++;
          }
          super.postMessage(msg, transfer || []);
        }
        set onmessage(handler) {
          super.onmessage = (e) => {
            if (!this.fitSeqs.has(e.data.seq)) return handler(e);
            if (fits.mode === 'fail') return handler({ data: { seq: e.data.seq, error: 'injected' } });
            if (fits.mode === 'hold') return void fits.held.push(() => handler(e));
            handler(e);
          };
        }
        get onmessage() {
          return super.onmessage;
        }
      };
    })();`,
  });
}

test('a host that fails the first fit leaves the poster up, as a failed boot does', async ({
  page,
}) => {
  await interceptFits(page);
  await page.addInitScript(() => {
    (window as unknown as { __fits: { mode: string } }).__fits.mode = 'fail';
    sessionStorage.setItem('pix-booted', '1');
  });
  await page.goto('./');
  await expect(page.locator('#office-live')).toHaveCSS('opacity', '0', { timeout: 15_000 });
  expect(
    await page.evaluate(
      () => (window as unknown as { __pixEngineReady?: boolean }).__pixEngineReady
    )
  ).toBe(true);
});

test('a fit asked at one ratio and answered after the ratio moved still covers the backdrop', async ({
  page,
}) => {
  await interceptFits(page);
  await gotoLive(page);
  const cdp = await page.context().newCDPSession(page);
  const { width, height } = page.viewportSize()!;
  type Fits = { __fits: { mode: string; held: (() => void)[]; asks: number } };
  // Ask a fit at ratio 1 and hold its reply; land it once the ratio is 2, before any refit at 2 is asked.
  await page.evaluate(() => {
    (window as unknown as Fits).__fits.mode = 'hold';
    window.dispatchEvent(new Event('resize'));
  });
  await expect
    .poll(() => page.evaluate(() => (window as unknown as Fits).__fits.held.length))
    .toBe(1);
  const asks = () => page.evaluate(() => (window as unknown as Fits).__fits.asks);
  const asked = await asks();
  await cdp.send('Emulation.setDeviceMetricsOverride', {
    width,
    height,
    deviceScaleFactor: 2,
    mobile: false,
  });
  await page.evaluate(
    () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))
  );
  expect(
    await asks(),
    'the switch asked no refit, so the held reply is still the current one'
  ).toBe(asked);
  await page.evaluate(() => {
    (window as unknown as Fits).__fits.held.splice(0).forEach((reply) => reply());
    return new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
  });
  const box = await page.evaluate(() => {
    const r = document.getElementById('office-live')!.getBoundingClientRect();
    return { right: r.right, bottom: r.bottom, w: innerWidth, h: innerHeight };
  });
  expect(box.right).toBeGreaterThanOrEqual(box.w);
  expect(box.bottom).toBeGreaterThanOrEqual(box.h);
});

// One rule at every ratio (#2029): the nearest whole upscale, at least 2x where the office still lays out.
for (const [width, height, deviceScaleFactor] of [
  [1440, 900, 1],
  [1366, 768, 1],
  [1440, 900, 2],
  [1440, 900, 1.1],
  [1140, 884, 129 / 128],
  [390, 844, 3],
] as const) {
  test.describe(`the office at ${width}x${height}@${deviceScaleFactor}`, () => {
    test.use({ viewport: { width, height }, deviceScaleFactor, isMobile: deviceScaleFactor === 3 });

    test('paints each frame pixel as whole device pixels, its captions on its grid', async ({
      page,
    }) => {
      const errors = watchErrors(page);
      await gotoLive(page);
      await expect(page.locator('#office-overlay.is-on')).toBeAttached({ timeout: 10_000 });
      await expectWholeDevicePixels(page);
      const b = await officeBox(page);
      expect(b.upscale).toBeGreaterThanOrEqual(2);

      // The board's caption box lies on whole office units from the canvas's own corner.
      const board = page.locator('#office-overlay .ov-board');
      await expect(board).toBeVisible({ timeout: 10_000 });
      const rect = await board.evaluate((el) => {
        const r = el.getBoundingClientRect();
        return [r.left, r.top, r.width, r.height].map((v) => v * devicePixelRatio);
      });
      const unit = b.width / b.uw;
      for (const v of [rect[0] - b.left, rect[1] - b.top, rect[2], rect[3]]) {
        expect(Math.abs(v / unit - Math.round(v / unit)), `${v / unit} units`).toBeLessThan(0.01);
      }

      // On screen, frozen and uncovered: every upscale x upscale block on the grid is one colour.
      await page.locator('#office-pause').click();
      await page.evaluate(() =>
        document
          .querySelectorAll<HTMLElement>('body > *:not(.backdrop), #office-overlay')
          .forEach((el) => (el.style.visibility = 'hidden'))
      );
      await page.evaluate(
        () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))
      );
      const png = (await page.screenshot({ scale: 'device' })).toString('base64');
      const split = await page.evaluate(
        async ({ png, left, top, upscale }) => {
          const bytes = Uint8Array.from(atob(png), (c) => c.charCodeAt(0));
          const bmp = await createImageBitmap(new Blob([bytes], { type: 'image/png' }));
          const ctx = new OffscreenCanvas(bmp.width, bmp.height).getContext('2d')!;
          ctx.drawImage(bmp, 0, 0);
          const { data, width, height } = ctx.getImageData(0, 0, bmp.width, bmp.height);
          const pixels = new Uint32Array(data.buffer);
          const at = (x: number, y: number) => pixels[y * width + x];
          let blocks = 0;
          let mixed = 0;
          const x0 = ((Math.round(left) % upscale) + upscale) % upscale;
          const y0 = ((Math.round(top) % upscale) + upscale) % upscale;
          for (let by = y0; by + upscale <= height; by += upscale) {
            for (let bx = x0; bx + upscale <= width; bx += upscale) {
              blocks++;
              const c = at(bx, by);
              outer: for (let y = by; y < by + upscale; y++) {
                for (let x = bx; x < bx + upscale; x++) {
                  if (at(x, y) !== c) {
                    mixed++;
                    break outer;
                  }
                }
              }
            }
          }
          return { blocks, mixed };
        },
        { png, left: b.left, top: b.top, upscale: b.upscale }
      );
      expect(split.blocks).toBeGreaterThan(1000);
      expect(split.mixed, `${split.mixed} of ${split.blocks} blocks split`).toBe(0);
      expect(errors()).toEqual([]);
    });
  });
}

test('without OffscreenCanvas the page thread hosts the office, which goes live once drawn', async ({
  page,
}) => {
  const errors = watchErrors(page);
  await page.addInitScript(() => {
    delete (HTMLCanvasElement.prototype as Partial<HTMLCanvasElement>).transferControlToOffscreen;
    // This host draws in its own task before it replies, so the canvas `is-live` meets is the frame that earned it.
    const w = window as unknown as { __atLive?: { size: number[]; painted: boolean } };
    const seen = new MutationObserver(() => {
      if (!document.querySelector('.backdrop.is-live')) return;
      seen.disconnect();
      const c = document.getElementById('office-live') as HTMLCanvasElement;
      const px = c.getContext('2d')!.getImageData(0, 0, c.width, c.height).data;
      w.__atLive = { size: [c.width, c.height], painted: px.some((v) => v !== 0) };
    });
    seen.observe(document, { subtree: true, attributes: true, attributeFilter: ['class'] });
  });
  await gotoLive(page);
  const atLive = await page.evaluate(
    () => (window as unknown as { __atLive?: { size: number[]; painted: boolean } }).__atLive
  );
  expect(atLive?.size, 'is-live met the unsized default canvas').not.toEqual([300, 150]);
  expect(atLive?.painted, 'is-live met a blank canvas').toBe(true);
  await expect(page.locator('#office-overlay .ov-label').first()).toHaveText(/\S/, {
    timeout: 10_000,
  });
  const drawnHere = await page.evaluate(
    () => !!(document.getElementById('office-live') as HTMLCanvasElement).getContext('2d')
  );
  expect(drawnHere, 'a transferred canvas has no context of its own').toBe(true);
  expect(
    await page.evaluate(
      () => (window as unknown as { __pixAudioPrewarm?: string }).__pixAudioPrewarm
    ),
    'the page thread synthesizes the ♩ on its click, never at idle'
  ).toBe('idle');
  expect(errors()).toEqual([]);
});

test('the cross-component window contracts exist', async ({ page }) => {
  await gotoLive(page);
  await expect
    .poll(async () =>
      page.evaluate(() => ({
        night: typeof window.__pixNight === 'function' && typeof window.__pixNight() === 'boolean',
        hire: typeof window.__pixHire === 'function',
        lights: typeof window.__pixLights,
        revealed: window.__pixRevealed === true,
        engineReady: window.__pixEngineReady === true,
      }))
    )
    .toEqual({ night: true, hire: true, lights: 'number', revealed: true, engineReady: true });
});

test('digit keys ride between floors (scrollspy round-trip)', async ({ page }) => {
  await gotoLive(page);
  await page.keyboard.press('3');
  await expect(page.locator('[data-lift-digit]')).toHaveText('3F', { timeout: 10_000 });
  await page.keyboard.press('1');
  await expect(page.locator('[data-lift-digit]')).toHaveText('1F', { timeout: 10_000 });
  // From the bottom, so the top floor's own digit has to do the riding.
  await page.keyboard.press(String(FLOORS.length));
  await expect(page.locator('[data-lift-digit]')).toHaveText(FLOORS[0].fl, { timeout: 10_000 });
});

test('the statusline names the digit keys the floors have, and the next digit rides nowhere', async ({
  browser,
}) => {
  const context = await browser.newContext(SYNC_MOTION);
  const page = await context.newPage();
  const errors = watchErrors(page);
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await expect(page.locator('.sl__keys')).toHaveText(`keys 1–${FLOORS.length}`);
  await page.keyboard.press('1');
  await expect(page.locator('[data-lift-digit]')).toHaveText('1F');
  const before = await page.evaluate(() => window.scrollY);
  expect(before).toBeGreaterThan(0);
  await page.keyboard.press(String(FLOORS.length + 1));
  expect(await page.evaluate(() => window.scrollY)).toBe(before);
  expect(errors()).toEqual([]);
  await context.close();
});

test('the dimmer darkens statements and releases in office gaps', async ({ page }) => {
  await gotoLive(page);
  const dim = () =>
    page.evaluate(() => parseFloat(document.getElementById('dimmer')!.style.opacity || '0'));
  await page.evaluate(() =>
    document.getElementById('install')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  await expect.poll(dim).toBeGreaterThan(0.5);
  await page.evaluate(() =>
    document.querySelector('.office-gap')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  await expect.poll(dim).toBeLessThan(0.15);
  // The hero parks at 0.001 while a statement owns the viewport center.
  const heroOp = () =>
    page.evaluate(() =>
      parseFloat((document.querySelector('.hero__copy') as HTMLElement).style.opacity || '1')
    );
  await page.evaluate(() =>
    document.getElementById('install')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  await expect.poll(heroOp).toBeLessThan(0.01);
  await page.evaluate(() => window.scrollTo({ top: 0, behavior: 'instant' }));
  await expect.poll(heroOp).toBeGreaterThan(0.5);
});

test('the dimmer tracks live geometry across a Showcase channel swap', async ({ page }) => {
  await gotoLive(page);
  // Straddle the gap-2 observation hold — the reported bug's location.
  await page.evaluate(() => window.scrollTo({ top: 3763, behavior: 'instant' }));

  // Ground truth: the dimmer's own formula recomputed from LIVE rects and the
  // LIVE (possibly scroll-anchor-adjusted) scrollY, not from anything cached.
  const liveTruth = () =>
    page.evaluate(() => {
      const y = window.scrollY;
      const innerH = window.innerHeight;
      const center = y + innerH / 2;
      const reach = innerH * 0.55;
      let best = 0;
      let bestCap = 0.86;
      document.querySelectorAll<HTMLElement>('[data-lit]').forEach((el) => {
        const r = el.getBoundingClientRect();
        const top = r.top + y;
        const bottom = r.bottom + y;
        const d = center < top ? top - center : center > bottom ? center - bottom : 0;
        const p = d >= reach ? 0 : 1 - d / reach;
        if (p > best) {
          best = p;
          bestCap = el.dataset.litMax ? parseFloat(el.dataset.litMax) : 0.86;
        }
      });
      const ease = (t: number) => t * t * (3 - 2 * t);
      return bestCap * ease(best);
    });
  const pageOp = () =>
    page.evaluate(() => parseFloat(document.getElementById('dimmer')!.style.opacity || '0'));

  const channels = ['agents', 'openclaw', 'dashboard', 'meetings', 'pets', 'spaces', 'vibing'];
  for (const ch of channels) {
    await page.evaluate(
      (id) => (document.querySelector(`.dial__ch[data-ch="${id}"]`) as HTMLElement | null)?.click(),
      ch
    );
    await expect
      .poll(async () => Math.abs((await pageOp()) - (await liveTruth())), {
        message: `dimmer opacity vs live ground truth after switching to "${ch}"`,
      })
      .toBeLessThan(0.01);
  }
});

test('reduced motion shows the hero copy, and motion brings the lights back', async ({ page }) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.goto('./');
  const hero = page.locator('.hero__copy');
  const toInstall = () =>
    page.evaluate(() =>
      document.getElementById('install')!.scrollIntoView({ block: 'center', behavior: 'instant' })
    );
  const bodyHeight = () => page.evaluate(() => document.body.offsetHeight);
  const dimmer = page.locator('#dimmer');
  const dimmerLevel = () => dimmer.evaluate((el) => getComputedStyle(el).opacity);
  const expectReadout = async (level: string) =>
    expect(page.locator('[data-sl-lights]')).toHaveText(
      `lights ${Math.round((1 - Number(level)) * 100)}%`
    );

  // Loaded reduced, a body resize down the page.
  await toInstall();
  const before = await bodyHeight();
  await page.locator('.install__tab[data-tab="release"]').click();
  // teeth: a tab of the same height resizes nothing.
  expect(await bodyHeight()).not.toBe(before);
  // Past the frame that delivers the resize: measured after the scroll back up, it would fade nothing.
  await page.evaluate(
    () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))
  );
  await page.evaluate(() => window.scrollTo({ top: 0, behavior: 'instant' }));
  await expect(hero).toHaveCSS('opacity', '1');

  // Motion comes back, so the lights follow the scroll again.
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  await expect(hero).toHaveCSS('opacity', '1');
  await toInstall();
  await expect(hero).toHaveCSS('opacity', '0.001');
  const lit = await dimmerLevel();
  await expectReadout(lit);

  // Reduced while the copy is faded, then motion again at the same scroll position.
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await expect(hero).toHaveCSS('opacity', '1');
  await expect(hero).toHaveCSS('transform', 'none');
  await expect(dimmer).not.toHaveCSS('opacity', lit);
  await expectReadout(await dimmerLevel());
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  await expect(dimmer).toHaveCSS('opacity', lit);
});

test('the hero pause switch freezes the office and resumes it seamlessly', async ({ page }) => {
  const errors = watchErrors(page);
  await gotoLive(page);
  const btn = page.locator('#office-pause');
  await expect(btn).toBeVisible();
  await expect(btn).toHaveAttribute('aria-pressed', 'false');
  const shot = () =>
    page.evaluate(() => (document.getElementById('office-live') as HTMLCanvasElement).toDataURL());
  const frameW = () =>
    page.evaluate(() => (document.getElementById('office-live') as HTMLCanvasElement).width);
  await btn.click();
  await expect(btn).toHaveAttribute('aria-pressed', 'true');
  const frozen = await settledShot(page, shot);
  await aDozenFrames(page);
  expect(await shot()).toBe(frozen);
  await expect(page.locator('[data-sl-onair]')).toHaveText('❚❚ PAUSED');
  // The host draws only when asked and no loop asks while paused, so the resize
  // handler must re-render the ONE frozen frame at the new units.
  const frozenW = await frameW();
  await page.setViewportSize({ width: 500, height: 900 });
  await expect.poll(frameW).not.toBe(frozenW);
  expect(await btn.getAttribute('aria-pressed')).toBe('true');
  expect(await canvasColours(page, '#office-live')).toBeGreaterThan(0);
  const frozen2 = await settledShot(page, shot);
  await aDozenFrames(page);
  expect(await shot()).toBe(frozen2);
  await btn.focus();
  await page.keyboard.press('Enter');
  await expect(btn).toHaveAttribute('aria-pressed', 'false');
  await expect.poll(shot, { timeout: 10_000 }).not.toBe(frozen2);
  await expect(page.locator('[data-sl-onair]')).toHaveText('● LIVE');
  expect(errors()).toEqual([]);
});

/** Keeps the office's wasm from arriving until the function returned is called. */
async function holdWasm(page: Page): Promise<() => void> {
  let release!: () => void;
  const held = new Promise<void>((resolve) => (release = resolve));
  await page.context().route('**/pixtuoid_web_bg.wasm', async (route) => {
    await held;
    await route.continue();
  });
  return release;
}

test('a page paused before its office arrives shows the poster, and resuming brings the office in', async ({
  page,
}) => {
  const release = await holdWasm(page);
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  const canvas = page.locator('#office-live');
  await expect(canvas).toHaveCSS('opacity', '1');
  await page.locator('#office-pause').click();
  await expect(canvas).toHaveCSS('opacity', '0');
  release();
  // The fit is the arriving office's first act.
  await expect(canvas).toHaveAttribute('data-units', /x/, { timeout: 15_000 });
  await expect(canvas).toHaveCSS('opacity', '0');
  await page.locator('#office-pause').click();
  await expect(page.locator('.backdrop.is-live')).toBeAttached({ timeout: 15_000 });
  await expect(canvas).toHaveCSS('opacity', '1');
});

/** Dispatches each value the office's host replies with as a `host-reply` event, just before the page takes it. */
const tapHost = (page: Page) =>
  page.addInitScript(() => {
    const { set } = Object.getOwnPropertyDescriptor(Worker.prototype, 'onmessage')!;
    Object.defineProperty(Worker.prototype, 'onmessage', {
      set(handler: (_: MessageEvent) => void) {
        set!.call(this, (e: MessageEvent) => {
          window.dispatchEvent(new CustomEvent('host-reply', { detail: e.data.value }));
          handler(e);
        });
      },
    });
  });

test('a pause before the host lets the first frame through shows the poster, and resuming brings the office in', async ({
  page,
}) => {
  await tapHost(page);
  await page.addInitScript(() => {
    sessionStorage.setItem('pix-booted', '1');
    let paused = false;
    window.addEventListener('host-reply', (e) => {
      const frame = (e as CustomEvent).detail;
      // Holds every frame back until one is asked for whole, long after the first drawn, and pauses as that lands.
      if (!paused && frame?.overlay) {
        paused = true;
        document.getElementById('office-pause')!.click();
      } else if (!paused && frame?.written) frame.written = false;
    });
  });
  await page.goto('./');
  const canvas = page.locator('#office-live');
  const live = page.locator('.backdrop.is-live');
  const pause = page.locator('#office-pause');
  await expect(pause).toHaveAttribute('aria-pressed', 'true', { timeout: 15_000 });
  await expect(canvas).toHaveCSS('opacity', '0');
  await expect(live).not.toBeAttached();
  await pause.click();
  await expect(live).toBeAttached();
  await expect(canvas).toHaveCSS('opacity', '1');
});

test('each office control draws another shape once pressed, so colour is never its only cue', async ({
  page,
}) => {
  // WCAG 2.2 SC 1.4.1, https://www.w3.org/TR/WCAG22/#use-of-color.
  await page.goto('./');
  const controls = await page.locator('.office-ctl').evaluateAll((els) =>
    els.map((el) => {
      const control = el as HTMLElement;
      control.hidden = false;
      const pixels = (pressed: boolean) => {
        control.setAttribute('aria-pressed', String(pressed));
        return [...control.querySelectorAll('rect')]
          .filter((rect) => rect.checkVisibility())
          .flatMap((rect) => {
            const width = rect.width.baseVal.value;
            return Array.from({ length: width * rect.height.baseVal.value }, (_, i) => {
              const x = rect.x.baseVal.value + (i % width);
              return `${x},${rect.y.baseVal.value + Math.floor(i / width)}`;
            });
          })
          .sort();
      };
      return { id: control.id, off: pixels(false), on: pixels(true) };
    })
  );
  expect(controls).not.toEqual([]);
  for (const { id, off, on } of controls) {
    expect(on, `#${id} draws the same pixels pressed and not pressed`).not.toEqual(off);
  }
});

test('the hero ♩ sound toggle: muted by default, gesture-gated, no AudioContext until clicked', async ({
  page,
}) => {
  await page.addInitScript(() => {
    (window as unknown as { __acCount: number }).__acCount = 0;
    const Real = window.AudioContext;
    if (!Real) return;
    const Wrapped = function (this: unknown, ...args: unknown[]) {
      (window as unknown as { __acCount: number }).__acCount++;
      return new (Real as new (..._a: unknown[]) => AudioContext)(...args);
    } as unknown as typeof AudioContext;
    Wrapped.prototype = Real.prototype;
    window.AudioContext = Wrapped;
  });
  const errors = watchErrors(page);
  await gotoLive(page);
  const btn = page.locator('#office-audio');
  const acCount = () => page.evaluate(() => (window as unknown as { __acCount: number }).__acCount);
  await expect(btn).toBeVisible({ timeout: 15_000 });
  await expect(btn).toHaveAttribute('aria-pressed', 'false');
  expect(await acCount()).toBe(0);
  // In headless (no audio backend) createBuffer throws and the ♩ degrades to
  // hidden; either way, no throw and never a second AudioContext.
  await btn.click();
  await expect.poll(acCount).toBe(1);
  await page.waitForTimeout(3000); // beds synth + live ticks
  expect(await acCount()).toBe(1);
  expect(errors()).toEqual([]);
});

test('the ♩ bus holds an over-full sum under the native ceiling and passes a quiet one at unity', async ({
  page,
}) => {
  const errors = watchErrors(page);
  await gotoLive(page);
  const { ceiling, loudPeak, quietPeak } = await page.evaluate(async () => {
    const { officeDriverUrl } = (
      document.querySelector('script[data-office-driver-url]') as HTMLScriptElement
    ).dataset;
    const drv = await import(officeDriverUrl!);
    const host = await drv.officeHost();
    const { audio } = await host.open(0, document.createElement('canvas'));
    const rate = 48_000;
    // Each tone starts at `startS`; the peak is read from `fromS` on, since the spec starts the compressor's detector
    // average at 0 (https://www.w3.org/TR/webaudio-1.1/#dom-dynamicscompressornode-detector-average-slot).
    async function peak(amplitudes: number[], startS: number, fromS: number): Promise<number> {
      const ctx = new OfflineAudioContext(1, rate * 2, rate);
      const bus = drv.audioBus(ctx, audio);
      amplitudes.forEach((gain, i) => {
        const tone = new OscillatorNode(ctx, { frequency: 110 * (i + 1) });
        tone.connect(new GainNode(ctx, { gain })).connect(bus);
        tone.start(startS);
      });
      const out = (await ctx.startRendering()).getChannelData(0).subarray(fromS * rate);
      return out.reduce((a, v) => Math.max(a, Math.abs(v)), 0);
    }
    return {
      ceiling: Math.fround(10 ** (audio.ceilingDbfs / 20)),
      loudPeak: await peak([0.9, 0.9, 0.9], 0.5, 0),
      quietPeak: await peak([0.1], 0, 1),
    };
  });
  expect(loudPeak, 'a burst of three summed lanes passed the ceiling').toBeLessThanOrEqual(ceiling);
  expect(loudPeak, 'the summed lanes never reached the output').toBeGreaterThan(ceiling / 2);
  expect(quietPeak, 'a −20 dBFS tone came out scaled: the makeup gain is uncancelled').toBeCloseTo(
    0.1,
    3
  );
  expect(errors()).toEqual([]);
});

test('♩ music: the music worker streams lofi into the worklet, which plays it', async ({
  page,
}) => {
  const errors = watchErrors(page);
  await gotoLive(page);
  const { peaks, sidesDiffer } = await page.evaluate(async () => {
    const { officeDriverUrl } = (
      document.querySelector('script[data-office-driver-url]') as HTMLScriptElement
    ).dataset;
    const drv = await import(officeDriverUrl!);
    const host = await drv.officeHost();
    const office = await host.open(0, document.createElement('canvas'));
    // The controls as a tick hands them over.
    const tick = { now: Date.now(), w: 64, h: 64, draw: null };
    await office.frame({ ...tick, audio: false });
    await office.warmAudio(false);
    const { controls } = JSON.parse((await office.frame({ ...tick, audio: true })).audio).music;
    const rate = office.audio.sampleRate;
    const ctx = new OfflineAudioContext(2, rate, rate);
    const music = await drv.startMusic(ctx, office.audio.musicAheadS, Date.now(), controls);
    music.node.connect(ctx.destination);
    // The first chunk crossed worklet → worker ("need") → worklet before a quantum renders.
    await music.primed;
    const out = await ctx.startRendering();
    music.stop();
    const [left, right] = [out.getChannelData(0), out.getChannelData(1)];
    return {
      peaks: [left, right].map((side) => side.reduce((a, v) => Math.max(a, Math.abs(v)), 0)),
      sidesDiffer: left.some((v, i) => v !== right[i]),
    };
  });
  expect(Math.min(...peaks), 'a side of the worklet played no music').toBeGreaterThan(0.001);
  expect(sidesDiffer, "lofi's plate is stereo, and the worklet copied one side into both").toBe(
    true
  );
  expect(errors()).toEqual([]);
});

test('the ♩ click starts the music from the office it hears', async ({ page }) => {
  const errors = watchErrors(page);
  await gotoLive(page);
  await page.locator('#office-audio').click();
  await page.waitForFunction(
    () => (window as unknown as { __pixMusic?: string }).__pixMusic === 'playing',
    undefined,
    { timeout: 60_000 }
  );
  expect(errors()).toEqual([]);
});

test('one dropped fetch of the music wasm still lets the ♩ play', async ({ page, context }) => {
  const errors = watchErrors(page);
  let hits = 0;
  // The context's route: the music worker, not the page, fetches it.
  await context.route('**/pixtuoid_web_music_bg.wasm', (route) => {
    hits += 1;
    return hits === 1 ? route.abort() : route.continue();
  });
  await gotoLive(page);
  await page.locator('#office-audio').click();
  await page.waitForFunction(
    () => (window as unknown as { __pixMusic?: string }).__pixMusic === 'playing',
    undefined,
    { timeout: 60_000 }
  );
  expect(hits).toBeGreaterThan(1);
  expect(errors().filter((e) => !e.includes('Failed to load resource'))).toEqual([]);
});

test('every ♩ lane and one-shot reaches the speakers only through the limiter bus', async ({
  page,
}) => {
  type Wiring = { intoBus: { from: string; at: number }[]; intoDestination: string[] };
  await page.addInitScript(() => {
    const w = window as unknown as { __wiring: Wiring };
    w.__wiring = { intoBus: [], intoDestination: [] };
    const real = AudioNode.prototype.connect;
    AudioNode.prototype.connect = function (this: AudioNode, ...args: unknown[]) {
      const [to] = args;
      const from = this.constructor.name;
      if (to instanceof DynamicsCompressorNode)
        w.__wiring.intoBus.push({ from, at: performance.now() });
      if (to instanceof AudioDestinationNode) w.__wiring.intoDestination.push(from);
      return Reflect.apply(real, this, args);
    } as typeof real;
  });
  const errors = watchErrors(page);
  await gotoLive(page);
  await page.locator('#office-audio').click();
  await page.waitForFunction(
    () => (window as unknown as { __pixAudioReadyAt?: number }).__pixAudioReadyAt !== undefined,
    undefined,
    { timeout: 60_000 }
  );
  const wiring = () => page.evaluate(() => (window as unknown as { __wiring: Wiring }).__wiring);
  // The lanes connect while the buffers upload, before ready; a one-shot only after.
  const readyAt = await page.evaluate(
    () => (window as unknown as { __pixAudioReadyAt: number }).__pixAudioReadyAt
  );
  await expect
    .poll(async () => (await wiring()).intoBus.filter((c) => c.at > readyAt).length, {
      message: 'no one-shot joined the bus',
      timeout: 15_000,
    })
    .toBeGreaterThan(0);
  const { intoBus, intoDestination } = await wiring();
  expect(new Set(intoBus.map((c) => c.from))).toEqual(new Set(['GainNode']));
  expect(intoDestination, 'only the bus clamp may reach the speakers').toEqual(['WaveShaperNode']);
  expect(errors()).toEqual([]);
});

/** Has the page take its tab for a hidden one. */
const hideTab = (page: Page) =>
  page.evaluate(() => {
    Object.defineProperty(document, 'hidden', { get: () => true, configurable: true });
    document.dispatchEvent(new Event('visibilitychange'));
  });

type Sound = { __sounds: Map<AudioBufferSourceNode, number>; __askedHidden?: boolean };

/** Records in `__sounds` each one-shot the page starts, with its start, until it ends or is stopped, and in
 *  `__askedHidden` whether the last frame the page asked for was a hidden page's. */
const trackSounds = (page: Page) =>
  page.addInitScript(() => {
    const w = window as unknown as Sound;
    w.__sounds = new Map();
    const { start, stop } = AudioBufferSourceNode.prototype;
    AudioBufferSourceNode.prototype.start = function (when = 0, ...rest) {
      Reflect.apply(start, this, [when, ...rest]);
      if (this.loop) return;
      w.__sounds.set(this, when);
      this.addEventListener('ended', () => w.__sounds.delete(this));
    };
    AudioBufferSourceNode.prototype.stop = function (...args) {
      w.__sounds.delete(this);
      Reflect.apply(stop, this, args);
    };
    const { postMessage } = Worker.prototype;
    Worker.prototype.postMessage = function (msg, ...rest: unknown[]) {
      if (msg.op === 'frame') w.__askedHidden = msg.hidden;
      Reflect.apply(postMessage, this, [msg, ...rest]);
    };
  });

test('a mute ends the sounds under way, or their rest would open the next unmute', async ({
  page,
}) => {
  await trackSounds(page);
  await gotoLive(page);
  await page.locator('#office-audio').click();
  const left = await page.waitForFunction(() => {
    const { __sounds } = window as unknown as Sound;
    if (!__sounds.size) return null;
    document.getElementById('office-audio')!.click();
    return { count: __sounds.size };
  });
  expect(await left.jsonValue()).toEqual({ count: 0 });
});

test('a return to the tab ends the keys its last hidden tick queued ahead, and no sound under way', async ({
  page,
}) => {
  await trackSounds(page);
  await gotoLive(page);
  await page.locator('#office-audio').click();
  await hideTab(page);
  const back = await page.waitForFunction(() => {
    const { __sounds } = window as unknown as Sound;
    const isAhead = (sound: AudioBufferSourceNode) =>
      __sounds.get(sound)! > sound.context.currentTime;
    const sounds = [...__sounds.keys()];
    const underWay = sounds.filter((sound) => !isAhead(sound));
    if (!underWay.length || underWay.length === sounds.length) return null;
    Reflect.deleteProperty(document, 'hidden'); // shown again
    document.dispatchEvent(new Event('visibilitychange'));
    return {
      ahead: [...__sounds.keys()].filter(isAhead).length,
      cut: underWay.filter((sound) => !__sounds.has(sound)).length,
    };
  });
  expect(await back.jsonValue()).toEqual({ ahead: 0, cut: 0 });
  await page.waitForFunction(() => (window as unknown as Sound).__askedHidden === false);
});

test('a hidden tick that lands after the return to the tab leaves no key queued ahead', async ({
  page,
}) => {
  await trackSounds(page);
  await tapHost(page);
  await gotoLive(page);
  await page.locator('#office-audio').click();
  await page.evaluate(() => {
    window.addEventListener('host-reply', (e) => {
      const { plays } = JSON.parse((e as CustomEvent).detail?.audio ?? '{"plays":[]}');
      if (!plays.some((play: number[]) => play[3])) return;
      Reflect.deleteProperty(document, 'hidden'); // shown again
      document.dispatchEvent(new Event('visibilitychange'));
    });
  });
  await hideTab(page);
  const back = await page.waitForFunction(() => {
    if (document.hidden) return null;
    const { __sounds } = window as unknown as Sound;
    return { ahead: [...__sounds].filter(([s, at]) => at > s.context.currentTime).length };
  });
  expect(await back.jsonValue()).toEqual({ ahead: 0 });
});

test('background playback: a hidden tab keeps ticking, reduced-motion stops it cold', async ({
  page,
}) => {
  const errors = watchErrors(page);
  await page.addInitScript(() => {
    const w = window as unknown as { __onairLive: number };
    w.__onairLive = 0;
    document.addEventListener('pix:onair', (e) => {
      if ((e as CustomEvent).detail?.live) w.__onairLive++;
    });
  });
  await gotoLive(page);
  const btn = page.locator('#office-audio');
  await expect(btn).toBeVisible({ timeout: 15_000 });
  await btn.click();
  await page.waitForTimeout(3000); // warmup + a few ticks
  const liveFires = () =>
    page.evaluate(() => (window as unknown as { __onairLive: number }).__onairLive);
  const baseline = await liveFires();
  await hideTab(page);
  await page.waitForTimeout(2500); // ≥2 background ticks
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.waitForTimeout(2500);
  expect(await liveFires()).toBe(baseline);
  expect(errors()).toEqual([]);
});

test('the ♩ falls silent under reduced motion and plays again once the office is back', async ({
  page,
}) => {
  const errors = watchErrors(page);
  await page.addInitScript(() => {
    const w = window as unknown as { __ctxCalls: string[] };
    w.__ctxCalls = [];
    for (const m of ['resume', 'suspend'] as const) {
      const real = AudioContext.prototype[m];
      AudioContext.prototype[m] = function (this: AudioContext, ...args: []) {
        w.__ctxCalls.push(m);
        return Reflect.apply(real, this, args);
      };
    }
  });
  await gotoLive(page);
  await page.locator('#office-audio').click();
  await page.waitForFunction(
    () => (window as unknown as { __pixAudioReadyAt?: number }).__pixAudioReadyAt !== undefined,
    undefined,
    { timeout: 60_000 }
  );
  const lastCall = () =>
    page.evaluate(() => (window as unknown as { __ctxCalls: string[] }).__ctxCalls.at(-1));
  await expect.poll(lastCall).toBe('resume');
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await expect(page.locator('.backdrop')).not.toHaveClass(/\bis-live\b/, { timeout: 5_000 });
  expect(await lastCall()).toBe('suspend');
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  await expect(page.locator('.backdrop')).toHaveClass(/\bis-live\b/, { timeout: 15_000 });
  await expect.poll(lastCall).toBe('resume');
  expect(errors()).toEqual([]);
});

test('audio prewarm: the office host synthesizes at idle and the ♩ click plays it', async ({
  page,
}) => {
  const errors = watchErrors(page);
  await gotoLive(page);
  // idle callback + off-thread synthesis; generous for CI
  await page.waitForFunction(
    () => (window as unknown as { __pixAudioPrewarm?: string }).__pixAudioPrewarm === 'ready',
    undefined,
    { timeout: 60_000 }
  );
  await page.locator('#office-audio').click();
  await page.waitForFunction(
    () => (window as unknown as { __pixAudioReadyAt?: number }).__pixAudioReadyAt !== undefined,
    undefined,
    { timeout: 10_000 }
  );
  expect(errors()).toEqual([]);
});

test('a dead music worker leaves the music silent and the foley playing', async ({ page }) => {
  const errors = watchErrors(page);
  await page.route('**/music-worker.js', (route) => route.abort());
  await gotoLive(page);
  await page.locator('#office-audio').click();
  await page.waitForFunction(
    () => (window as unknown as { __pixAudioReadyAt?: number }).__pixAudioReadyAt !== undefined,
    undefined,
    { timeout: 60_000 }
  );
  await page.waitForFunction(
    () => (window as unknown as { __pixMusic?: string }).__pixMusic === 'silent',
    undefined,
    { timeout: 30_000 }
  );
  await expect(page.locator('#office-audio'), 'the ♩ stays: the foley still plays').toBeVisible();
  expect(errors()).toEqual([]);
});

test('enabling ♩ sets navigator.audioSession = playback so iOS silent mode does not mute the opt-in', async ({
  page,
}) => {
  // iOS Safari routes default WebAudio to the ambient channel (the hardware Ring/Silent switch mutes it), so the ♩ opt-in
  // sets audioSession.type to 'playback'. The API is Safari-only — mocked here to verify the WIRING.
  await page.addInitScript(() => {
    Object.defineProperty(navigator, 'audioSession', {
      value: { type: 'auto' },
      configurable: true,
      writable: true,
    });
    // Capture the category AT construction: a context inherits its routing then, so setting 'playback' afterwards ends AS
    // 'playback' yet still plays on the ambient channel — a bare end-state check would pass that broken reorder.
    const w = window as unknown as { __acTypeAtCtor: string | null };
    w.__acTypeAtCtor = null;
    const Real = window.AudioContext;
    if (!Real) return;
    const Wrapped = function (this: unknown, ...args: unknown[]) {
      w.__acTypeAtCtor = (
        navigator as unknown as { audioSession: { type: string } }
      ).audioSession.type;
      return new (Real as new (..._a: unknown[]) => AudioContext)(...args);
    } as unknown as typeof AudioContext;
    Wrapped.prototype = Real.prototype;
    window.AudioContext = Wrapped;
  });
  const errors = watchErrors(page);
  await gotoLive(page);
  const btn = page.locator('#office-audio');
  await expect(btn).toBeVisible({ timeout: 15_000 });
  const atCtor = () =>
    page.evaluate(() => (window as unknown as { __acTypeAtCtor: string | null }).__acTypeAtCtor);
  expect(
    await page.evaluate(
      () => (navigator as unknown as { audioSession: { type: string } }).audioSession.type
    )
  ).toBe('auto');
  expect(await atCtor()).toBeNull();
  await btn.click();
  await expect.poll(atCtor).toBe('playback');
  expect(errors()).toEqual([]);
});

test('a remembered ♩ choice never inverts a direct first click on the button', async ({ page }) => {
  // On a FIRST gesture that is a direct ♩ click, the remembered-"on" restore must not fire (→on) and let the button's own
  // click toggle it back (→off). Pass = playing, or gracefully hidden where WebAudio has no backend.
  const errors = watchErrors(page);
  await gotoLive(page);
  await page.evaluate(() => localStorage.setItem('pix:audio', '1'));
  await page.reload();
  await expect(page.locator('.backdrop.is-live')).toBeAttached({ timeout: 15_000 });
  const btn = page.locator('#office-audio');
  await expect(btn).toBeVisible({ timeout: 15_000 });
  await btn.click();
  await expect
    .poll(async () => {
      const pressed = await btn.getAttribute('aria-pressed');
      const hidden = await btn.evaluate((el) => (el as HTMLElement).hidden);
      return (pressed === 'true' && !hidden) || (hidden && pressed === 'false');
    })
    .toBe(true);
  const invertedBug =
    (await btn.getAttribute('aria-pressed')) === 'false' &&
    !(await btn.evaluate((el) => (el as HTMLElement).hidden));
  expect(
    invertedBug,
    'the ♩ is visible with aria-pressed=false — the restore inverted the first click'
  ).toBe(false);
  expect(errors()).toEqual([]);
});

test('a remembered ♩ choice waits for a gesture that grants activation, not an Escape', async ({
  page,
}) => {
  // HTML's activation-triggering events exclude an Escape keydown (and a touch's
  // pointerdown): restoring on one would "resume" audio that stays suspended.
  // Automated Chromium reports activation from navigation on, so the page reads
  // a stub the test flips.
  const errors = watchErrors(page);
  await page.addInitScript(() => {
    const w = window as unknown as { __activated: boolean };
    w.__activated = false;
    Object.defineProperty(navigator, 'userActivation', {
      value: {
        get isActive() {
          return w.__activated;
        },
      },
    });
  });
  await gotoLive(page);
  await page.evaluate(() => localStorage.setItem('pix:audio', '1'));
  await page.reload();
  await expect(page.locator('.backdrop.is-live')).toBeAttached({ timeout: 15_000 });
  const btn = page.locator('#office-audio');
  await expect(btn).toBeVisible({ timeout: 15_000 });
  await page.keyboard.press('Escape');
  await page.waitForTimeout(300);
  await expect(btn, 'a gesture without activation restored the remembered ♩').toHaveAttribute(
    'aria-pressed',
    'false'
  );
  await page.evaluate(() => {
    (window as unknown as { __activated: boolean }).__activated = true;
  });
  await page.keyboard.press('Shift');
  await expect
    .poll(async () => {
      const pressed = await btn.getAttribute('aria-pressed');
      const hidden = await btn.evaluate((el) => (el as HTMLElement).hidden);
      return pressed === 'true' || hidden;
    })
    .toBe(true);
  expect(errors()).toEqual([]);
});

test('t, the dracula sequence and the channel digits honour the keyboard-shortcuts switch (WCAG 2.1.4)', async ({
  page,
}) => {
  const coral = () =>
    page.evaluate(() => document.documentElement.style.getPropertyValue('--coral'));
  const channel = page.locator('[data-stage="openclaw"]');
  await page.emulateMedia(SYNC_MOTION);
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.evaluate(() => localStorage.setItem('pix-keys', 'off'));
  await page.reload();
  await page.locator('body').click({ position: { x: 5, y: 5 } });
  await expect(page.locator('body')).toBeFocused();
  await page.keyboard.press('t');
  expect(await coral()).toBe('');
  await page.keyboard.type('dracula');
  await expect(page.locator('html')).not.toHaveAttribute('data-theme', 'dracula');
  await page.locator('button.dial__ch').first().focus();
  await page.keyboard.press('2');
  await expect(channel).toBeHidden();
  await page.evaluate(() => localStorage.setItem('pix-keys', 'on'));
  await page.reload();
  await page.locator('body').click({ position: { x: 5, y: 5 } });
  await expect(page.locator('body')).toBeFocused();
  await page.keyboard.press('t');
  expect(await coral()).not.toBe('');
  await page.keyboard.type('dracula');
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dracula');
  await page.locator('button.dial__ch').first().focus();
  await page.keyboard.press('2');
  await expect(channel).toBeVisible();
});

test('WCAG 2.1.4: with the keyboard-shortcuts switch off, no character key fires a shortcut from any focus a shortcut reads', async ({
  browser,
}) => {
  const context = await browser.newContext(SYNC_MOTION);
  const page = await context.newPage();
  await page.addInitScript(() => {
    sessionStorage.setItem('pix-booted', '1');
    localStorage.setItem('pix-keys', 'off');
  });
  await page.goto('./');
  const floors = await page.locator('[data-floor]').evaluateAll((els) => els.map((el) => el.id));
  const focuses: [string, () => Promise<void>][] = [
    ['body', () => page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur())],
    ...floors.map((id): [string, () => Promise<void>] => [
      `#${id}`,
      () =>
        page.evaluate((id) => {
          const sec = document.getElementById(id)!;
          sec.setAttribute('tabindex', '-1');
          sec.focus({ preventScroll: true });
        }, id),
    ]),
    ['the statusline', () => page.locator('[data-floor-toggle]').focus()],
  ];
  for (const [name, focus] of focuses) {
    await focus();
    const before = await shortcutState(page);
    await page.keyboard.type(PRINTABLE_KEYS);
    expect.soft(await shortcutState(page), `keys typed with focus on ${name}`).toEqual(before);
  }
  await context.close();
});

test('WCAG 2.1.4: a page without the keyboard-shortcuts switch takes no character key shortcut', async ({
  page,
}) => {
  await page.emulateMedia(SYNC_MOTION);
  await page.addInitScript(() => {
    sessionStorage.setItem('pix-booted', '1');
    localStorage.setItem('pix-keys', 'on');
  });
  // The two shells whose statusline renders no switch: a wing's page and the 404.
  for (const route of ['config/', 'no-such-desk/']) {
    await page.goto(`./${route}`);
    await expect(page.locator('[data-keys-toggle]'), route).toHaveCount(0);
    const before = await shortcutState(page);
    await page.keyboard.type(`${PRINTABLE_KEYS}dracula`);
    expect.soft(await shortcutState(page), route).toEqual(before);
  }
});

test('crisp AA captions overlay the live office (name badges + neon board)', async ({ page }) => {
  const errors = watchErrors(page);
  // Lighthouse's color-contrast (axe-core 4.14.1, axe.js:29732-29739, calculateBlendedForegroundColor)
  // multiplies the text's alpha by its stacking contexts' opacity, so the captions never show at a partial one.
  await page.addInitScript(() => {
    const w = window as unknown as { __captionsOnAt?: string };
    const on = new MutationObserver(() => {
      const overlay = document.getElementById('office-overlay');
      if (!overlay?.classList.contains('is-on')) return;
      on.disconnect();
      w.__captionsOnAt = getComputedStyle(overlay).opacity;
    });
    on.observe(document, { subtree: true, attributes: true, attributeFilter: ['class'] });
  });
  await gotoLive(page);
  // The captions turn on only AFTER the reveal roll settles: wait on is-on, not merely is-live.
  await expect(page.locator('#office-overlay.is-on')).toBeAttached({ timeout: 10_000 });
  expect(
    await page.evaluate(() => (window as unknown as { __captionsOnAt?: string }).__captionsOnAt),
    'the captions turned on part-way through a fade'
  ).toBe('1');
  // 10s covers the cast's staggered walk-in at loop start.
  const label = page.locator('#office-overlay .ov-label').first();
  await expect(label).toHaveText(/\S/, { timeout: 10_000 });
  const labelFont = await label.evaluate((el) => getComputedStyle(el).fontFamily);
  expect(labelFont).toContain('Fusion Pixel 8px');
  // A glyph pixel lands on whole CSS pixels only at a multiple of the face's em.
  const labelPx = await label.evaluate((el) => parseFloat(getComputedStyle(el).fontSize));
  expect(labelPx % 8).toBe(0);
  const badge = await label.evaluate((el) => {
    const s = (el as HTMLElement).style;
    const cs = getComputedStyle(el);
    const sides = ['top', 'right', 'bottom', 'left'];
    return {
      text: el.textContent,
      inks: [s.color, s.backgroundColor, s.getPropertyValue('--ring')],
      rim: sides.map((side) => parseFloat(cs.getPropertyValue(`border-${side}-width`))),
      padding: sides.map((side) => parseFloat(cs.getPropertyValue(`padding-${side}`))),
      ring: cs.boxShadow,
    };
  });
  expect(badge.text).toMatch(/^[a-z]{2}·/);
  expect(badge.inks).not.toContain('');
  // The engine's insets in the face's pixels: the rim a border, the ring an inset
  // shadow over the padding, which holds the ring and then the gap.
  const insets = await page.evaluate(
    () =>
      (window as unknown as { __pixBadgeInsets: { rim: number; ring_w: number; gap: number } })
        .__pixBadgeInsets
  );
  const px = (n: number) => (n * labelPx) / 8;
  expect(badge.rim).toEqual(Array(4).fill(px(insets.rim)));
  expect(badge.padding).toEqual(Array(4).fill(px(insets.ring_w + insets.gap)));
  expect(badge.ring).toMatch(new RegExp(` ${px(insets.ring_w)}px inset$`));
  const brand = page.locator('#office-overlay .ov-board .ov-brow--top span').first();
  await expect(brand).toHaveText(/\S/, { timeout: 10_000 });
  const brandFont = await brand.evaluate((el) => getComputedStyle(el).fontFamily);
  expect(brandFont).toContain('Fusion Pixel 8px');
  const faces = await page.evaluate(
    async () => (await document.fonts.load('8px "Fusion Pixel 8px"', 'a')).length
  );
  expect(faces).toBeGreaterThan(0);
  expect(errors()).toEqual([]);
});

test('the neon board keeps one monospace column per char, through a flap roll', async ({
  page,
}) => {
  const errors = watchErrors(page);
  await gotoLive(page);
  await expect(page.locator('#office-overlay.is-on')).toBeAttached({ timeout: 10_000 });
  // Only a multi-segment row exercises `.ov-brow`'s `pre` (WHY on the rule).
  const mood = page.locator('#office-overlay .ov-board .ov-brow').nth(1);
  await expect.poll(() => mood.locator('span').count(), { timeout: 15_000 }).toBeGreaterThan(1);
  // scene `neon_sign.rs` FLAP_HALF_MS — one half always crosses a roll; the
  // "crossed a roll" assert below reds if the half grows.
  const samples = await mood.evaluate(async (row) => {
    const HALF_MS = 4_000;
    const probe = document.createElement('span');
    probe.textContent = 'M'.repeat(10);
    probe.style.cssText = 'position:absolute;visibility:hidden;white-space:pre';
    const out: { text: string; left: number; width: number; ch: number }[] = [];
    const t0 = performance.now();
    while (performance.now() - t0 < HALF_MS) {
      await new Promise(requestAnimationFrame);
      const spans = Array.from(row.children) as HTMLElement[];
      if (spans.length === 0) continue;
      row.appendChild(probe);
      const ch = probe.getBoundingClientRect().width / 10;
      probe.remove();
      const left = spans[0].getBoundingClientRect().left;
      const right = spans[spans.length - 1].getBoundingClientRect().right;
      out.push({ text: spans.map((c) => c.textContent).join(''), left, width: right - left, ch });
    }
    return out;
  });
  expect(samples.length).toBeGreaterThan(30);
  expect(new Set(samples.map((s) => s.text)).size, 'the window crossed a roll').toBeGreaterThan(2);
  for (const s of samples) {
    expect(Math.abs(s.width - s.text.length * s.ch), `"${s.text}"`).toBeLessThan(s.ch / 2);
    expect(Math.abs(s.left - samples[0].left), `"${s.text}"`).toBeLessThan(1);
  }
  // The context row bakes its separators the same way; one settled read covers it.
  const ctx = await page
    .locator('#office-overlay .ov-board .ov-brow')
    .nth(2)
    .evaluate((row) => {
      const spans = Array.from(row.children) as HTMLElement[];
      const left = spans[0].getBoundingClientRect().left;
      const right = spans[spans.length - 1].getBoundingClientRect().right;
      return { text: spans.map((c) => c.textContent).join(''), width: right - left };
    });
  expect(Math.abs(ctx.width - ctx.text.length * samples[0].ch), `"${ctx.text}"`).toBeLessThan(
    samples[0].ch / 2
  );
  expect(errors()).toEqual([]);
});

// The board's box is six office pixels tall: under one em a row keeps its own
// size, or the third row falls out of the box.
test('the neon board keeps its rows inside its box on a landscape phone', async ({ page }) => {
  const errors = watchErrors(page);
  await page.setViewportSize({ width: 844, height: 390 });
  await gotoLive(page);
  await expect(page.locator('#office-overlay.is-on')).toBeAttached({ timeout: 10_000 });
  const board = page.locator('#office-overlay .ov-board');
  await expect(board.locator('span').first()).toHaveText(/\S/, { timeout: 10_000 });
  expect(await board.evaluate((el) => el.scrollHeight <= el.clientHeight)).toBe(true);
  expect(errors()).toEqual([]);
});

// A face that fails to load falls back, as every site face does, never
// leaving the office uncaptioned.
test('the captions show in a fallback when their face fails to load', async ({ page }) => {
  const errors = watchErrors(page);
  let faceHits = 0;
  await page.route('**/fusion-pixel-8px*.woff2', (route) => {
    faceHits++;
    return route.abort();
  });
  await gotoLive(page);
  await expect(page.locator('#office-overlay.is-on')).toBeAttached({ timeout: 10_000 });
  await expect(page.locator('#office-overlay .ov-label').first()).toHaveText(/\S/, {
    timeout: 10_000,
  });
  expect(faceHits, 'the face fetch was aborted').toBeGreaterThan(0);
  // The one error is the aborted fetch itself.
  expect(errors().filter((e) => !e.includes('net::ERR_FAILED'))).toEqual([]);
});

test('reduced motion hides the caption overlay (still poster, no captions)', async ({
  browser,
}) => {
  const context = await browser.newContext({ reducedMotion: 'reduce' });
  const page = await context.newPage();
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await expect(page.locator('.backdrop.is-live')).not.toBeAttached();
  await expect(page.locator('#office-overlay.is-on')).not.toBeAttached();
  await expect(page.locator('#office-overlay')).toBeHidden();
  await context.close();
});

test('the install Copy click hires without breaking the page', async ({ page, context }) => {
  await context.grantPermissions(['clipboard-write']);
  const errors = watchErrors(page);
  await gotoLive(page);
  await page.evaluate(() =>
    document.getElementById('install')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  const copy = page.locator('.install__panel.is-active .install__copy');
  await copy.click();
  // The copy flash proves the click handler ran to completion — the post-copy
  // pix:install-copy dispatch didn't throw.
  await expect(copy).toHaveText(/Copied|Select & copy/);
  expect(errors()).toEqual([]);
});

test('the hire cap stops the receipt at 3 but keeps hiring every time', async ({
  page,
  context,
}) => {
  // The engine's own bool return is the ONE admission signal — no JS-side
  // mirror of `VisitorHires::MAX_LIVE` to drift out of lockstep.
  await context.grantPermissions(['clipboard-write']);
  const errors = watchErrors(page);
  await gotoLive(page);
  await page.evaluate(() =>
    document.getElementById('install')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  await page.evaluate(() => {
    (window as unknown as { __hired: string[] }).__hired = [];
    document.addEventListener('pix:hired', (e) =>
      (window as unknown as { __hired: string[] }).__hired.push(
        (e as CustomEvent<{ name: string }>).detail.name
      )
    );
    // Instrument the REAL Office.hire() BEFORE any copy fires — it must forward
    // its bool return, or the admission signal gating pix:hired goes missing.
    const real = window.__pixHire!;
    (window as unknown as { __hireResults: boolean[] }).__hireResults = [];
    window.__pixHire = async function () {
      const admitted = await real();
      (window as unknown as { __hireResults: boolean[] }).__hireResults.push(admitted);
      return admitted;
    };
  });
  const copy = page.locator('.install__panel.is-active .install__copy');
  for (let i = 0; i < 4; i++) {
    await copy.click();
    // wait for THIS click's hire() result before firing the next — the
    // clipboard-write → pix:install-copy → hire() chain is async.
    await expect
      .poll(() =>
        page.evaluate(
          () => (window as unknown as { __hireResults: boolean[] }).__hireResults.length
        )
      )
      .toBe(i + 1);
  }
  await expect
    .poll(() => page.evaluate(() => (window as unknown as { __hired: string[] }).__hired))
    .toEqual(['cc·yours', 'cc·yours', 'cc·yours']);
  expect(
    await page.evaluate(() => (window as unknown as { __hireResults: boolean[] }).__hireResults)
  ).toEqual([true, true, true, false]);
  expect(errors()).toEqual([]);
});

test('reduced motion: an install copy writes the clipboard but hires nobody', async ({
  browser,
}) => {
  const context = await browser.newContext({
    reducedMotion: 'reduce',
    permissions: ['clipboard-read', 'clipboard-write'],
  });
  const page = await context.newPage();
  const errors = watchErrors(page);
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await expect(page.locator('.backdrop.is-live')).not.toBeAttached();
  await page.evaluate(() => {
    (window as unknown as { __hired: string[] }).__hired = [];
    document.addEventListener('pix:hired', (e) =>
      (window as unknown as { __hired: string[] }).__hired.push(
        (e as CustomEvent<{ name: string }>).detail.name
      )
    );
  });
  await page.evaluate(() =>
    document.getElementById('install')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  const copy = page.locator('.install__panel.is-active .install__copy');
  await copy.click();
  await expect(copy).toHaveText(/Copied|Select & copy/);
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe('brew install pixtuoid');
  await page.waitForTimeout(500); // settle window: no late/async hire lands
  expect(await page.evaluate(() => (window as unknown as { __hired: string[] }).__hired)).toEqual(
    []
  );
  expect(errors()).toEqual([]);
  await context.close();
});

test('the nav links the docs, the blog, the App floor, GitHub and the install floor, from any page', async ({
  page,
}) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  for (const path of ['./', './config/']) {
    await page.goto(path);
    const links = await page
      .locator('#nav-links a')
      .evaluateAll((as) => as.map((a) => a.getAttribute('href')));
    expect(links, path).toEqual([
      ...docs.map((d) => `/${d.route}`),
      `/${BLOG_ROUTE}`,
      `/#${floorById('app').id}`,
      REPO,
      `/#${floorById('install').id}`,
    ]);
  }
});

test("the footer links the project's Discord invite", async ({ page }) => {
  await page.goto('./');
  await expect(page.locator(`.footer a[href="${DISCORD}"]`)).toHaveText('Discord');
});

test('docs pages keep the sticky nav with its links', async ({ page }) => {
  const errors = watchErrors(page);
  await page.goto('./config/');
  const nav = page.locator('.nav');
  await expect(nav).not.toHaveClass(/nav--floating/);
  await expect
    .poll(() => page.evaluate(() => getComputedStyle(document.querySelector('.nav')!).position))
    .toBe('sticky');
  await expect(page.locator('#nav-links .nav__install')).toBeVisible();
  expect(errors()).toEqual([]);
});

test('how it works: every recorded hook fills each stop through the real decoder and reducer, legible in every theme', async ({
  page,
}) => {
  test.setTimeout(120_000);
  const errors = watchErrors(page);
  const out = (stop: string) => page.locator(`[data-stop="${stop}"] .fig-journey__out`);
  for (const theme of VALID_THEMES) {
    const hooks = await gotoJourney(page, `?theme=${theme}`);
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    const count = await hooks.count();
    expect(count, 'a journey of more than one hook').toBeGreaterThan(1);
    for (let i = 0; i < count; i++) {
      await hooks.nth(i).click();
      // The next hook opens once every stop has shown this one.
      await expect(hooks.nth((i + 1) % count)).toBeEnabled();
      // journey.js fills the stops by role, a copy of JOURNEY_STOPS no build checks.
      for (const stop of JOURNEY_STOPS) {
        await expect(page.locator(`[data-stop="${stop}"]`), `hook ${i}: ${stop}`).toHaveClass(
          /is-lit/
        );
      }
      const stamps = await out('shim').locator('.fig-journey__stamp').allTextContents();
      expect(stamps.length, `hook ${i}: the shim's stamps are marked`).toBeGreaterThan(0);
      const agent = (await out('agent').textContent())!;
      for (const stamp of stamps) {
        expect(agent, `hook ${i}: the agent's own line`).not.toContain(stamp.split(':')[0].trim());
      }
      expect(JSON.parse((await out('decoder').textContent())!).length).toBeGreaterThan(0);
      const slots = JSON.parse((await out('office').textContent())!);
      expect(slots.length, `hook ${i}: the one session in the office`).toBe(1);
      if (i < count - 1)
        expect(slots[0].desk, `hook ${i}: the session sits at a desk`).not.toBeNull();
      if (i === count - 1) expect(slots[0].exiting_at, 'the last hook ends it').not.toBeNull();
      if (i === 0) {
        expect(await canvasColours(page, '.fig-journey__office')).toBeGreaterThan(0);
        expect(
          await wholeUpscaleBox(page, '.fig-journey__office'),
          'a whole-CSS-pixel box that is the frame at its whole upscale'
        ).toBe(true);
        await page.locator('.fig-journey__why summary').first().click();
        for (const selector of [
          '.fig-journey__hook:not(:disabled)',
          '.fig-journey__hook:not(:disabled) .fig-journey__n',
          '.fig-journey__name',
          '.fig-journey__what',
          '.fig-journey__why summary',
          '.fig-journey__why[open] p',
          '.fig-journey__out',
          '.fig-journey__stamp',
        ]) {
          const ratio = await paintedContrast(page, selector);
          expect(
            ratio,
            `${theme} ${selector}: WCAG AA floor is ${AA_TEXT}:1; measured ${ratio.toFixed(2)}:1`
          ).toBeGreaterThanOrEqual(AA_TEXT);
        }
        // Safari makes no scrolling box a tab stop by itself (https://dequeuniversity.com/rules/axe/4.11/scrollable-region-focusable).
        await expect(out('agent')).toHaveAttribute('tabindex', '0');
      }
    }
  }
  expect(errors()).toEqual([]);
});

test('how it works on a 320px-wide 1x screen: the office still lays out', async ({ browser }) => {
  const context = await browser.newContext({
    viewport: { width: 320, height: 700 },
    deviceScaleFactor: 1,
  });
  const page = await context.newPage();
  await gotoJourney(page);
  const office = page.locator('.fig-journey__office');
  await office.scrollIntoViewIfNeeded();
  // An office too small to lay out is one fill; a laid-out one has many colours.
  await expect.poll(() => canvasColours(page, '.fig-journey__office')).toBeGreaterThan(1);
  await context.close();
});

test('how it works: the hooks stay inside the article, beside the office or below it', async ({
  page,
}) => {
  // A phone, a 1x laptop whose article is narrower than the office and its widest hook, and a desktop.
  for (const width of [390, 1001, 1280]) {
    await page.setViewportSize({ width, height: 800 });
    const hooks = await gotoJourney(page);
    const fig = (await page.locator('.fig--journey').boundingBox())!;
    for (const box of await hooks.evaluateAll((els) =>
      els.map((e) => {
        const r = e.getBoundingClientRect();
        return { left: r.left, right: r.right };
      })
    )) {
      expect(box.left, `${width}px`).toBeGreaterThanOrEqual(fig.x);
      expect(box.right, `${width}px`).toBeLessThanOrEqual(fig.x + fig.width);
    }
  }
});

test('how it works: a change of device-pixel ratio refits the office to a whole upscale', async ({
  page,
}) => {
  // The test sets the ratio, and fires `change` on each resolution query the page asked for.
  await page.addInitScript(() => {
    const lists: MediaQueryList[] = [];
    (window as unknown as { __ratios: MediaQueryList[] }).__ratios = lists;
    const ask = window.matchMedia.bind(window);
    window.matchMedia = (query: string) => {
      const list = ask(query);
      if (query.startsWith('(resolution:')) lists.push(list);
      return list;
    };
  });
  await page.setViewportSize({ width: 1280, height: 720 });
  await gotoJourney(page);
  await expect
    .poll(() => wholeUpscaleBox(page, '.fig-journey__office'), { message: 'at 1x' })
    .toBe(true);
  await page.evaluate(() => {
    Object.defineProperty(window, 'devicePixelRatio', { value: 2, configurable: true });
    // Each change asks for the next ratio's query, so only the lists asked so far fire.
    for (const list of [...(window as unknown as { __ratios: MediaQueryList[] }).__ratios]) {
      list.dispatchEvent(new Event('change'));
    }
  });
  await expect
    .poll(() => wholeUpscaleBox(page, '.fig-journey__office'), { message: 'at 2x' })
    .toBe(true);
});

test('how it works: a hook sent from the keyboard leaves focus on the next one', async ({
  page,
}) => {
  // Short enough that the hooks leave view as the reader follows the stops.
  await page.setViewportSize({ width: 1280, height: 480 });
  const hooks = await gotoJourney(page);
  await hooks.first().focus();
  await page.keyboard.press('Enter');
  await page
    .locator('[data-stop="office"]')
    .evaluate((el) => el.scrollIntoView({ behavior: 'instant', block: 'center' }));
  await expect(hooks.nth(1)).toBeFocused();
  const box = (await hooks.nth(1).boundingBox())!;
  expect(box.y + box.height, 'the hand-off left the hook out of view, above').toBeLessThan(0);
  // A reader who moves focus while the stops fill keeps it there.
  await page.keyboard.press('Enter');
  const why = page.locator('.fig-journey__why summary').first();
  await why.focus();
  await expect(hooks.nth(2)).toBeEnabled();
  await expect(why).toBeFocused();
});

test('how it works without script: its stops read as prose, each why folded, and no player', async ({
  browser,
}) => {
  const context = await browser.newContext({ javaScriptEnabled: false });
  const page = await context.newPage();
  await page.goto('./how-it-works/');
  await expect(page.locator('.fig-journey__stop')).toHaveCount(JOURNEY_STOPS.length);
  await expect(page.locator('.fig-journey__what').first()).toBeVisible();
  await expect(page.locator('.fig-journey__why').first()).not.toHaveAttribute('open');
  await expect(page.locator('.fig-journey__player')).toHaveCount(0);
  await context.close();
});

test('how it works without its wasm: the player it began is taken down, and the stops stay prose', async ({
  page,
}) => {
  await page.route('**/wasm/pixtuoid_web*', (route) => route.abort());
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./how-it-works/');
  const player = page.locator('.fig-journey__player');
  // The player goes up before the office opens, and down once the office driver's retries give up.
  await expect(player).toHaveCount(1, { timeout: 15_000 });
  await expect(player).toHaveCount(0, { timeout: 15_000 });
  await expect(page.locator('.fig-journey__what').first()).toBeVisible();
});

test('how it works: the last hook walks its session out, so the next seats a fresh one', async ({
  page,
}) => {
  const hooks = await gotoJourney(page);
  const office = page.locator('[data-stop="office"] .fig-journey__out');
  const count = await hooks.count();
  for (let i = 0; i < count; i++) {
    await hooks.nth(i).click();
    await expect(hooks.nth((i + 1) % count)).toBeEnabled();
    // The session's one read, which a slot revived in place would still show.
    if (i === count - 2) await expect(office).toContainText('"tool_call_count": 1');
  }
  // Only the hooks move the clock, so the last one's jump alone takes the ended session past its sweep.
  await hooks.first().click();
  await expect(hooks.nth(1)).toBeEnabled();
  await expect(office).toContainText('"tool_call_count": 0');
});

test('how it works: a hook lands, and the office draws a still of it', async ({ page }) => {
  const hooks = await gotoJourney(page);
  const office = page.locator('.fig-journey__office');
  const shot = async () => (await office.screenshot()).toString('base64');
  const before = await settledShot(page, shot);
  await hooks.first().click();
  await expect(hooks.nth(1)).toBeEnabled();
  await expect(page.locator('[data-stop="office"] .fig-journey__out')).toContainText('"label"');
  // The empty office's still gives way to the still of the session it seated.
  expect(await settledShot(page, shot)).not.toBe(before);
});

test('at the narrowest width that lays the nav out as a wide bar, its items sit on one line, in order, inside the bar', async ({
  page,
}) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  const isWideBar = () =>
    page.locator('#nav-burger').evaluate((el) => getComputedStyle(el).display === 'none');
  const cdp = await page.context().newCDPSession(page);
  let gutters = 0;
  for (const [path, height] of [
    // Short enough that OfficeBackdrop's office controls take a gutter from the home page's bar row,
    // in the viewports narrow enough for them: a 20px default's wide bar starts past those.
    ['./', 340],
    ['./', 600],
    ['./config/', 600],
  ] as const) {
    await page.goto(path);
    // Nav.astro's breakpoint comment says why a default font size (CDP's "Set default font sizes",
    // https://github.com/ChromeDevTools/devtools-protocol/blob/59b37a05c46c7675ce407249dbc94ce696e88e40/json/browser_protocol.json#L24717-L24718)
    // moves only part of the bar: 12px and 20px sit either side of 16px, where its px and em halves
    // meet.
    for (const fontSize of [12, 16, 20]) {
      await cdp.send('Page.setFontSizes', { fontSizes: { standard: fontSize } });
      // A wider viewport only gives the bar more room, so the narrowest width that lays it out
      // decides.
      const width = await firstWidthWhere(page, height, isWideBar);
      const row = await page.evaluate(() => {
        const inner = document.querySelector<HTMLElement>('.nav__inner')!;
        const pad = getComputedStyle(inner);
        const items = [...inner.children]
          .flatMap((el) => (el.id === 'nav-links' ? [...el.children] : [el]))
          .filter((el) => el.getClientRects().length > 0)
          .map((el) => {
            const box = el.getBoundingClientRect();
            const range = document.createRange();
            range.selectNodeContents(el);
            const tops = [...range.getClientRects()].map((r) => r.top);
            return {
              name: (el as HTMLElement).innerText.trim(),
              left: box.left,
              right: box.right,
              // A wrapped line starts at least a font size below the one above it.
              wraps:
                Math.max(...tops) - Math.min(...tops) >= parseFloat(getComputedStyle(el).fontSize),
            };
          });
        // The content box: the gutter is padding, which the bar's items stay out of.
        const box = inner.getBoundingClientRect();
        return {
          rootPx: parseFloat(getComputedStyle(document.documentElement).fontSize),
          left: box.left + parseFloat(pad.paddingLeft),
          right: box.right - parseFloat(pad.paddingRight),
          gutter: parseFloat(pad.paddingInlineEnd) > parseFloat(pad.paddingInlineStart),
          items,
        };
      });
      const where = `${path} at ${width}×${height}px, a ${fontSize}px default`;
      expect(row.rootPx, `${where}: the default reached the page`).toBe(fontSize);
      if (row.gutter) gutters += 1;
      expect(row.items[0].left, where).toBeGreaterThanOrEqual(row.left);
      expect(row.items.at(-1)!.right, where).toBeLessThanOrEqual(row.right);
      for (const [i, item] of row.items.entries()) {
        expect(item.wraps, `${where}: "${item.name}" wraps`).toBe(false);
        if (i > 0) {
          expect(item.left, `${where}: "${item.name}" overlaps`).toBeGreaterThanOrEqual(
            row.items[i - 1].right
          );
        }
      }
    }
  }
  // teeth: with no bar in the gutter, the office controls' case would go unchecked.
  expect(gutters, "bars that take the office controls' gutter").toBeGreaterThan(0);
});

test('reduced motion stays on the still poster without errors', async ({ browser }) => {
  const context = await browser.newContext({ reducedMotion: 'reduce' });
  const page = await context.newPage();
  const errors = watchErrors(page);
  const wasmRequests: string[] = [];
  const clips: string[] = [];
  page.on('request', (r) => {
    if (r.url().includes('/wasm/')) wasmRequests.push(r.url());
    if (r.resourceType() === 'media') clips.push(r.url());
  });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await expect(page.locator('.backdrop__poster')).toBeVisible();
  // By network-idle a would-be boot would have fetched the wasm glue and
  // published __pixHire — assert neither happened.
  await page.waitForLoadState('networkidle');
  expect(wasmRequests).toEqual([]);
  await expect(page.locator('.backdrop.is-live')).not.toBeAttached();
  // Reduced motion is the ONLY path that hides the pause switch — nothing
  // auto-animates here.
  await expect(page.locator('#office-pause')).toBeHidden();
  const video = page.locator('[data-stage="agents"] video');
  await expect(video).toHaveAttribute('controls', '');
  await expect.poll(() => video.evaluate((v) => (v as HTMLVideoElement).paused)).toBe(true);
  const proofVid = page.locator('.proof__video--wide');
  await page.evaluate(() =>
    document.getElementById('proof')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  // The poster first: it auto-waits for the observers, so the fetches below
  // are read AFTER they had their chance to play the clip.
  await expect(proofVid).toHaveAttribute('poster', /proof-poster/);
  await expect.poll(() => proofVid.evaluate((v) => (v as HTMLVideoElement).paused)).toBe(true);
  expect(clips).toEqual([]);
  expect(errors()).toEqual([]);
  await context.close();
});

test('wasm fetch failure keeps the still poster without an uncaught error', async ({ browser }) => {
  // The pause control must stay present even so: it governs the wasm-independent ambient motion
  // (ticker/dust/clips), which a dead office must not strand uncontrollable (#456).
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = watchErrors(page);
  await page.route('**/wasm/**', (r) => r.abort());
  const wasmTried: string[] = [];
  page.on('request', (r) => {
    if (r.url().includes('/wasm/')) wasmTried.push(r.url());
  });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  // the boot is deferred to load+idle — wait until it actually attempted the fetch
  await expect.poll(() => wasmTried.length, { timeout: 15_000 }).toBeGreaterThan(0);
  await page.waitForLoadState('networkidle');
  await expect(page.locator('.backdrop__poster')).toBeVisible();
  await expect(page.locator('.backdrop.is-live')).not.toBeAttached();
  await expect(page.locator('[data-sl-onair]')).toHaveText('○ STATIC');
  const pauseBtn = page.locator('#office-pause');
  await expect(pauseBtn).toBeVisible();
  const paused = page.evaluate(
    () =>
      new Promise<boolean>((resolve) => {
        document.addEventListener('pix:paused', (e) => resolve((e as CustomEvent).detail.paused), {
          once: true,
        });
      })
  );
  await pauseBtn.click();
  expect(await paused).toBe(true);
  await expect(pauseBtn).toHaveAttribute('aria-pressed', 'true');
  expect(errors().filter((e) => !e.includes('Failed to load resource'))).toEqual([]);
  await context.close();
});

test('a transient wasm-fetch drop self-heals: the office still goes live via retry', async ({
  browser,
}) => {
  // Abort ONLY the FIRST pixtuoid_web_bg.wasm request (the big binary, the likeliest drop) and let every retry through:
  // one dropped fetch used to reject the shared wasm init and strand the office until a reload.
  const context = await browser.newContext();
  const page = await context.newPage();
  const errors = watchErrors(page);
  let wasmHits = 0;
  let abortedFirst = false;
  await page.route('**/pixtuoid_web_bg.wasm', (route) => {
    wasmHits += 1;
    if (wasmHits === 1) {
      abortedFirst = true;
      return route.abort();
    }
    return route.continue();
  });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await expect(page.locator('.backdrop.is-live')).toBeAttached({ timeout: 20_000 });
  await expect(page.locator('[data-sl-onair]')).toHaveText('● LIVE', { timeout: 10_000 });
  expect(abortedFirst).toBe(true);
  expect(wasmHits).toBeGreaterThan(1);
  expect(errors().filter((e) => !e.includes('Failed to load resource'))).toEqual([]);
  await context.close();
});

test('#671 cross-trigger recovery: after the hero exhausts its retries, a later VIBING boot re-attempts and comes up', async ({
  page,
}) => {
  // Fail the hero's 3 attempts (initial + 2 retries) — VIBING is below the fold,
  // so it only boots after the network recovers, off the nulled shared promise.
  const errors = watchErrors(page);
  let wasmHits = 0;
  await page.route('**/pixtuoid_web_bg.wasm', (route) => {
    wasmHits += 1;
    if (wasmHits <= 3) return route.abort();
    return route.continue();
  });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await expect
    .poll(() => page.evaluate(() => window.__pixOfficeHost === null), { timeout: 15_000 })
    .toBe(true);
  await expect(page.locator('.backdrop.is-live')).not.toBeAttached();
  await page.evaluate(() =>
    document.getElementById('studio')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  await expect
    .poll(() => canvasColours(page, '[data-vibing-canvas]'), { timeout: 15_000 })
    .toBeGreaterThan(0);
  expect(await page.evaluate(() => window.__pixOfficeHost !== null)).toBe(true);
  expect(wasmHits).toBeGreaterThan(3);
  expect(errors().filter((e) => !e.includes('Failed to load resource'))).toEqual([]);
});

test('key vocabulary: digits ride globally, typing surfaces stay guarded, t keeps its gate', async ({
  page,
}) => {
  await gotoLive(page);
  await page.keyboard.press('3');
  await expect(page.locator('[data-lift-digit]')).toHaveText('3F', { timeout: 10_000 });
  await page.locator('#office-pause').focus();
  await page.keyboard.press('1');
  await expect(page.locator('[data-lift-digit]')).toHaveText('1F', { timeout: 10_000 });
  await page.locator('#office-pause').focus();
  await page.evaluate(() => document.documentElement.style.removeProperty('--coral'));
  await page.keyboard.press('t');
  expect(
    await page.evaluate(() => document.documentElement.style.getPropertyValue('--coral'))
  ).toBe('');
  // Last, since reduced motion hides #office-pause, which the steps above focus.
  await page.emulateMedia(SYNC_MOTION);
  await page.evaluate(() => {
    const inp = document.createElement('input');
    document.body.appendChild(inp);
    inp.focus();
  });
  const before = await page.evaluate(() => window.scrollY);
  await page.keyboard.press('3');
  expect(await page.evaluate(() => window.scrollY)).toBe(before);
});

test('statusline install chip is a link that jumps to Install (href, scroll, keyboard)', async ({
  page,
}) => {
  const errors = watchErrors(page);
  await gotoLive(page);
  const link = page.locator('#sl-install [data-sl-install-link]');
  expect(await link.evaluate((el) => el.tagName)).toBe('A');
  await expect(link).toHaveAttribute('href', '#install');
  await expect(link).toHaveAttribute('aria-label', 'Jump to the install section');
  await expect(page.locator('#sl-install .sl__copy-label')).toHaveText('install');
  await expect(page.locator('#sl-install .sl__stars')).toBeVisible();

  await link.click();
  await expect
    .poll(() =>
      page.evaluate(() => document.getElementById('install')!.getBoundingClientRect().top)
    )
    .toBeLessThan(50);
  expect(await page.evaluate(() => document.activeElement && document.activeElement.id)).toBe(
    'install'
  );

  await page.evaluate(() => window.scrollTo({ top: 0, behavior: 'instant' }));
  await link.focus();
  await page.keyboard.press('Enter');
  await expect
    .poll(() =>
      page.evaluate(() => document.getElementById('install')!.getBoundingClientRect().top)
    )
    .toBeLessThan(50);
  expect(errors()).toEqual([]);
});

test('statusline install chip: reduced motion jumps instantly (no smooth scroll)', async ({
  browser,
}) => {
  const context = await browser.newContext({ reducedMotion: 'reduce' });
  const page = await context.newPage();
  const errors = watchErrors(page);
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.locator('#sl-install [data-sl-install-link]').click();
  await expect
    .poll(() =>
      page.evaluate(() => document.getElementById('install')!.getBoundingClientRect().top)
    )
    .toBeLessThan(50);
  expect(errors()).toEqual([]);
  await context.close();
});

test('statusline install chip on mobile: label stays readable at rest, flash swaps to the glyph', async ({
  page,
  context,
}) => {
  await context.grantPermissions(['clipboard-write']);
  const errors = watchErrors(page);
  await page.addInitScript(() => {
    (window as unknown as { __chipPulses: number }).__chipPulses = 0;
    document.addEventListener('animationstart', (e) => {
      if ((e as AnimationEvent).animationName === 'chip-pulse') {
        (window as unknown as { __chipPulses: number }).__chipPulses++;
      }
    });
  });
  await gotoLive(page);
  await page.setViewportSize({ width: 375, height: 800 });
  const chip = page.locator('#sl-install .sl__copy');
  const label = page.locator('#sl-install .sl__copy-label');
  const flashIcon = page.locator('#sl-install .sl__copy-icon-flash');
  await expect(chip).not.toHaveClass(/is-flash/);
  await expect(flashIcon).toBeHidden();
  await expect(label).toBeVisible();
  await expect(label).toHaveText('install');

  await page.evaluate(() =>
    document.getElementById('install')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  await page.locator('.install__panel.is-active .install__copy').click();

  await expect(chip).toHaveClass(/is-flash/);
  await expect(flashIcon).toBeVisible();
  await expect(label).toBeHidden();
  await expect(page.locator('#sl-install .sl__copy-label')).toHaveText('install', {
    timeout: 8_000,
  });
  await expect(chip).not.toHaveClass(/is-flash/);
  await expect(flashIcon).toBeHidden();
  // ONE pulse: only the hire-receipt flash fires (the chip has no copy flash).
  expect(
    await page.evaluate(() => (window as unknown as { __chipPulses: number }).__chipPulses)
  ).toBe(1);
  expect(errors()).toEqual([]);
});

test('statusline install chip: the ★ star segment renders the pinned count, never a literal null/undefined', async ({
  page,
}) => {
  // `just site-e2e` and CI both build with GH_STARS_E2E — a build made without it fails here, and the broad shape
  // guard keeps the stringified-null class red.
  await gotoLive(page);
  const stars = page.locator('#sl-install .sl__stars');
  await expect(stars).toBeVisible();
  await expect(stars).toHaveText(`★ ${E2E_STAR_COUNT}`);
  await expect(stars).toHaveText(/^\s*★\s*\d+\s*$/);
});

test('WCAG 2.1.4: the keyboard-shortcuts switch turns the digit shortcuts off, then back on', async ({
  page,
}) => {
  await page.emulateMedia(SYNC_MOTION);
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.keyboard.press('2');
  await expect(page.locator('[data-lift-digit]')).toHaveText('2F', { timeout: 10_000 });
  await page.locator('[data-floor-toggle]').click();
  await expect(keysToggle(page)).toHaveAccessibleDescription(`keys 1–${FLOORS.length}`);
  await keysToggle(page).click();
  await expect(keysToggle(page)).toHaveAttribute('aria-checked', 'false');
  const before = await page.evaluate(() => window.scrollY);
  await page.keyboard.press('3');
  expect(await page.evaluate(() => window.scrollY)).toBe(before);
  expect(await page.evaluate(() => localStorage.getItem('pix-keys'))).toBe('off');
  await keysToggle(page).click();
  await expect(keysToggle(page)).toHaveAttribute('aria-checked', 'true');
  await page.keyboard.press('3');
  await expect(page.locator('[data-lift-digit]')).toHaveText('3F', { timeout: 10_000 });
});

const blockSiteData = (page: Page) =>
  page.addInitScript(() => {
    const blocked = () => {
      throw new DOMException('persistence blocked', 'SecurityError');
    };
    Storage.prototype.getItem = blocked;
    Storage.prototype.setItem = blocked;
  });

test('WCAG 2.1.4: with site data blocked, the keyboard-shortcuts switch still turns the shortcuts off and shows their state', async ({
  browser,
}) => {
  const context = await browser.newContext(SYNC_MOTION);
  const page = await context.newPage();
  await blockSiteData(page);
  await page.goto('./');
  await page.locator('[data-floor-toggle]').click();
  await expect(keysToggle(page)).toHaveAttribute('aria-checked', 'true');
  await keysToggle(page).click();
  await expect(keysToggle(page)).toHaveAttribute('aria-checked', 'false');
  const before = await page.evaluate(() => window.scrollY);
  await page.keyboard.press('3');
  expect(await page.evaluate(() => window.scrollY)).toBe(before);
  await keysToggle(page).click();
  await expect(keysToggle(page)).toHaveAttribute('aria-checked', 'true');
  await page.keyboard.press('3');
  await expect(page.locator('[data-lift-digit]')).toHaveText('3F', { timeout: 10_000 });
  await context.close();
});

test('WCAG 2.1.4: the keyboard-shortcuts switch follows a toggle made in another tab', async ({
  browser,
}) => {
  const context = await browser.newContext(SYNC_MOTION);
  await context.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  const [mine, other] = [await context.newPage(), await context.newPage()];
  await mine.goto('./');
  await other.goto('./');
  await mine.locator('[data-floor-toggle]').click();
  await other.locator('[data-floor-toggle]').click();
  await expect(keysToggle(mine)).toHaveAttribute('aria-checked', 'true');
  await keysToggle(other).click();
  await expect(keysToggle(mine)).toHaveAttribute('aria-checked', 'false');
  const before = await mine.evaluate(() => window.scrollY);
  await mine.keyboard.press('3');
  expect(await mine.evaluate(() => window.scrollY)).toBe(before);
  await keysToggle(other).click();
  await expect(keysToggle(mine)).toHaveAttribute('aria-checked', 'true');
  await mine.keyboard.press('3');
  await expect(mine.locator('[data-lift-digit]')).toHaveText('3F', { timeout: 10_000 });
  await context.close();
});

test('the clock forces night after hours and clears on an explicit theme act', async ({ page }) => {
  await page.clock.setFixedTime(new Date('2026-01-01T23:00:00'));
  await page.emulateMedia({ colorScheme: 'light' }); // the clock must win over a light OS
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.evaluate(() => localStorage.removeItem('pix-theme'));
  await page.reload();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'night');
  await expect(page.locator('html')).toHaveAttribute('data-clock-night', '1');
  await page.locator('#theme-toggle').click();
  await expect(page.locator('html')).not.toHaveAttribute('data-clock-night', '1');
  await page.clock.setFixedTime(new Date('2026-01-01T12:00:00'));
  await page.evaluate(() => localStorage.removeItem('pix-theme'));
  await page.reload();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'day');
});

test('first visit: boot intro auto-runs, reveals the page, seeds the gate', async ({ page }) => {
  await page.goto('./'); // NO pix-booted seed — the real first visit
  await expect(page.locator('#boot')).toBeVisible();
  const heldBySplash = page.locator('.hero :is(.hl, .cursor)');
  await expect(heldBySplash).toHaveCount(2);
  for (const el of await heldBySplash.all())
    await expect(el).toHaveCSS('animation-play-state', 'paused');
  await expect(page.locator('html')).not.toHaveAttribute('data-booting', '1', { timeout: 10_000 });
  for (const el of await heldBySplash.all())
    await expect(el).toHaveCSS('animation-play-state', 'running');
  await expect.poll(() => page.evaluate(() => sessionStorage.getItem('pix-booted'))).toBe('1');
  expect(
    await page.evaluate(() => performance.getEntriesByName('pixtuoid-revealed', 'mark').length)
  ).toBe(1);
  expect(await page.evaluate(() => document.getElementById('main')!.hasAttribute('inert'))).toBe(
    false
  );
  // opacity:0 still counts as "visible" to Playwright — assert the CLASS.
  await expectSectionReveal(page, 'install');
  await page.reload();
  await expect(page.locator('#boot')).not.toBeVisible();
  await expectSectionReveal(page, 'install');
});

test('the reveal roll survives a main-thread stall instead of snapping past it', async ({
  page,
}) => {
  // Safari blocks the main thread for ~1.3-1.5s right after a first visit settles, inside its own tab-snapshot IPC lock, and a
  // wall-clock ramp keeps advancing while nothing paints — hence a roll driven by PAINTED frames.
  const errors = watchErrors(page);
  await page.goto('./'); // real first visit — the boot path is the only one that rolls
  await expect(page.locator('.backdrop')).toHaveClass(/\bis-live\b/, { timeout: 15_000 });
  const settled = () =>
    page.evaluate(() => !!document.getElementById('office-overlay')?.classList.contains('is-on'));
  expect(await settled()).toBe(false);
  // Block the main thread for a full REVEAL_MS the way the snapshot IPC does.
  await page.evaluate(() => {
    const until = performance.now() + 1600;
    while (performance.now() < until) {
      /* synchronous stall — no frames can paint */
    }
  });
  expect(
    await settled(),
    'a clock-driven ramp is now past REVEAL_MS and would have snapped to the settled office; a frame-driven one has barely advanced'
  ).toBe(false);
  await expect.poll(settled, { timeout: 10_000 }).toBe(true);
  expect(errors()).toEqual([]);
});

test('un-reducing motion mid-session rolls the office in again, it does not snap', async ({
  page,
}) => {
  // Frame-accumulated progress that SURVIVES the de-live leaves rt >= 1, so the
  // office blits its settled frame and SNAPS.
  const errors = watchErrors(page);
  const captionsOn = () =>
    page.evaluate(() => !!document.getElementById('office-overlay')?.classList.contains('is-on'));
  await page.goto('./');
  await expect(page.locator('.backdrop')).toHaveClass(/\bis-live\b/, { timeout: 15_000 });
  // let the first roll finish, so accumulated progress is past REVEAL_MS
  await expect.poll(captionsOn, { timeout: 15_000 }).toBe(true);
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await expect(page.locator('.backdrop')).not.toHaveClass(/\bis-live\b/, { timeout: 5_000 });
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  await expect(page.locator('.backdrop')).toHaveClass(/\bis-live\b/, { timeout: 15_000 });
  expect(await captionsOn()).toBe(false);
  await expect.poll(captionsOn, { timeout: 15_000 }).toBe(true);
  expect(errors()).toEqual([]);
});

test('the office still goes live on a device that never meets the frame budget', async ({
  page,
}) => {
  // The roll's wait for a few on-budget frames is a COURTESY, never a precondition: a machine that can never
  // meet the budget must still get an office rather than sit on the cover forever.
  const errors = watchErrors(page);
  await page.addInitScript(() => {
    // Only ONCE the engine is up — starving the wasm boot itself never reaches the readiness gate this pins.
    const raf = window.requestAnimationFrame.bind(window);
    window.requestAnimationFrame = (cb) =>
      raf((t) => {
        if ((window as unknown as { __pixEngineReady?: boolean }).__pixEngineReady) {
          const until = performance.now() + 70;
          while (performance.now() < until) {
            /* every frame is a hitch */
          }
        }
        cb(t);
      });
  });
  await page.goto('./');
  await expect(page.locator('.backdrop')).toHaveClass(/\bis-live\b/, { timeout: 20_000 });
  expect(errors()).toEqual([]);
});

test('a keypress during the Level-2 engine hold force-settles the splash immediately', async ({
  page,
}) => {
  const errors = watchErrors(page);
  // Hang the wasm fetch forever (never fulfilled/aborted) so __pixEngineReady never resolves and an unforced finish() holds the full cap.
  await page.route('**/wasm/**', () => {});
  await page.goto('./'); // real first visit — no pix-booted seed
  await expect(page.locator('#boot')).toBeVisible();
  // Last line lit = the moment finish() runs and enters the waitForEngine hold.
  await expect(page.locator('.boot__line').last()).toHaveClass(/\bin\b/, { timeout: 5_000 });
  await page.keyboard.press('Space');
  await expect(
    page.locator('html'),
    'the splash must clear almost immediately — nowhere near the MAX_ENGINE_WAITS cap'
  ).not.toHaveAttribute('data-booting', '1', { timeout: 700 });
  expect(await page.evaluate(() => document.getElementById('main')!.hasAttribute('inert'))).toBe(
    false
  );
  expect(errors()).toEqual([]);
});

test('first visit on an office-less page lifts the splash promptly (no engine-gate hang)', async ({
  page,
}) => {
  // window.__pixEngineReady is set ONLY by OfficeBackdrop (index-only), so an office-less page's Level-2 gate must fall back to the flat delay.
  const errors = watchErrors(page);
  await page.goto('./contributing/'); // real first visit (no pix-booted), no OfficeBackdrop
  await expect(page.locator('#boot')).toBeVisible();
  await expect(page.locator('#office-live')).toHaveCount(0);
  await expect(
    page.locator('html'),
    '~2.1s nominal vs the unguarded gate hanging past 5s — 3s separates them'
  ).not.toHaveAttribute('data-booting', '1', { timeout: 3_000 });
  expect(errors()).toEqual([]);
});

test('first visit: splash displays 4-line log with per-line dwell (~390ms)', async ({ page }) => {
  const errors = watchErrors(page);
  // Test on docs page (no office, no engine wait) for pure splash-timing measurement.
  await page.goto('./config/'); // NO pix-booted seed — the real first visit
  await expect(page.locator('#boot')).toBeVisible();
  await expect(page.locator('#boot .boot__log')).toContainText('pixtuoid');
  await expect(page.locator('#boot .boot__log')).toContainText('booting office');
  await expect(page.locator('#boot .boot__log')).toContainText('loading themes');
  await expect(page.locator('#boot .boot__log')).toContainText(
    `${supportedSources.length} CLIs connected`
  );
  // ~2.1s nominal: 4 lines at the 390ms dwell, plus the 460ms fade.
  await expect(page.locator('html')).not.toHaveAttribute('data-booting', '1', {
    timeout: 3_000,
  });
  await expect.poll(() => page.evaluate(() => sessionStorage.getItem('pix-booted'))).toBe('1');
  expect(errors()).toEqual([]);
});

test('theme chain: saved choice, URL override, toggle persist, Escape restore, system dark', async ({
  page,
}) => {
  // Only the boot gate goes in addInitScript — an init-script THEME seed would
  // re-run on every navigation and clobber the later steps' seeds.
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.evaluate(() => localStorage.setItem('pix-theme', 'dracula'));
  await page.reload();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dracula');
  await expect(page.locator('meta[name="theme-color"]')).toHaveAttribute('content', '#282a36');
  await page.goto('./?theme=night');
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'night');
  // Seed 'day' so the flip lands 'night' regardless of the visitor's local time.
  await page.evaluate(() => localStorage.setItem('pix-theme', 'day'));
  await page.goto('./');
  await expect(page.locator('.nav__mark')).toHaveAttribute('src', /favicon-32\.png$/);
  await page.locator('#theme-toggle').click();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'night');
  await expect(page.locator('.nav__mark')).toHaveAttribute('src', /favicon-32-night\.png$/);
  await expect(page.locator('.footer__mark')).toHaveAttribute('src', /favicon-32-night\.png$/);
  // Back to day proves the swap with teeth (the night filename only appears if
  // syncBrand ran), then back to night for the persistence checks below.
  await page.locator('#theme-toggle').click();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'day');
  await expect(page.locator('.nav__mark')).toHaveAttribute('src', /favicon-32\.png$/);
  await expect(page.locator('.footer__mark')).toHaveAttribute('src', /favicon-32\.png$/);
  await page.locator('#theme-toggle').click();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'night');
  expect(await page.evaluate(() => localStorage.getItem('pix-theme'))).toBe('night');
  await expect(page.locator('#theme-toggle .nav__toggle-icon')).toHaveText('☀️');
  await expect(page.locator('#theme-toggle')).toHaveAttribute('aria-label', 'Switch to day');
  await page.reload();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'night');
  await expect(page.locator('#theme-toggle .nav__toggle-icon')).toHaveText('☀️');
  await page.evaluate(() => localStorage.setItem('pix-theme', 'dracula'));
  await page.reload();
  await page.keyboard.press('t');
  await expect
    .poll(() => page.evaluate(() => document.documentElement.style.getPropertyValue('--coral')))
    .not.toBe('');
  await page.keyboard.press('Escape');
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dracula');
  await expect
    .poll(() => page.evaluate(() => document.documentElement.style.getPropertyValue('--coral')))
    .toBe('');
  // No saved pick + a dark scheme lands 'night'; after-hours clocks land night
  // too, so this is TZ-proof.
  await page.emulateMedia({ colorScheme: 'dark' });
  await page.evaluate(() => localStorage.removeItem('pix-theme'));
  await page.reload();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'night');
});

// Playwright turns the back/forward cache off, so the restore is its event alone
// (https://github.com/microsoft/playwright/blob/v1.66.0/packages/playwright-core/src/server/chromium/chromiumSwitches.ts#L72).
const restore = (page: Page) =>
  page.evaluate(() => {
    window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
  });

test('Escape undoes the typed egg alone: the after-hours note stands', async ({ page }) => {
  await page.clock.setFixedTime(new Date('2026-01-01T23:00:00'));
  await page.emulateMedia({ colorScheme: 'light' });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.keyboard.type('dracula');
  const note = page.locator('.footer__clock');
  await expect(note).toBeHidden();
  await page.keyboard.press('Escape');
  await expect(note).toBeVisible();
  await page.keyboard.type('dracula');
  await restore(page); // takes the egg off too
  await page.keyboard.press('t');
  await page.clock.setFixedTime(new Date('2026-01-02T08:00:00'));
  await page.keyboard.press('Escape');
  await expect(note, 'an Escape with no egg to undo').toBeVisible();
});

test('a page the back/forward cache restores takes the theme saved since it was left', async ({
  page,
}) => {
  await page.emulateMedia({ colorScheme: 'dark' });
  await page.goto('./how-it-works/');
  await page.evaluate(() => localStorage.setItem('pix-theme', 'day'));
  await restore(page);
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'day');
});

test('with site data blocked, the theme follows the system', async ({ page }) => {
  await blockSiteData(page);
  await page.emulateMedia({ colorScheme: 'dark' });
  await page.goto('./how-it-works/');
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'night');
});

test('a theme picked on a page holds when the back/forward cache restores it, over its ?theme= and with storage full', async ({
  page,
}) => {
  await page.emulateMedia({ colorScheme: 'dark' });
  await page.goto('./config/?theme=dracula');
  await page.evaluate(() => {
    const { setItem } = Storage.prototype;
    Storage.prototype.setItem = function (key, value) {
      if (value === 'day') throw new DOMException('storage is full', 'QuotaExceededError');
      setItem.call(this, key, value);
    };
  });
  const html = page.locator('html');
  await page.locator('#theme-toggle').click();
  await restore(page);
  await expect(html).toHaveAttribute('data-theme', 'day');
  await page.locator('#theme-toggle').click();
  await expect(html).toHaveAttribute('data-theme', 'night');
});

test('tabs: the install switcher has one tab stop, arrows select but a chord does not, quick picks throw nothing, and every tab list underlines its picked tab', async ({
  page,
}) => {
  const errors = watchErrors(page);
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  const tabs = page.locator('.install__tabs[role="tablist"] [role="tab"]');
  const n = await tabs.count();
  expect(n).toBeGreaterThan(1);
  await expect(page.locator('.install__tab[tabindex="0"]')).toHaveCount(1);
  await tabs.first().focus();
  await page.keyboard.press('ArrowRight');
  await expect(tabs.nth(1)).toBeFocused();
  await expect(tabs.nth(1)).toHaveAttribute('aria-selected', 'true');
  await expect(tabs.nth(1)).toHaveAttribute('tabindex', '0');
  await expect(tabs.first()).toHaveAttribute('tabindex', '-1');
  // Every tab list of the page, the demo dial's too.
  for (const tab of await page.locator('[role="tab"]').all())
    await expect(tab).toHaveCSS(
      'text-decoration-line',
      (await tab.getAttribute('aria-selected')) === 'true' ? 'underline' : 'none'
    );
  const panel = await tabs.nth(1).getAttribute('aria-controls');
  await expect(page.locator(`#${panel}[role="tabpanel"]`)).toBeVisible();
  await page.keyboard.press('ArrowLeft');
  await page.keyboard.press('ArrowLeft');
  await expect(tabs.nth(n - 1)).toBeFocused(); // wraps
  await page.keyboard.press('Home');
  await expect(tabs.first()).toHaveAttribute('aria-selected', 'true');
  // A modifier chord is left to the browser.
  const uncancelled = await tabs
    .first()
    .evaluate((tab) =>
      tab.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'ArrowLeft', altKey: true, cancelable: true })
      )
    );
  expect(uncancelled).toBe(true);
  await expect(tabs.first()).toHaveAttribute('aria-selected', 'true');
  // Two picks in one task: the second skips the first's view transition before it is ready.
  await tabs.evaluateAll((els) => els.slice(0, 2).forEach((el) => (el as HTMLElement).click()));
  await expect(tabs.nth(1)).toHaveAttribute('aria-selected', 'true');
  expect(errors()).toEqual([]);
});

test('install: tabs swap panels and both clipboard branches deliver', async ({ page, context }) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./'); // no live-office wait — tabs/copy are wasm-independent
  await page.locator('.install__tab[data-tab="cargo"]').click();
  await expect(page.locator('.install__tab[data-tab="cargo"]')).toHaveAttribute(
    'aria-selected',
    'true'
  );
  await expect(page.locator('#install-panel-cargo')).toBeVisible();
  await expect(page.locator('#install-panel-brew')).toBeHidden();
  const copy = page.locator('.install__panel.is-active .install__copy');
  await copy.click();
  await expect(copy).toHaveText('Copied ✓');
  // A `#` note shows but is never copied (site/config/install-cmds.mjs says why).
  await expect(page.locator('#install-panel-cargo code')).toContainText('#');
  const copied = await page.evaluate(() => navigator.clipboard.readText());
  expect(copied).toBe(await copy.getAttribute('data-copy'));
  expect(copied).toContain('cargo install');
  expect(copied).not.toMatch(/^#/m);
  // A tab with only notes has nothing to copy, so no button.
  await page.locator('.install__tab[data-tab="release"]').click();
  await expect(page.locator('#install-panel-release')).toBeVisible();
  await expect(page.locator('#install-panel-release .install__copy')).toHaveCount(0);
  // Force the manual branch on a fresh load (brew is the default active panel).
  await page.addInitScript(() =>
    Object.defineProperty(navigator, 'clipboard', { value: undefined })
  );
  await page.reload();
  const brewCopy = page.locator('.install__panel.is-active .install__copy');
  await brewCopy.click();
  await expect(brewCopy).toHaveText('Select & copy');
  // The keys that copy differ by platform, so the announcement names none.
  const announced = page.locator('#install-panel-brew [data-copy-status]');
  await expect(announced).toContainText('Command selected');
  await expect(announced).not.toContainText('Ctrl');
  expect(await page.evaluate(() => String(getSelection()))).toContain('brew install');
  // The manual branch selects the commands alone too.
  await page.locator('.install__tab[data-tab="cargo"]').click();
  const cargoCopy = page.locator('#install-panel-cargo .install__copy');
  await cargoCopy.click();
  await expect(cargoCopy).toHaveText('Select & copy');
  const selected = await page.evaluate(() => String(getSelection()));
  expect(selected).toContain('cargo install');
  expect(selected).not.toContain('#');
});

test('a tab stop of a doc page shows its focus ring between the bars fixed over it', async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: 'reduce' }); // no smooth scroll to wait out
  await page.goto('./config/');
  const cut = () =>
    page.evaluate(() => {
      const el = document.activeElement as HTMLElement;
      if (!el.closest('main')) return null;
      const box = el.getBoundingClientRect();
      const ring = parseFloat(getComputedStyle(el).getPropertyValue('--focus-ring-room'));
      // Less the bar's hairline, which takes a pixel of the ring's room.
      const top = document.querySelector('.nav')!.clientHeight;
      const bottom = document.querySelector('.statusline')!.getBoundingClientRect().top;
      const clear = Math.min(box.top - ring - top, bottom - box.bottom - ring);
      // Chromium rounds a scroll to a whole pixel, so an edge lands up to half of one short
      // (https://chromium.googlesource.com/chromium/src/+/refs/tags/160.0.8195.19/third_party/blink/renderer/core/scroll/scrollable_area.cc#620).
      return clear < -0.5 ? el.textContent!.trim() : '';
    });
  for (const [key, from] of [
    ['Tab', 'first'],
    ['Shift+Tab', 'last'],
  ] as const) {
    await page.locator('main a').first().waitFor();
    await page.locator('main a')[from]().focus();
    const behind: string[] = [];
    let stops = 0;
    for (let at = await cut(); at !== null; at = await cut()) {
      stops++;
      if (at) behind.push(at);
      await page.keyboard.press(key);
    }
    expect(stops, `${key} walked no page of links`).toBeGreaterThan(20);
    expect(behind, `${key} left the focus ring of each of these behind a bar`).toEqual([]);
  }
});

test('showcase studio: deep-links tune, dial and chips swap hydrated stages, the clip plays', async ({
  page,
}) => {
  const errors = watchErrors(page);
  const clips = new Set<string>();
  page.on('request', (r) => {
    const m = /\/demos\/(?!proof)(.+)\.(?:webm|mp4)$/.exec(r.url());
    if (m) clips.add(m[1]);
  });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./#showcase-spaces');
  await expect(page.locator('[data-stage="spaces"]')).toBeVisible();
  await expect(page.locator('button.mon[data-ch="spaces"]')).toHaveAttribute(
    'aria-selected',
    'true'
  );
  await expect(page.locator('[data-stage="spaces"] img.terminal__screen')).toHaveAttribute(
    'src',
    /space_/
  );
  await page.evaluate(() => {
    location.hash = '#showcase-dashboard';
  });
  await expect(page.locator('[data-stage="dashboard"]')).toBeVisible();
  await page.locator('button.mon[data-ch="spaces"]').click();
  await expect(page.locator('[data-stage="spaces"]')).toBeVisible();
  await expect(page.locator('[data-stage="dashboard"]')).toBeHidden();
  await expect(page.locator('button.mon[data-ch="spaces"]')).toHaveAttribute(
    'aria-selected',
    'true'
  );
  await expect(page).toHaveURL(/#showcase-spaces$/);
  // Back to the demo still shown, before the swap to the other has run.
  await page.evaluate(() => {
    for (const ch of ['dashboard', 'spaces'])
      document.querySelector<HTMLElement>(`button.mon[data-ch="${ch}"]`)!.click();
  });
  await expect(page).toHaveURL(/#showcase-spaces$/);
  await expect(page.locator('[data-stage="spaces"]')).toBeVisible();
  const chip = page.locator('[data-stage="spaces"] .osd__chip', { hasText: 'Pantry' });
  await chip.click();
  await expect(chip).toHaveAttribute('aria-pressed', 'true');
  await expect(page.locator('[data-stage="spaces"] img.terminal__screen')).toHaveAttribute(
    'src',
    /space_pantry\.png/
  );
  expect([...clips], 'no clip is fetched before its channel is picked').toEqual([]);
  // Chrome plays a muted clip without a gesture (https://developer.chrome.com/blog/autoplay).
  // play() sets `paused` false before any source decodes
  // (https://html.spec.whatwg.org/multipage/media.html#internal-play-steps),
  // so only a moving `currentTime` shows that it does.
  await page.locator('button.mon[data-ch="agents"]').click();
  await page.evaluate(() =>
    document.getElementById('studio')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  await expect
    .poll(() =>
      page
        .locator('[data-stage="agents"] video')
        .evaluate((v) => (v as HTMLVideoElement).currentTime > 0 && !v.hasAttribute('controls'))
    )
    .toBe(true);
  const clipPaused = () =>
    page.locator('[data-stage="agents"] video').evaluate((v) => (v as HTMLVideoElement).paused);
  await page.evaluate(() =>
    document.dispatchEvent(new CustomEvent('pix:paused', { detail: { paused: true } }))
  );
  await expect.poll(clipPaused).toBe(true);
  await page.evaluate(() =>
    document.dispatchEvent(new CustomEvent('pix:paused', { detail: { paused: false } }))
  );
  await expect.poll(clipPaused).toBe(false);
  expect([...clips], 'the picked channel alone fetches its clip').toEqual(['multi-floor']);
  expect(errors()).toEqual([]);
});

test('showcase studio: the hero’s demo link lands on its demo, whichever demo is up and however often it is clicked', async ({
  page,
}) => {
  await page.emulateMedia(SYNC_MOTION);
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  const vibing = page.locator('[data-stage="vibing"]');
  await page.locator('button.mon[data-ch="agents"]').click();
  await expect(vibing).toBeHidden();
  // The first click names a demo that is still hidden, the second the one already in the address.
  for (const click of ['first', 'second']) {
    await page.locator('.hero__ghost[href="#showcase-vibing"]').click();
    await expect(vibing, `${click} click`).toBeInViewport({ ratio: 0.9 });
  }
});

test('showcase studio: the hero’s demo link shows the demo’s title bar, though the studio rises as it lands', async ({
  page,
}) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  const landed = page.evaluate(
    () =>
      new Promise((resolve) => addEventListener('scrollend', () => resolve(true), { once: true }))
  );
  await page.locator('.hero__ghost[href="#showcase-vibing"]').click();
  await landed;
  await expect(page.locator('#studio')).toHaveCSS('transform', 'none');
  expect((await page.locator('[data-stage="vibing"]').boundingBox())!.y).toBeGreaterThanOrEqual(0);
});

test('showcase studio: on a phone the demo picked below the wall comes into view', async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 664 });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  const pick = page.locator('button.mon[data-ch="agents"]');
  await pick.evaluate((b) => b.scrollIntoView({ block: 'start', behavior: 'instant' }));
  // Its reveal, long over for a reader who scrolled here, moves the demo.
  await expect(page.locator('#studio')).toHaveCSS('transform', 'none');
  await pick.click();
  await expect(page.locator('[data-stage="agents"] .terminal__screen')).toBeInViewport({
    ratio: 0.99,
  });
});

test('VIBING channel: live office paints, is pause-gated, chips drive it', async ({ page }) => {
  const errors = watchErrors(page);
  await gotoLive(page);
  // VIBING is the default channel — no dial/hash tune needed to see it.
  const stage = page.locator('[data-stage="vibing"]');
  await expect(stage).toBeVisible();
  await expect(page.locator('[data-vibing-canvas]')).toBeAttached();
  // The VIBING office is a SECOND wasm Office whose rAF loop is gated on the
  // studio scrolling into view.
  await page.evaluate(() =>
    document.getElementById('studio')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  const vibingShot = () =>
    page.evaluate(() =>
      (document.querySelector('[data-vibing-canvas]') as HTMLCanvasElement).toDataURL()
    );
  await expect
    .poll(() => canvasColours(page, '[data-vibing-canvas]'), { timeout: 15_000 })
    .toBeGreaterThan(0);

  const beforeWeather = await vibingShot();
  const stormChip = page.locator('[data-stage="vibing"] .osd__chip[data-weather="storm"]');
  await stormChip.click();
  // Deterministic teeth: a frame-changed poll alone passes on ambient sprite motion regardless.
  await expect(stormChip).toHaveClass(/is-active/);
  await expect(stormChip).toHaveAttribute('aria-pressed', 'true');
  await expect.poll(vibingShot, { timeout: 5_000 }).not.toBe(beforeWeather);

  const coralBefore = await page.evaluate(() =>
    getComputedStyle(document.documentElement).getPropertyValue('--coral')
  );
  const themeChip = page.locator('[data-stage="vibing"] .osd__chip[data-theme="cyberpunk"]');
  await themeChip.click();
  await expect(themeChip).toHaveClass(/is-active/);
  await expect(themeChip).toHaveAttribute('aria-pressed', 'true');
  await expect
    .poll(() =>
      page.evaluate(() => getComputedStyle(document.documentElement).getPropertyValue('--coral'))
    )
    .not.toBe(coralBefore);
  await expect(stormChip).toHaveClass(/is-active/); // weather group untouched by the theme retint

  const timeInput = stage.locator('[data-vibing-time]');
  const timeWrap = stage.locator('.vibing__time');
  const setHour = (h: number) =>
    timeInput.evaluate((el, v) => {
      (el as HTMLInputElement).value = String(v);
      el.dispatchEvent(new Event('input', { bubbles: true }));
    }, h);
  const beforeSlider = await vibingShot();
  await setHour(6); // 06:00 — inside the engine's [5,20) sun window → day
  await expect(stage.locator('[data-vibing-time-label]')).toHaveText('06:00');
  await expect(timeInput).toHaveAttribute('aria-valuetext', '06:00');
  await expect(timeWrap).toHaveAttribute('data-phase', 'day');
  await expect.poll(vibingShot, { timeout: 5_000 }).not.toBe(beforeSlider);
  await setHour(22); // 22:00 — past sunset (≥ 20) → the moon branch
  await expect(stage.locator('[data-vibing-time-label]')).toHaveText('22:00');
  await expect(timeInput).toHaveAttribute('aria-valuetext', '22:00');
  await expect(timeWrap).toHaveAttribute('data-phase', 'night');
  // A box shorter than the thumb would draw the focus ring across it.
  const thumb = await timeWrap.evaluate((el) =>
    parseFloat(getComputedStyle(el).getPropertyValue('--thumb-d'))
  );
  expect((await timeInput.boundingBox())!.height).toBeGreaterThanOrEqual(thumb);

  const pauseBtn = page.locator('#office-pause');
  await pauseBtn.click();
  await expect(pauseBtn).toHaveAttribute('aria-pressed', 'true');
  const frozen = await settledShot(page, vibingShot);
  await aDozenFrames(page);
  expect(await vibingShot()).toBe(frozen);
  await pauseBtn.click();
  await expect(pauseBtn).toHaveAttribute('aria-pressed', 'false');
  await expect.poll(vibingShot, { timeout: 5_000 }).not.toBe(frozen);
  expect(errors()).toEqual([]);
});

for (const stoppedBy of ['reduced motion', 'a page paused while the demo boots'] as const) {
  test(`VIBING on ${stoppedBy}: a control draws one still of its office`, async ({ page }) => {
    const errors = watchErrors(page);
    const frames = await recordVibingFrames(page);
    const stage = page.locator('[data-stage="vibing"]');
    await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
    if (stoppedBy === 'reduced motion') {
      await page.emulateMedia(SYNC_MOTION);
      await page.goto('./');
    } else {
      const release = await holdWasm(page);
      await page.goto('./');
      await settleInView(stage);
      await page.locator('#office-pause').click();
      release();
      await expect.poll(async () => (await frames()).length, { timeout: 15_000 }).toBe(1);
    }
    await stage.scrollIntoViewIfNeeded();
    const shot = () =>
      stage.locator('[data-vibing-canvas]').evaluate((c) => (c as HTMLCanvasElement).toDataURL());
    let last = await shot();
    const drawsOneStill = async (what: string) => {
      await expect.poll(shot, { message: what, timeout: 15_000 }).not.toBe(last);
      last = await settledShot(page, shot);
      await aDozenFrames(page);
      expect(await shot(), `${what}, once drawn`).toBe(last);
    };
    await stage.locator('.osd__chip[data-weather="snow"]').click();
    await drawsOneStill('a weather chip');
    // Checked in this row only: the theme chip and the clock run the same code whatever stopped the loop.
    if (stoppedBy === 'reduced motion') {
      const [opened, drawn] = await frames();
      const poster = media.find((job) => job.id === 'vibing-poster')!;
      expect(drawn.now - opened.now, 'an empty room').toBeGreaterThanOrEqual(poster.advance_ms!);
      await stage.locator('.osd__chip[data-theme="cyberpunk"]').click();
      await drawsOneStill('a theme chip');
      await stage.locator('[data-vibing-time]').press('End');
      await drawsOneStill('the clock');
    }
    expect(errors()).toEqual([]);
  });
}

test('VIBING’s pressed theme chip names its office’s theme, whatever the page’s own does', async ({
  page,
}) => {
  await page.emulateMedia(SYNC_MOTION);
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  const pressed = page.locator('[data-stage="vibing"] .osd__chip[data-theme][aria-pressed="true"]');
  await page.locator('[data-stage="vibing"] .osd__chip[data-theme="cyberpunk"]').click();
  await page.locator('#theme-toggle').click();
  await expect(pressed).toHaveAttribute('data-theme', 'cyberpunk');
  expect(
    await page.evaluate(() => document.documentElement.style.getPropertyValue('--coral')),
    'the accent the chip gave the page'
  ).toBe('');
});

/** Record each frame the VIBING demo asks the office host for, its canvas's size telling it from the page's office. */
async function recordVibingFrames(page: Page): Promise<() => Promise<VibingFrame[]>> {
  await page.addInitScript(() => {
    const w = window as unknown as { __vibingFrames: VibingFrame[] };
    w.__vibingFrames = [];
    const post = Worker.prototype.postMessage;
    Worker.prototype.postMessage = function (msg, ...rest) {
      const { unitsW, unitsH } =
        document.querySelector<HTMLElement>('[data-vibing-canvas]')?.dataset ?? {};
      if (msg.op === 'frame' && msg.w === Number(unitsW) && msg.h === Number(unitsH))
        w.__vibingFrames.push({ now: msg.now, at: performance.now() });
      return Reflect.apply(post, this, [msg, ...rest]);
    };
  });
  return () =>
    page.evaluate(() => (window as unknown as { __vibingFrames: VibingFrame[] }).__vibingFrames);
}
type VibingFrame = { now: number; at: number };

test('VIBING’s clock, thumb and sun or moon tell the hour its office is drawn at, which only moves on', async ({
  page,
}) => {
  const frames = await recordVibingFrames(page);
  const drawnAt = async () => (await frames()).at(-1)?.now ?? 0;
  const opened = Date.parse('2026-01-02T12:00:00Z');
  await page.clock.setSystemTime(opened);
  await gotoLive(page);
  await page.locator('#studio').evaluate((el) => el.scrollIntoView({ block: 'center' }));
  await expect.poll(drawnAt, { timeout: 15_000 }).toBeGreaterThan(0);

  const slider = page.locator('[data-vibing-time]');
  const firstHour = Number(await slider.inputValue());
  // Carries the slider's first hour just past the engine's sunset.
  const HOURS_ON = 2;
  const onMs = HOURS_ON * 60 * 60_000;
  const before = await drawnAt();
  await page.clock.setSystemTime(opened + onMs + 5 * 60_000);
  await expect.poll(drawnAt).toBeGreaterThan(before + onMs);
  const officeTime = await page.evaluate(
    (ms) => {
      const at = new Date(ms);
      return [at.getHours(), at.getMinutes()].map((n) => String(n).padStart(2, '0')).join(':');
    },
    await drawnAt()
  );
  await expect(page.locator('[data-vibing-time-label]')).toHaveText(officeTime);
  await expect(slider).toHaveAttribute('aria-valuetext', officeTime);
  await expect(slider).toHaveValue(String(firstHour + HOURS_ON));
  await expect(page.locator('[data-stage="vibing"] .vibing__time')).toHaveAttribute(
    'data-phase',
    'night'
  );

  const reached = await drawnAt();
  // An hour the office has already passed today.
  await slider.fill(String(firstHour + HOURS_ON - 1));
  const asked = (await frames()).length;
  await expect.poll(async () => (await frames()).length).toBeGreaterThan(asked);
  // Past what the clock itself runs on meanwhile.
  expect(await drawnAt(), 'an hour already passed is the next day’s').toBeGreaterThan(
    reached + 12 * 60 * 60_000
  );
});

test('VIBING asks for frames no faster than the page’s own office does', async ({ page }) => {
  const FRAMES = 40;
  const frames = await recordVibingFrames(page);
  await gotoLive(page);
  await page.locator('#studio').evaluate((el) => el.scrollIntoView({ block: 'center' }));
  await expect
    .poll(async () => (await frames()).length, { timeout: 15_000 })
    .toBeGreaterThan(FRAMES);
  const asked = await frames();
  const perFrame = (asked.at(-1)!.at - asked.at(-FRAMES)!.at) / (FRAMES - 1);
  // Less the jitter of the callbacks at both ends.
  expect(perFrame).toBeGreaterThan(0.9 * (await frameMs(page)));
});

for (const theme of VALID_THEMES) {
  test(`every office-theme chip clears WCAG AA at rest and pressed, and retints the page: ${theme}`, async ({
    page,
  }) => {
    await page.addInitScript((t) => {
      sessionStorage.setItem('pix-booted', '1');
      localStorage.setItem('pix-theme', t);
    }, theme);
    await page.goto('./');
    await settleReveals(page);
    const chipOf = (id: string) => `[data-stage="vibing"] .osd__chip[data-theme="${id}"]`;
    const grade = async (id: string, state: string) => {
      // The pointer still lies on the chip it clicked, whose hover ink is not the state graded here.
      await page.mouse.move(0, 0);
      await settleAnimations(page);
      const ratio = await paintedContrast(page, chipOf(id));
      expect(
        ratio,
        `${theme}: the ${state} ${id} chip: WCAG 1.4.3 floor is ${AA_TEXT}:1; measured ${ratio.toFixed(2)}:1`
      ).toBeGreaterThanOrEqual(AA_TEXT);
    };
    for (const [i, { id, accent }] of officeThemes.entries()) {
      // Another chip takes the press, so this one is graded at rest first.
      await page.locator(chipOf(officeThemes.at(i - 1)!.id)).click();
      await expect(page.locator(chipOf(id))).toHaveAttribute('aria-pressed', 'false');
      await grade(id, 'resting');
      await page.locator(chipOf(id)).click();
      await expect(page.locator(chipOf(id))).toHaveAttribute('aria-pressed', 'true');
      await grade(id, 'pressed');
      expect(
        await page.evaluate(() => document.documentElement.style.getPropertyValue('--coral'))
      ).toBe(accent);
    }
  });
}

test('each TOC link lights its own entry once its scroll ends, down the page and back up', async ({
  page,
}) => {
  // Tall enough that a landed heading leaves the next ones in view, and the last can't land.
  await page.setViewportSize({ width: 1280, height: 1440 });
  await page.goto('./how-we-build/');
  const links = page.locator('[data-toc-link]');
  const down = [...Array(await links.count()).keys()];
  expect(down.length).toBeGreaterThan(2);
  const lit = page.locator('.wing__toc [aria-current]');
  const slugOf = async (link: Locator) => (await link.getAttribute('data-toc-link'))!;
  // Scrolled to the page's end, with no link yet to name an entry.
  await page.evaluate(() =>
    scrollTo({ top: document.documentElement.scrollHeight, behavior: 'instant' })
  );
  await expect(lit).toHaveAttribute('data-toc-link', await slugOf(links.last()));
  for (const i of [...down, ...down.toReversed()]) {
    // Still for this many frames, the click's smooth scroll is over, or it needed none.
    await links.nth(i).evaluate(async (a: HTMLAnchorElement, stillFrames) => {
      a.click();
      for (let y: number, still = 0; still < stillFrames; still = scrollY === y ? still + 1 : 0) {
        y = scrollY;
        await new Promise(requestAnimationFrame);
      }
    }, 10);
    await expect(lit, `entry ${i} of ${down.length}`).toHaveAttribute(
      'data-toc-link',
      await slugOf(links.nth(i))
    );
  }
  await links.last().click();
  await expect
    .poll(() => page.evaluate(() => scrollY + innerHeight - document.documentElement.scrollHeight))
    .toBeGreaterThan(-1);
  const last = page.locator(`[id="${await slugOf(links.last())}"]`);
  const { y } = (await last.boundingBox())!;
  expect(y, 'the page ends before the last heading can land').toBeGreaterThan(200);
});

test('a resize, with no scroll, clears the lit entry when no section is in view', async ({
  page,
}) => {
  await page.setViewportSize({ width: 1280, height: 1440 });
  await page.goto('./how-we-build/');
  const lit = page.locator('.wing__toc [aria-current]');
  const first = page.locator('[data-toc-link]').first();
  const { y } = (await page
    .locator(`[id="${await first.getAttribute('data-toc-link')}"]`)
    .boundingBox())!;
  await expect(lit).toHaveCount(1);
  // As tall as the first section is far, so it is more than half a viewport ahead.
  await page.setViewportSize({ width: 1280, height: Math.floor(y) });
  await expect(lit).toHaveCount(0);
  expect(await page.evaluate(() => scrollY)).toBe(0);
});

test('a panel opened above a heading, with no scroll, lights the entry before it', async ({
  page,
}) => {
  await gotoJourney(page);
  const lit = page.locator('.wing__toc [aria-current]');
  const heading = page.locator('.fig--journey ~ h2').first();
  // Low in the viewport, so its section lights only just.
  await heading.evaluate((h) => {
    const { top } = h.getBoundingClientRect();
    scrollTo({ top: top + scrollY - innerHeight * 0.55, behavior: 'instant' });
  });
  await expect(lit).toHaveAttribute('data-toc-link', (await heading.getAttribute('id'))!);
  // Clicked in the page: Playwright's own click may scroll.
  const scrolled = await page
    .locator('.fig-journey__why summary')
    .last()
    .evaluate(async (summary: HTMLElement) => {
      const parked = scrollY;
      summary.click();
      await new Promise(requestAnimationFrame);
      return scrollY - parked;
    });
  expect(scrolled).toBe(0);
  await expect(lit).toHaveAttribute('data-toc-link', 'one-hook-five-stops');
});

test('nav menus + docs: dropdown, TOC scrollspy, 404, mobile burger', async ({ page, browser }) => {
  const errors = watchErrors(page);
  await page.goto('./config/#themes'); // arrival-by-hash: the rail lights unscrolled
  await expect(page.locator('[data-toc-link="themes"]')).toHaveAttribute(
    'aria-current',
    'location'
  );
  const btn = page.locator('#docs-btn');
  await btn.click();
  await expect(page.locator('#docs-menu')).toHaveClass(/is-open/);
  await expect(btn).toHaveAttribute('aria-expanded', 'true');
  await page.locator('#docs-menu a').first().focus(); // focus INSIDE, or the return branch is skipped
  await page.keyboard.press('Escape');
  await expect(page.locator('#docs-menu')).not.toHaveClass(/is-open/);
  await expect(btn).toBeFocused();
  await page.locator('[data-toc-link="logging--troubleshooting"]').click();
  await expect(page.locator('[data-toc-link="logging--troubleshooting"]')).toHaveAttribute(
    'aria-current',
    'location'
  );
  // The click returns before its smooth anchor scroll ends; the nav check below needs it landed.
  const anchored = page.locator('#logging--troubleshooting');
  await expect
    .poll(() =>
      anchored.evaluate((h) =>
        Math.abs(
          h.getBoundingClientRect().top -
            parseFloat(getComputedStyle(h).scrollMarginTop) -
            parseFloat(getComputedStyle(document.documentElement).scrollPaddingTop)
        )
      )
    )
    .toBeLessThan(1);
  const nav = (await page.locator('.nav').boundingBox())!;
  expect((await anchored.boundingBox())!.y).toBeGreaterThan(nav.y + nav.height);
  // Park Themes 20% down the viewport, short of where its link lands: it lights only because
  // the heading before it is over half a viewport gone (Base.astro's `__pixScrollspy`).
  await page.evaluate(() => {
    const h = document.getElementById('themes')!;
    window.scrollTo({
      top: h.getBoundingClientRect().top + window.scrollY - window.innerHeight * 0.2,
      behavior: 'instant',
    });
  });
  await expect(page.locator('[data-toc-link="themes"]')).toHaveAttribute(
    'aria-current',
    'location'
  );
  await page.goto('./no-such-desk/');
  await expect(page.locator('.lost h1')).toContainText('Session not');
  await expect
    .poll(() =>
      page
        .locator('.lost__scene .terminal__screen')
        .evaluate((img) => (img as HTMLImageElement).naturalWidth)
    )
    .toBeGreaterThan(0);
  await expect(page.locator('.lost__cta .btn-primary')).toHaveAttribute('href', '/');
  expect(errors().filter((e) => !e.includes('Failed to load resource'))).toEqual([]);
  const ctx = await browser.newContext({ viewport: { width: 480, height: 800 } });
  const m = await ctx.newPage();
  await m.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await m.goto('./config/');
  await m.locator('#nav-burger').focus();
  await m.keyboard.press('Enter');
  await expect(m.locator('#nav-links')).toHaveClass(/is-open/);
  await expect(m.locator('#nav-burger')).toHaveAttribute('aria-expanded', 'true');
  // Focus follows the panel in, and Tab then walks its links in order.
  const panelLinks = m.locator('#nav-links a');
  const count = await panelLinks.count();
  for (let i = 0; i < count; i++) {
    await expect(panelLinks.nth(i)).toBeFocused();
    if (i < count - 1) await m.keyboard.press('Tab');
  }
  await m.keyboard.press('Escape');
  await expect(m.locator('#nav-links')).not.toHaveClass(/is-open/);
  await expect(m.locator('#nav-burger')).toBeFocused();
  await ctx.close();
});

test('landing chrome: floating nav, statusline readouts, floor popover', async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem('pix-booted', '1');
    // The lights readout as parsing leaves it, ahead of its interval.
    document.addEventListener('DOMContentLoaded', () => {
      const lights = document.querySelector('[data-sl-lights]')!.textContent!;
      document.documentElement.dataset.firstLights = lights;
    });
  });
  await page.goto('./'); // no live-office wait — everything here is wasm-independent
  await expect(page.locator('.nav')).toHaveClass(/nav--floating/);
  await expect(page.locator('html')).toHaveAttribute('data-first-lights', /^lights \d+%$/);
  await expect(page.locator('[data-sl-clock]')).toHaveText(/^\d{2}:\d{2} (day|night)$/);
  const toggle = page.locator('[data-floor-toggle]');
  await toggle.click();
  await expect(toggle).toHaveAttribute('aria-expanded', 'true');
  await expect(page.locator('#sl-floors')).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.locator('#sl-floors')).toBeHidden();
  await toggle.click();
  await page.locator('#docs-btn').click();
  await expect(page.locator('#sl-floors')).toBeHidden();
  await toggle.click();
  await page.locator('[data-floor-btn="1F"]').click();
  await expect(page.locator('#sl-floors')).toBeHidden();
  await expect(page.locator('[data-lift-digit]')).toHaveText('1F', { timeout: 10_000 });
});

test('on a short landscape phone every row of the floor popover can be reached', async ({
  browser,
}) => {
  const context = await browser.newContext({
    viewport: { width: 800, height: 340 },
    isMobile: true,
    hasTouch: true,
  });
  const page = await context.newPage();
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.locator('[data-floor-toggle]').tap();
  const rows = page.locator('#sl-floors [data-floor-btn]');
  await expect(rows).toHaveCount(FLOORS.length);
  expect(
    await page.locator('#sl-floors').evaluate((el) => el.scrollHeight > el.clientHeight),
    'the popover must overflow at this height for the test to bite'
  ).toBe(true);
  const bar = (await page.locator('#statusline').boundingBox())!;
  for (const { fl } of FLOORS) {
    const row = page.locator(`#sl-floors [data-floor-btn="${fl}"]`);
    await row.scrollIntoViewIfNeeded();
    const box = (await row.boundingBox())!;
    expect(box.y, `${fl} starts above the viewport`).toBeGreaterThanOrEqual(0);
    expect(box.y + box.height, `${fl} runs under the statusline`).toBeLessThanOrEqual(bar.y);
  }
  await context.close();
});

test('in a short window every link of the burger panel can be reached', async ({ page }) => {
  await page.setViewportSize({ width: 640, height: 360 });
  await page.goto('./config/');
  await page.locator('#nav-burger').click();
  const last = page.locator('#nav-links a').last();
  await last.focus();
  const [box, bar] = [await last.boundingBox(), await page.locator('#statusline').boundingBox()];
  expect(box!.y + box!.height).toBeLessThanOrEqual(bar!.y);
});

test('at 400% zoom on a laptop every reveal still shows, and both office controls stay on screen', async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 180 });
  await gotoLive(page);
  // The upper of the two.
  await expect
    .poll(async () => (await page.locator('#office-audio').boundingBox())!.y)
    .toBeGreaterThanOrEqual(0);
  await page.evaluate(async () => {
    for (let y = 0; y < document.documentElement.scrollHeight; y += innerHeight / 2) {
      window.scrollTo({ top: y, behavior: 'instant' });
      await new Promise((r) => requestAnimationFrame(r));
    }
  });
  await expect(page.locator('.reveal:not(.in)')).toHaveCount(0);
});

test('forced colours keep what is on or picked apart from what is not', async ({ page }) => {
  await page.emulateMedia({ ...SYNC_MOTION, forcedColors: 'active' });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  const [led, ground] = await page
    .locator('.tools__led--on')
    .first()
    .evaluate((el) => [
      getComputedStyle(el).backgroundColor,
      getComputedStyle(document.body).backgroundColor,
    ]);
  expect(led).not.toBe(ground);
  const underlined = (selector: string) =>
    expect(page.locator(selector).first()).toHaveCSS('text-decoration-line', 'underline');
  await underlined('.osd__chip.is-active');
  await page.goto('./contributing/#releasing');
  await underlined('.wing__toc a[aria-current]');
});

test('no horizontal overflow at phone widths (mobile pan guard)', async ({ browser }) => {
  // `body { overflow-x: hidden }` masks the desktop scrollbar, so a full-width block whose ::before glow pokes past the viewport
  // is INVISIBLE on desktop yet PANS on mobile — and a pseudo-element dodges every querySelectorAll('*') scan.
  // What overflows instead scrolls inside a page's own scroller: a code block or table
  // (config/rehype-scroll-focus.mjs) or a diagram body (config/rehype-beautiful-mermaid.mjs), each a tab stop.
  let scrollersSeen = 0;
  for (const [path, width] of [
    ['./', 320], // iPhone SE — the narrowest supported
    ['./', 360],
    ['./', 390],
    ['./', 430],
    ['./', 768],
    ['./config/', 390],
    ['./config/', 768],
    ['./how-it-works/', 375],
    ['./contributing/', 375],
    ['./how-it-works/', 768],
    // Every reading page (the blog's lobby, each doc and post) at the narrowest width: a wide pre, a long link or a diagram pans there first (#503).
    ...readingRoutes().map((route) => [`./${route}`, 320] as const),
  ] as const) {
    const context = await browser.newContext({
      viewport: { width, height: 820 },
      isMobile: true,
      hasTouch: true,
    });
    const page = await context.newPage();
    await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
    await page.goto(path);
    // The reported symptom is a drag at the BOTTOM — measure there, after any late layout settles.
    await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
    const { scrollW, clientW, innerW } = await page.evaluate(() => ({
      scrollW: document.documentElement.scrollWidth,
      clientW: document.documentElement.clientWidth,
      innerW: window.innerWidth,
    }));
    expect(
      scrollW,
      `${path} at ${width}px is ${scrollW - clientW}px wider than the viewport (horizontal pan)`
    ).toBeLessThanOrEqual(clientW);
    expect(
      innerW,
      `${path} at ${width}px: window.innerWidth expanded to ${innerW}px (${innerW - width}px past the device width — over-wide content grew the emulated viewport)`
    ).toBeLessThanOrEqual(width);
    const scrollers = await page.evaluate(() =>
      [...document.querySelectorAll('article.prose *')]
        .filter(
          (e) => /auto|scroll/.test(getComputedStyle(e).overflowX) && e.scrollWidth > e.clientWidth
        )
        .map((e) => ({ tag: e.tagName.toLowerCase(), tabIndex: (e as HTMLElement).tabIndex }))
    );
    scrollersSeen += scrollers.length;
    for (const s of scrollers) {
      expect(s.tabIndex, `${path} at ${width}px: a ${s.tag} scroller is not a tab stop`).toBe(0);
    }
    await context.close();
  }
  expect(scrollersSeen, 'no page scroller to hold to the tab-stop check').toBeGreaterThan(0);
});

test('the hero copy clears the floating nav at phone viewports (vertical overlap guard)', async ({
  browser,
}) => {
  // The hero is min-height:100svh with the copy BOTTOM-anchored, so a copy that outgrows the viewport gives way at its TOP and the
  // eyebrow slides under the floating nav. reducedMotion pins `rise` to its SETTLED position — a mid-animation read masks regressions.
  for (const [width, height] of [
    [402, 700],
    [360, 640],
    [402, 874],
  ] as const) {
    const context = await browser.newContext({
      viewport: { width, height },
      isMobile: true,
      hasTouch: true,
      reducedMotion: 'reduce',
    });
    const page = await context.newPage();
    await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
    await page.goto('./');
    const { navBottom, eyebrowTop } = await page.evaluate(() => ({
      navBottom: document.querySelector('.nav .nav__inner')!.getBoundingClientRect().bottom,
      eyebrowTop: document.querySelector('.hero__copy .eyebrow')!.getBoundingClientRect().top,
    }));
    expect(
      eyebrowTop,
      `at ${width}x${height} the hero eyebrow (top ${eyebrowTop}px) sits under the floating nav (bottom ${navBottom}px)`
    ).toBeGreaterThanOrEqual(navBottom);
    await context.close();
  }
});

test('docs-table code cells render single-line (column-collapse guard)', async ({ browser }) => {
  // `.prose :not(pre) > code`'s overflow-wrap:anywhere feeds its soft-wrap opportunities into MIN-CONTENT intrinsic sizing (unlike
  // break-word), so table auto-layout crushed the /config Key column to ~1ch. The pan guard above never sees it: a collapse doesn't widen the page.
  const context = await browser.newContext({
    viewport: { width: 390, height: 820 },
    isMobile: true,
    hasTouch: true,
  });
  const page = await context.newPage();
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./config/');
  const cells = await page.evaluate(() => {
    const code = [...document.querySelectorAll('.prose table th code, .prose table td code')];
    return {
      total: code.length,
      wrapped: code.filter((c) => c.getClientRects().length > 1).map((c) => c.textContent),
    };
  });
  expect(
    cells.total,
    'the /config tables rendered no code cells — selector drifted?'
  ).toBeGreaterThan(0);
  expect(cells.wrapped, 'code tokens inside table cells wrapped mid-token').toEqual([]);
  await context.close();
});

test('text over the live office carries its own scrim (.text-scrim)', async ({ page }) => {
  await gotoLive(page);
  // The hero copy is deliberately BARE (no plate): legibility comes from the --office-ink tokens, graded by the WCAG test below.
  const heroBg = await page.evaluate(
    () => getComputedStyle(document.querySelector('.hero .statement-sub')!).backgroundColor
  );
  expect(heroBg).toBe('rgba(0, 0, 0, 0)');
  const ghostBg = await page.evaluate(
    () => getComputedStyle(document.querySelector('.hero__ghost')!).backgroundColor
  );
  expect(ghostBg).toBe('rgba(0, 0, 0, 0)');

  expect(await page.locator('.install__note.text-scrim').count()).toBe(1);
  // The roster rows stay BARE (user verdict) — the plate must never come back.
  expect(await page.locator('#showcase .roster__row.text-scrim').count()).toBe(0);
  // Inside the card, text-scrim's negative office-margin is zeroed so the
  // plate's visible edge aligns with the tabs/command column.
  const [noteX, tabsX] = await page.evaluate(() => [
    document.querySelector('.install__note')!.getBoundingClientRect().x,
    document.querySelector('.install__tabs')!.getBoundingClientRect().x,
  ]);
  expect(Math.abs(noteX - tabsX)).toBeLessThan(1);
});

/** How many times another moment's luminance a day moment must reach to read as clearly the brighter. */
const FAR_BRIGHTER = 1.2;

/** The office canvas's own mean luminance at `at`, before any page dimmer: what the sun and weather drew. */
async function officeLuminanceAt(page: Page, at: string): Promise<number> {
  await pinOfficeMoment(page, at, 'night');
  await page.goto('./');
  await settleReveals(page);
  await settleAnimations(page);
  await officeGrounds(page, '.hero .statement-sub');
  return page.evaluate(() => {
    const c = document.getElementById('office-live') as HTMLCanvasElement;
    const copy = document.createElement('canvas');
    copy.width = c.width;
    copy.height = c.height;
    const ctx = copy.getContext('2d')!;
    ctx.drawImage(c, 0, 0);
    const px = ctx.getImageData(0, 0, copy.width, copy.height).data;
    let sum = 0;
    for (let i = 0; i < px.length; i += 4)
      sum += 0.2126 * px[i] + 0.7152 * px[i + 1] + 0.0722 * px[i + 2];
    return sum / (px.length / 4);
  });
}

test.describe('the office moments still span the light range', () => {
  test.use({ timezoneId: 'UTC' });
  test('the sun-highest moment is far brighter than the rest, the overcast night no brighter than morning and evening', async ({
    page,
  }) => {
    test.setTimeout(120_000);
    const lum: number[] = [];
    for (const { at } of OFFICE_MOMENTS) lum.push(await officeLuminanceAt(page, at));
    const [noon, night, morning, evening] = lum;
    expect(noon, 'sun-highest moment is not far brighter than the rest').toBeGreaterThan(
      FAR_BRIGHTER * Math.max(night, morning, evening)
    );
    expect(night, 'overcast night is brighter than the morning or evening').toBeLessThanOrEqual(
      Math.min(morning, evening)
    );
  });
});

test.describe('the office keeps the visitor’s zone', () => {
  // UTC+09:00 all year (tzdb `asia:2169-2170`, eggert/tz 8fbf8fe643d2, its last DST rule 1951): Tokyo reads the
  // morning moment as day and the sun-highest one as night. Read with the offset's sign flipped, both are night; read
  // in UTC, the second is the brighter.
  test.use({ timezoneId: 'Asia/Tokyo' });
  test('Tokyo reads the morning moment as day and the sun-highest one as night', async ({
    page,
  }) => {
    test.setTimeout(120_000);
    const [sunHighest, , morning] = OFFICE_MOMENTS;
    const dayInTokyo = await officeLuminanceAt(page, morning.at);
    const nightInTokyo = await officeLuminanceAt(page, sunHighest.at);
    expect(dayInTokyo, 'the office did not read the browser’s zone').toBeGreaterThan(
      FAR_BRIGHTER * nightInTokyo
    );
  });
});

// The floating nav's text controls, which lie bare over the office.
const NAV_OVER_OFFICE = [
  `#nav-links > a[href$="/${BLOG_ROUTE}"]`,
  `#nav-links > a[href$="#${floorById('app').id}"]`,
  '#nav-links > a[target="_blank"]',
  '.nav__docs-btn',
];

test('a recording is smoothed as it shrinks, so the words in it stay whole', async ({ page }) => {
  for (const [path, recordings] of [
    ['./', 'video, .pantry__still img, img.terminal__screen:not([data-vibing-poster])'],
    ['./404.html', 'img.terminal__screen'],
  ]) {
    await page.goto(path);
    const scaling = await page
      .locator(recordings)
      .evaluateAll((all) => all.map((el) => getComputedStyle(el).imageRendering));
    expect(new Set(scaling), path).toEqual(new Set(['auto']));
  }
});

/** The WCAG AA floor of `selector`'s first match: large text's from 18pt, else body text's. 14pt bold text gets body text's, though WCAG counts it large (https://www.w3.org/TR/WCAG22/#dfn-large-scale). */
async function textFloor(page: Page, selector: string): Promise<number> {
  const large = await page
    .locator(selector)
    .first()
    .evaluate((el) => {
      const pt = parseFloat(getComputedStyle(el).fontSize) * 0.75;
      return pt >= 18;
    });
  return large ? AA_LARGE_TEXT : AA_TEXT;
}

/** Every shown text of the page with no opaque ground or background image under it, each marked so that it has a selector. */
async function bareTexts(page: Page): Promise<{ selector: string; name: string; kind: string }[]> {
  const namer = await elementNamer(page);
  return page.evaluate((nameOf) => {
    const bare = [...document.body.querySelectorAll<HTMLElement>('*')].filter((el) => {
      const box = el.getBoundingClientRect();
      if (
        ![...el.childNodes].some((n) => n instanceof Text && n.data.trim() !== '') ||
        !el.checkVisibility({ opacityProperty: true, visibilityProperty: true }) ||
        box.width <= 1
      )
        return false;
      for (let n: Element | null = el; n && n !== document.body; n = n.parentElement) {
        const { backgroundColor, backgroundImage, backgroundClip } = getComputedStyle(n);
        // Only a see-through colour serializes with an alpha (https://drafts.csswg.org/css-color-4/#serializing-color-values).
        if (!/^rgba\(|\/ /.test(backgroundColor)) return false;
        if (backgroundImage !== 'none' && backgroundClip !== 'text') return false;
      }
      return true;
    });
    return bare.map((el, i) => {
      el.dataset.bare = `${i}`;
      return {
        selector: `[data-bare='${i}']`,
        name: nameOf(el),
        // The nav bar's texts lie over different parts of the office, so each is its own kind.
        kind: `${el.closest('section, footer')?.id ?? i} ${getComputedStyle(el).color}`,
      };
    });
  }, namer);
}

/** The width of a desktop's window, and of a phone's, where the nav folds into its burger and links wrap. */
const RING_WIDTHS = [1280, 360];

for (const path of ['./', ...readingRoutes().map((route) => `./${route}`), './404.html'])
  test(`every focus ring shows both its bands, whole: ${path}`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.goto(path);
    for (const width of RING_WIDTHS) {
      const label = `${path} at ${width}px`;
      await page.setViewportSize({ width, height: 800 });
      await sweepRings(page, 'body', label);
      // A menu, a tab's panel: what a press shows is what the pressed control's `aria-controls` names.
      const panels = await page
        .locator('[aria-controls]:visible')
        .evaluateAll((els) => els.map((el) => el.getAttribute('aria-controls')!));
      for (const panel of panels) {
        const opener = `[aria-controls='${panel}']`;
        await page.click(opener);
        await expect(page.locator(`#${panel}`)).toBeVisible();
        await sweepRings(page, `${opener}, #${panel}`, `${label}, #${panel} open`);
        await page.keyboard.press('Escape');
      }
    }
  });

test('every focus ring shows both its bands, whole: the controls reduced motion hides, and the journey under way', async ({
  page,
}) => {
  await gotoLive(page);
  await settleReveals(page);
  await settleAnimations(page);
  await sweepRings(page, 'body', './ live');
  const hooks = await gotoJourney(page);
  await hooks.first().click();
  await expect(hooks.nth(1)).toBeEnabled();
  await sweepRings(page, '.fig--journey', 'the journey');
});

test(`a CSS animation that starts itself ends within ${MOTION_LIMIT_S} seconds, and reduced motion ends it at once`, async ({
  page,
}) => {
  // Over what global.css's reduced-motion clamp leaves of a run, and under any run it should have cut.
  const AT_ONCE_MS = 1;
  const outlasting = (ms: number) =>
    page.evaluate(
      ({ ms, AT_ONCE_MS }) =>
        document
          .getAnimations()
          .filter(
            (a): a is CSSAnimation =>
              a instanceof CSSAnimation &&
              Number(a.effect!.getComputedTiming().endTime) > ms &&
              // hover alone shows it, so only its length is exempt
              (ms === AT_ONCE_MS ||
                !(a.effect as KeyframeEffect).target!.closest('.hero__badge-name'))
          )
          .map((a) => a.animationName),
      { ms, AT_ONCE_MS }
    );
  await page.goto('./');
  await expect(page.locator('.hl')).toHaveCSS('animation-name', 'shimmer');
  expect(await outlasting(MOTION_LIMIT_S * 1000)).toEqual([]);
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.reload();
  expect(await outlasting(AT_ONCE_MS)).toEqual([]);
});

for (const theme of VALID_THEMES) {
  test(`bare text over the still poster clears WCAG AA: ${theme}`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.addInitScript((t) => localStorage.setItem('pix-theme', t), theme);
    await page.goto('./');
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    await settleReveals(page);
    await settleAnimations(page);
    const texts = await bareTexts(page);
    expect(texts.length, 'the page has no bare text').toBeGreaterThan(0);
    const under: string[] = [];
    for (const { selector, name } of texts) {
      const floor = await textFloor(page, selector);
      const ratio = await paintedContrast(page, selector);
      if (ratio < floor) under.push(`${name}: ${ratio.toFixed(2)}:1, under ${floor}:1`);
    }
    expect(under, `${theme}: bare text under its WCAG AA floor`).toEqual([]);
  });
}

atOfficeMoments(
  'bare text over the office clears WCAG AA at the real office composite',
  VALID_THEMES,
  async (page, theme, moment) => {
    // The hero copy has no plate, so legibility rests entirely on the ink token clearing contrast against what the office
    // ACTUALLY renders behind it — hence `paintedContrast` over real canvas pixels, not a --screen proxy.
    await page.goto('./');
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    await settleReveals(page);
    await settleAnimations(page);

    const graded = new Set<string>();
    for (const { selector, name, kind } of await bareTexts(page)) {
      const floor = await textFloor(page, selector);
      // Grading all of them outlasts the test's time limit, so the first of a section's texts
      // of one ink and floor stands for the rest, whose own patch of office goes ungraded.
      if (graded.has(`${kind} ${floor}`)) continue;
      graded.add(`${kind} ${floor}`);
      const ratio = await paintedContrast(page, selector);
      expect(
        ratio,
        `${theme} ${moment} ${name}: WCAG AA floor is ${floor}:1; measured ${ratio.toFixed(2)}:1`
      ).toBeGreaterThanOrEqual(floor);
    }
    for (const selector of [...NAV_OVER_OFFICE, '.hero__ghost']) {
      const link = page.locator(selector).first();
      const ink = () => link.evaluate((el) => getComputedStyle(el).color);
      const atRest = await ink();
      await link.hover();
      await expect
        .poll(ink, `${theme} ${moment} ${selector}: hover changes nothing`)
        .not.toBe(atRest);
      await settleAnimations(page);
      const ratio = await paintedContrast(page, selector);
      expect(
        ratio,
        `${theme} ${moment} ${selector} hovered: WCAG AA floor is ${AA_TEXT}:1; measured ${ratio.toFixed(2)}:1`
      ).toBeGreaterThanOrEqual(AA_TEXT);
    }

    for (const selector of ['.nav__install', '.btn-primary']) {
      const fill = () =>
        page
          .locator(selector)
          .first()
          .evaluate((el) => {
            const style = getComputedStyle(el);
            return `${style.backgroundImage} ${style.backgroundColor}`;
          });
      const restFill = await fill();
      await page.locator(selector).first().hover();
      expect(await fill(), `${theme} ${moment} ${selector}: hover changes nothing`).not.toBe(
        restFill
      );
      // Graded at once and settled: a fill that fades in is see-through on its first frames.
      for (const frame of ['at once', 'settled']) {
        if (frame === 'settled') await settleAnimations(page);
        const hovered = await paintedContrast(page, selector);
        expect(
          hovered,
          `${theme} ${moment} ${selector} hovered, ${frame}: WCAG AA floor is ${AA_TEXT}:1; measured ${hovered.toFixed(2)}:1`
        ).toBeGreaterThanOrEqual(AA_TEXT);
      }
    }
  }
);

atOfficeMoments('plate and chip text clears WCAG AA', VALID_THEMES, async (page, theme, moment) => {
  // Two DOM-plate populations: the page's OPAQUE plates, and the TRANSLUCENT --screen chips whose ground is the office pixel behind them.
  // DRACULA is visitor-reachable via `?theme=dracula`, yet Lighthouse scores one pinned theme.
  const PLATE_SURFACES: Record<string, string[]> = {
    './': [
      '.terminal__title',
      '.osd__chip',
      '.stage__caption',
      '.vibing__ticks span',
      '.footer__line a',
      '.footer__sep',
      '.nav__version',
      '.nav__install',
      '.install__panel .line > span',
      '.app__copy .eyebrow',
      '.app__copy .statement',
      '.app__lead',
      '.app__features li',
      '.app__features code',
      '.app__note',
    ],
    './404.html': ['.terminal__title'],
    './how-it-works/': [
      '.prose :not(pre) > code',
      '.prose a > code',
      '.wing__pager-dir',
      '.nav__install',
      '.nav__soon',
    ],
    './how-we-build/': ['.fig__title', '.fig-card__role', '.fig-card__acts'],
    './blog/ten-days-of-making-the-cutaway-fast/': [
      '.post__meta',
      '.post__lede',
      '.fig__title',
      '.fig-budget__frame',
      '.fig-budget__takes',
      '.fig-pane__what',
      '.fig-pane__count',
    ],
    [`./${BLOG_ROUTE}`]: ['.posts time', '.posts a', '.posts p'],
  };

  let swept = 0;
  for (const [route, selectors] of Object.entries(PLATE_SURFACES)) {
    await page.goto(route);
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    await settleReveals(page);
    await settleAnimations(page);
    for (const selector of selectors) {
      const count = await page.locator(selector).count();
      expect(count, `${theme} ${route}: no ${selector} to sweep`).toBeGreaterThan(0);
      for (let i = 0; i < count; i++) {
        const ratio = await paintedContrast(page, selector, i);
        expect(
          ratio,
          `${theme} ${moment} ${route} ${selector}[${i}]: WCAG AA floor is ${AA_TEXT}:1; measured ${ratio.toFixed(2)}:1`
        ).toBeGreaterThanOrEqual(AA_TEXT);
        swept++;
      }
    }
  }
  expect(swept, `${theme}: swept nothing`).toBeGreaterThan(0);
});

test('every doc and post diagram: its SVG text clears WCAG AA, its boxes have a 3:1 boundary, in every theme', async ({
  page,
}) => {
  // The diagram's ink is SVG `fill`, which axe's color-contrast, Lighthouse's
  // too (https://github.com/GoogleChrome/lighthouse/blob/v13.8.0/core/audits/accessibility/color-contrast.js#L29),
  // never reads (axe-core reads `-webkit-text-fill-color` or `color`:
  // https://github.com/dequelabs/axe-core/blob/v4.14.1/lib/commons/color/get-foreground-color.js#L76-L81),
  // and its plate is the last <rect> before the <text> in its own <g>
  // (node fill, subgraph header, edge-label backing) — never a CSS background.
  // A <path> shape (diamond, stadium) would fall back to the frame and grade vacuously.
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  for (const theme of VALID_THEMES) {
    let swept = 0;
    for (const { route } of markdownPages()) {
      await page.goto(`./${route}?theme=${theme}`);
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      const diagrams = await page.evaluate(() =>
        [...document.querySelectorAll('.fig--diagram')].map((figure) => {
          const svg = figure.querySelector('svg[role="img"]')!;
          const frame = getComputedStyle(svg).backgroundColor;
          return {
            shapes: svg.querySelectorAll(':is(.node, .subgraph)').length,
            boxes: [...svg.querySelectorAll(':is(.node, .subgraph) > rect:first-child')].map(
              (rect) => ({
                label: rect.parentElement?.getAttribute('data-label') ?? '',
                fill: getComputedStyle(rect).fill,
                stroke: getComputedStyle(rect).stroke,
              })
            ),
            samples: [...svg.querySelectorAll('text')].map((text) => {
              let plate: Element | null = null;
              for (const sib of Array.from(text.parentElement?.children ?? [])) {
                if (sib === text) break;
                if (sib.tagName === 'rect') plate = sib;
              }
              return {
                label: text.textContent?.trim() ?? '',
                ink: getComputedStyle(text).fill,
                plate: plate ? getComputedStyle(plate).fill : frame,
                frame,
              };
            }),
          };
        })
      );
      for (const { shapes, boxes, samples } of diagrams) {
        expect(boxes.length, `${theme} ${route}: no diagram boxes to sweep`).toBeGreaterThan(0);
        expect(boxes.length, `${theme} ${route}: a shape that is no rectangle goes ungraded`).toBe(
          shapes
        );
        for (const { label, fill, stroke } of boxes) {
          // A box a reader must parse needs a boundary
          // (WCAG 1.4.11, https://www.w3.org/TR/WCAG22/#non-text-contrast).
          const interior = parseRgb(fill).slice(0, 3) as [number, number, number];
          const [r, g, b, a] = parseRgb(stroke);
          const ratio = contrastRatio(compositeOver([r, g, b, a], interior), interior);
          expect(
            ratio,
            `${theme} ${route} diagram box "${label}": stroke vs fill floor is ${AA_NON_TEXT}:1; measured ${ratio.toFixed(2)}:1`
          ).toBeGreaterThanOrEqual(AA_NON_TEXT);
        }
        expect(samples.length, `${theme} ${route}: no diagram text to sweep`).toBeGreaterThan(0);
        for (const { label, ink, plate, frame } of samples) {
          const ground = compositeOver(
            parseRgb(plate),
            parseRgb(frame).slice(0, 3) as [number, number, number]
          );
          const [r, g, b, a] = parseRgb(ink);
          const ratio = contrastRatio(compositeOver([r, g, b, a], ground), ground);
          expect(
            ratio,
            `${theme} ${route} diagram "${label}": WCAG AA floor is ${AA_TEXT}:1; measured ${ratio.toFixed(2)}:1`
          ).toBeGreaterThanOrEqual(AA_TEXT);
        }
      }
      swept += diagrams.length;
    }
    // teeth: pages that stopped framing diagrams would pass vacuously
    expect(swept, `${theme}: no diagram swept across the docs and the posts`).toBeGreaterThan(0);
  }
});

test('hero badge row: one chip per registered source, matching the tools-table row count', async ({
  page,
}) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  const chips = page.locator('.hero__badges .hero__badge');
  await expect(chips).toHaveCount(supportedSources.length);
  await expect(chips.first().locator('.hero__badge-code')).toHaveText(
    supportedSources[0].badge.replace('·', '')
  );
  await expect(chips.first()).toHaveAttribute('aria-label', supportedSources[0].name);
  // Chips are not copy text: a UA/inherit regression here re-introduces the
  // per-glyph arrow↔I-beam flicker.
  await expect(chips.first()).toHaveCSS('cursor', 'default');

  const tableRows = page.locator('.tools tbody:not(.tools__planned) tr');
  await expect(tableRows).toHaveCount(supportedSources.length);
});

// Widths and root font sizes that wrap the chip row at rest into 1, 2 and 3 lines: the prompt row is
// fixed, so the hero must not move however the strip wraps.
for (const { width, rootPx } of [
  { width: 1440, rootPx: 16 },
  { width: 880, rootPx: 16 },
  { width: 760, rootPx: 16 },
  { width: 480, rootPx: 16 },
  { width: 1440, rootPx: 22 },
]) {
  test(`hero badge hover swaps the prompt text and moves nothing at ${width}px, root ${rootPx}px`, async ({
    page,
  }) => {
    await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
    const rect = (sel: string) =>
      page.evaluate((s) => {
        const r = document.querySelector(s)!.getBoundingClientRect();
        return [r.x, r.y, r.width, r.height];
      }, sel);
    const settle = () => settleAnimations(page);
    await page.setViewportSize({ width, height: 900 });
    await page.goto('./');
    await page.evaluate((px) => (document.documentElement.style.fontSize = `${px}px`), rootPx);
    const chips = page.locator('.hero__badges .hero__badge');
    const watched = ['.hero__copy h1', '.hero__prompt', '.hero__badges', '.hero__cta'];
    await settle();
    const rest = await Promise.all(watched.map(rect));
    // What the prompt row SHOWS: the children neither faded out nor clipped away.
    const shown = () =>
      page.evaluate(() =>
        [...document.querySelectorAll('.hero__prompt > *')]
          .filter(
            (el) =>
              getComputedStyle(el).opacity !== '0' &&
              getComputedStyle(el.firstElementChild ?? el).clipPath !== 'inset(0px 100% 0px 0px)'
          )
          .map((el) => el.textContent!.replace(/\s+/g, ' ').trim())
      );
    for (let i = 0; i < supportedSources.length; i++) {
      const chip = chips.nth(i);
      const chipRest = (await chip.boundingBox())!;
      await chip.hover();
      await settle();
      const at = `${width}px, root ${rootPx}px, chip ${i}`;
      expect(await Promise.all(watched.map(rect)), `${at}: hover moved the hero`).toEqual(rest);
      expect(await chip.boundingBox(), `${at}: the chip itself resized`).toEqual(chipRest);
      expect(await shown(), `${at}: prompt does not show the name`).toEqual([
        `$ ${supportedSources[i].name}`,
      ]);
    }
    await page.mouse.move(0, 0);
    await settle();
    expect(await shown(), 'default prompt not restored').toEqual([
      `$ works with ${supportedSources.length} coding CLIs →`,
    ]);
    expect(await Promise.all(watched.map(rect))).toEqual(rest);
  });
}

test('hero prompt line links to the tools board', async ({ page }) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  const link = page.locator('.hero__prompt-default');
  await expect(link).toHaveAttribute('href', '#tools');
  await expect(link).toHaveCSS('cursor', 'pointer');
  await link.click();
  await expect(page).toHaveURL(/#tools$/);
});

test('reduced motion: the prompt reveals the hovered name instantly', async ({ browser }) => {
  // Under RM the reveal's transition is zeroed by global.css's UNIVERSAL clamp — Hero.astro deliberately carries NO
  // per-component arm (dead code under that !important). Motion removed ≠ feature removed: the hover rule still opens the clip.
  const context = await browser.newContext({ reducedMotion: 'reduce' });
  const page = await context.newPage();
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.waitForLoadState('networkidle');
  const chip = page.locator('.hero__badges .hero__badge').nth(6);
  const label = page.locator('.hero__badge-name > span').nth(6);
  const durationSecs = await label.evaluate((el) =>
    parseFloat(getComputedStyle(el).transitionDuration)
  );
  expect(durationSecs).toBeLessThan(0.001);
  await expect(label).toHaveCSS('clip-path', 'inset(0px 100% 0px 0px)');
  const restBox = (await chip.boundingBox())!;
  await page.mouse.move(restBox.x + restBox.width / 2, restBox.y + restBox.height / 2);
  await expect(label).toHaveCSS('clip-path', 'inset(0px)');
  await context.close();
});

atOfficeMoments(
  'hero prompt ink (default, hover, every chip name) clears WCAG AA at the real office composite',
  VALID_THEMES,
  async (page, theme, moment) => {
    await page.goto('./');
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    await settleReveals(page);
    await settleAnimations(page);
    const ratios: [string, number][] = [
      ['default prompt', await paintedContrast(page, '.hero__prompt-default')],
    ];
    for (let i = 0; i < supportedSources.length; i++) {
      ratios.push([supportedSources[i].name, await paintedContrast(page, '.hero__badge-name', i)]);
    }
    const link = (await page.locator('.hero__prompt-default').boundingBox())!;
    await page.mouse.move(link.x + 8, link.y + link.height / 2);
    ratios.push(['default prompt hover', await paintedContrast(page, '.hero__prompt-default')]);
    for (const [what, ratio] of ratios) {
      expect(
        ratio,
        `${theme} ${moment} ${what}: WCAG AA floor is ${AA_TEXT}:1; measured ${ratio.toFixed(2)}:1`
      ).toBeGreaterThanOrEqual(AA_TEXT);
    }
  }
);

test('a keyboard-focused default prompt link stays visible over a hovered chip, and the name stays off', async ({
  page,
}) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.waitForLoadState('networkidle');
  await settleAnimations(page);
  const link = page.locator('.hero__prompt-default');
  const names = page.locator('.hero__badge-name > span');
  const rect = () =>
    page.evaluate(() => {
      const r = document.querySelector('.hero__prompt')!.getBoundingClientRect();
      return [r.x, r.y, r.width, r.height];
    });
  const rest = await rect();
  const chip = page.locator('.hero__badges .hero__badge').nth(3);
  const box = (await chip.boundingBox())!;
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await link.focus();
  expect(await link.evaluate((el) => el.matches(':focus-visible')), 'link not focus-visible').toBe(
    true
  );
  await expect(link).toHaveCSS('opacity', '1');
  for (let i = 0; i < supportedSources.length; i++) {
    await expect(names.nth(i)).toHaveCSS('clip-path', 'inset(0px 100% 0px 0px)');
  }
  expect(await rect()).toEqual(rest);
});

test('hero badge hues clear WCAG AA against their theme-aware chip surface (day + night)', async ({
  page,
}) => {
  // Same-hue text on same-hue ground is exactly where contrast silently dies: the cell is TINTED with the badge's own hue
  // per theme, so sweep every rendered hue in both themes, and the code text.
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  for (const theme of ['day', 'night'] as const) {
    await page.goto(`./?theme=${theme}`);
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);

    const chips = await page.evaluate(() =>
      [...document.querySelectorAll('.hero__badge')].map((li) => ({
        codeColor: getComputedStyle(li.querySelector('.hero__badge-code')!).color,
        chipBg: getComputedStyle(li).backgroundColor,
        label: li.getAttribute('aria-label'),
      }))
    );
    expect(chips.length, `${theme}: no .hero__badge chips rendered`).toBe(supportedSources.length);
    for (const { codeColor, chipBg, label } of chips) {
      const bg = parseRgb(chipBg).slice(0, 3) as [number, number, number];
      const fg = parseRgb(codeColor).slice(0, 3) as [number, number, number];
      const ratio = contrastRatio(fg, bg);
      expect(
        ratio,
        `${theme} "${label}" code: WCAG AA floor is ${AA_TEXT}:1; ${codeColor} on cell ${chipBg} measured ${ratio.toFixed(2)}:1`
      ).toBeGreaterThanOrEqual(AA_TEXT);
    }
  }
});

test('tenant board text (badges, legend, planned rows, soon marks, star plaque) clears WCAG AA against the dark board ground (day + night)', async ({
  page,
}) => {
  // The board's --screen ground is a THEME-INDEPENDENT literal, so sweeping
  // both themes is defense-in-depth, not an expected-to-move ratio.
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  for (const theme of ['day', 'night'] as const) {
    await page.goto(`./?theme=${theme}`);
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    await page.evaluate(() =>
      document.getElementById('tools')!.scrollIntoView({ block: 'center', behavior: 'instant' })
    );

    const boardBg = await page.evaluate(
      () => getComputedStyle(document.querySelector('.tools__board')!).backgroundColor
    );
    const bg = parseRgb(boardBg).slice(0, 3) as [number, number, number];
    const assertAA = (codeColor: string, label: string) => {
      const fg = parseRgb(codeColor).slice(0, 3) as [number, number, number];
      const ratio = contrastRatio(fg, bg);
      expect(
        ratio,
        `${theme} "${label}": WCAG AA floor is ${AA_TEXT}:1; color ${codeColor} on board ${boardBg} measured ${ratio.toFixed(2)}:1`
      ).toBeGreaterThanOrEqual(AA_TEXT);
    };

    const badges = await page.evaluate(() =>
      [...document.querySelectorAll('.tools__board .tools__badge')].map((b) => ({
        codeColor: getComputedStyle(b).color,
        label: b.textContent?.trim(),
      }))
    );
    expect(badges.length, `${theme}: no .tools__badge chips rendered`).toBe(
      supportedSources.length
    );
    for (const { codeColor, label } of badges) assertAA(codeColor, `badge ${label}`);

    // the legend always renders: the manifest always has both 'yes' and
    // 'experimental' states on screen.
    const legendColor = await page.evaluate(
      () => getComputedStyle(document.querySelector('.tools__legend')!).color
    );
    assertAA(legendColor, 'legend');

    // the plaque is its OWN .hw-panel — assert its own bg, so a future
    // divergence between the two panels' grounds can't go unnoticed.
    const plaqueBg = await page.evaluate(
      () => getComputedStyle(document.querySelector('.tools__plaque')!).backgroundColor
    );
    const assertPlaqueAA = (codeColor: string, label: string) => {
      const fg = parseRgb(codeColor).slice(0, 3) as [number, number, number];
      const ratio = contrastRatio(fg, parseRgb(plaqueBg).slice(0, 3) as [number, number, number]);
      expect(
        ratio,
        `${theme} "${label}": WCAG AA floor is ${AA_TEXT}:1; color ${codeColor} on plaque ${plaqueBg} measured ${ratio.toFixed(2)}:1`
      ).toBeGreaterThanOrEqual(AA_TEXT);
    };
    const plaqueColors = await page.evaluate(() => ({
      stars: getComputedStyle(document.querySelector('.tools__plaque-stars')!).color,
      link: getComputedStyle(document.querySelector('.tools__plaque-link')!).color,
    }));
    assertPlaqueAA(plaqueColors.stars, 'plaque stars');
    assertPlaqueAA(plaqueColors.link, 'plaque link');

    // sources.json currently has zero "planned" rows, so probe the markup SupportedTools.astro emits, injected into the real table
    // for the live cascade. PAIRED-COPY PIN: MARK() is inline and unexported, so this literal MUST track its markup by hand.
    const planned = await page.evaluate(() => {
      const table = document.querySelector('.tools__board table')!;
      const tbody = document.createElement('tbody');
      tbody.className = 'tools__planned';
      tbody.innerHTML =
        '<tr><th scope="row">Probe Tool</th><td class="tools__cell" data-state="planned">' +
        '<span class="tools__mark tools__soon" aria-hidden="true">soon</span></td></tr>';
      table.appendChild(tbody);
      const result = {
        rowColor: getComputedStyle(tbody.querySelector('th')!).color,
        soonColor: getComputedStyle(tbody.querySelector('.tools__soon')!).color,
      };
      tbody.remove();
      return result;
    });
    assertAA(planned.rowColor, 'planned row');
    assertAA(planned.soonColor, 'soon mark');
  }
});

test('pantry chitchat bubble text clears WCAG AA against its own dark ground (day + night)', async ({
  page,
}) => {
  // .pantry__bubble paints its OWN opaque --screen background, so read fg/bg
  // off the bubble element directly rather than off a panel ancestor.
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  for (const theme of ['day', 'night'] as const) {
    await page.goto(`./?theme=${theme}`);
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    await page.evaluate(() =>
      document.querySelector('.pantry')!.scrollIntoView({ block: 'center', behavior: 'instant' })
    );
    const bubbles = await page.evaluate(() =>
      [...document.querySelectorAll('.pantry__bubble')].map((b) => {
        const cs = getComputedStyle(b);
        return { color: cs.color, bg: cs.backgroundColor, label: b.textContent?.trim() };
      })
    );
    expect(bubbles.length, `${theme}: no .pantry__bubble rendered`).toBeGreaterThan(0);
    for (const { color, bg, label } of bubbles) {
      const fg = parseRgb(color).slice(0, 3) as [number, number, number];
      const bgRgb = parseRgb(bg).slice(0, 3) as [number, number, number];
      const ratio = contrastRatio(fg, bgRgb);
      expect(
        ratio,
        `${theme} "${label}": WCAG AA floor is ${AA_TEXT}:1; ${color} on ${bg} measured ${ratio.toFixed(2)}:1`
      ).toBeGreaterThanOrEqual(AA_TEXT);
    }
  }
});

test('every doc and post callout: its body copy clears WCAG AA against the callout screen (day + night + dracula)', async ({
  page,
}) => {
  // `.prose p`/`.prose li` match the callout's own <p>/<li> DIRECTLY, and a direct match always beats the --chip-ink
  // .callout__body hands DOWN — hence the sibling `a`/`code` overrides, and hence sweeping every tag.
  const TEXT_TAGS = 'p, li, strong, em, a, code';
  for (const theme of VALID_THEMES) {
    let swept = 0;
    for (const { route } of markdownPages()) {
      await page.goto(`./${route}?theme=${theme}`);
      await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
      const rows = await page.evaluate((tags) => {
        return [...document.querySelectorAll('.callout__body')].flatMap((body) => {
          const screen = getComputedStyle(body.closest('.callout')!).backgroundColor;
          return [...body.querySelectorAll(tags)].map((el) => {
            const cs = getComputedStyle(el);
            return {
              tag: el.tagName.toLowerCase(),
              color: cs.color,
              bg: cs.backgroundColor,
              screen,
              text: (el.textContent || '').trim().slice(0, 48),
            };
          });
        });
      }, TEXT_TAGS);
      for (const { tag, color, screen, text, ...row } of rows) {
        const bg = parseRgb(row.bg)[3] === 0 ? screen : row.bg;
        const ratio = contrastRatio(
          parseRgb(color).slice(0, 3) as [number, number, number],
          parseRgb(bg).slice(0, 3) as [number, number, number]
        );
        expect(
          ratio,
          `${theme} ${route} <${tag}> "${text}": WCAG AA floor is ${AA_TEXT}:1; ${color} on ${bg} measured ${ratio.toFixed(2)}:1`
        ).toBeGreaterThanOrEqual(AA_TEXT);
      }
      swept += rows.length;
    }
    // teeth: pages that stopped emitting callouts would pass vacuously
    expect(
      swept,
      `${theme}: no .callout__body text swept across the docs and the posts`
    ).toBeGreaterThan(0);
  }
});

test('the statusline feed ellipsizes on the wrapping text span, not the flex row', async ({
  page,
}) => {
  // A flex container's own overflow/text-overflow never applies to its children (the badge `<b>` and the " · {what}" run are
  // separate anonymous flex items), so the ellipsis must live on `.sl__text` — and must actually be clipping.
  await page.setViewportSize({ width: 1280, height: 720 });
  await gotoLive(page);
  // The feed's real content is a build-time GH API fetch, so its length varies
  // build to build — force the overflow deterministically instead.
  const info = await page.evaluate(() => {
    const text = document.querySelector('.sl__item .sl__text') as HTMLElement;
    text.textContent =
      'cc·pixtuoid · merged #999 · this is a deliberately very long line of feed text to force an overflow';
    const cs = getComputedStyle(text);
    return {
      overflow: cs.overflow,
      textOverflow: cs.textOverflow,
      whiteSpace: cs.whiteSpace,
      scrollWidth: text.scrollWidth,
      clientWidth: text.clientWidth,
    };
  });
  expect(info.overflow).toBe('hidden');
  expect(info.textOverflow).toBe('ellipsis');
  expect(info.whiteSpace).toBe('nowrap');
  expect(info.scrollWidth).toBeGreaterThan(info.clientWidth);
});

test('the feed hides itself, rather than show an unreadably short fragment, at a squeezed width', async ({
  page,
}) => {
  // 768-860px: .sl__text's width drops to a sliver even with a clean ellipsis —
  // hiding reads better than a fragment too short to convey anything.
  await page.setViewportSize({ width: 800, height: 720 });
  await gotoLive(page);
  await expect(page.locator('.sl__feed')).toBeHidden();
  await page.setViewportSize({ width: 1024, height: 720 });
  await expect(page.locator('.sl__feed')).toBeVisible();
});

test('the feed pauses while the tab is hidden — no ghosted double-exposure on refocus', async ({
  page,
}) => {
  // A hidden tab freezes CSS transitions but NOT setInterval: a feed that kept rotating would replay its queued
  // `is-on` fades AT ONCE on refocus (the ghosting bug).
  await page.setViewportSize({ width: 1280, height: 720 });
  await gotoLive(page);
  await expect(page.locator('.sl__item.is-on')).toHaveCount(1);

  const litIndex = () =>
    page.evaluate(() =>
      Array.from(document.querySelectorAll('.sl__item')).findIndex((el) =>
        el.classList.contains('is-on')
      )
    );

  // Force "hidden" AND read the lit line in the SAME synchronous evaluate: visibilitychange runs stopFeed → showOnlyFeed,
  // so the read can't land in the fade gap (findIndex → -1) or race a free-running 6s tick.
  const before = await page.evaluate(() => {
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
    document.dispatchEvent(new Event('visibilitychange'));
    return Array.from(document.querySelectorAll('.sl__item')).findIndex((el) =>
      el.classList.contains('is-on')
    );
  });
  expect(before).toBeGreaterThanOrEqual(0);

  // A pix:paused{false} can fire WHILE hidden, and startFeed's document.hidden
  // guard must refuse to re-arm the rotation; then wait past one 6s rotation.
  await page.evaluate(() =>
    document.dispatchEvent(new CustomEvent('pix:paused', { detail: { paused: false } }))
  );
  await page.waitForTimeout(6500);
  await expect(page.locator('.sl__item.is-on')).toHaveCount(1);
  expect(await litIndex()).toBe(before);

  await page.evaluate(() => {
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => false });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await expect(page.locator('.sl__item.is-on')).toHaveCount(1);

  // stopFeed must collapse an illegal 2+-lit state back to exactly one line.
  await page.evaluate(() => {
    document.querySelectorAll('.sl__item').forEach((el) => el.classList.add('is-on'));
    document.dispatchEvent(new CustomEvent('pix:paused', { detail: { paused: true } }));
  });
  await expect(page.locator('.sl__item.is-on')).toHaveCount(1);
});

test('footer separators never strand alone at a wrap boundary', async ({ page }) => {
  // Each "·" is grouped with the item it introduces into ONE flex item, so
  // flex-wrap can only break BETWEEN groups; pin the structure, not a pixel wrap.
  await gotoLive(page);
  const seps = await page.locator('.footer .footer__sep').all();
  expect(seps.length).toBeGreaterThan(0);
  for (const sep of seps) {
    await expect(sep.locator('xpath=..')).toHaveClass(/\bfooter__grp\b/);
  }
});

test("the footer's row fits on one line at the first width that shows its dots", async ({
  page,
}) => {
  // A dot opens its group, so a wrapped row starts a line with one.
  await gotoLive(page);
  // The row at its longest: the night clock's words show.
  await page.evaluate(() =>
    Object.assign(document.documentElement.dataset, { theme: 'night', clockNight: '1' })
  );
  await expect(page.locator('.footer__clock')).toBeVisible();
  // A wider viewport only gives the row more room, so the narrowest width that shows the dots decides.
  const shown = await firstWidthWhere(page, 900, () =>
    page
      .locator('.footer__sep')
      .first()
      .evaluate((el) => getComputedStyle(el).display !== 'none')
  );
  // The row centres items of unequal height, so one line is every item starting above the highest bottom.
  const wrapped = await page.evaluate(() => {
    const boxes = Array.from(document.querySelector('.footer__line')!.children)
      .filter((el) => (el as HTMLElement).offsetParent !== null)
      .map((el) => el.getBoundingClientRect());
    const highestBottom = Math.min(...boxes.map((box) => box.bottom));
    return boxes.filter((box) => box.top >= highestBottom).length;
  });
  expect(wrapped, `${shown}px: items on a second line`).toBe(0);
});

test('the pause control never overlaps a footer link across the mobile wrap range', async ({
  page,
}) => {
  // The footer's wrap count is non-monotonic across viewport widths (3 lines in the 360-460px band), so no flat clearance offset works — sweep the whole range.
  await gotoLive(page);
  const widths = [360, 375, 390, 393, 412, 460, 480, 768, 960];
  for (const width of widths) {
    await page.setViewportSize({ width, height: 844 });
    // expect.poll tolerates the async ResizeObserver round-trip that updates --footer-h, and re-settles scroll-bottom on each retry.
    // behavior:'instant' is load-bearing: under global.css's scroll-behavior:smooth, scrollTo(x, y) is still animating when the rect is read.
    await expect
      .poll(() =>
        page.evaluate((w) => {
          window.scrollTo({
            top: document.documentElement.scrollHeight,
            left: 0,
            behavior: 'instant',
          });
          const btn = document.getElementById('office-pause');
          if (!btn || btn.hidden) return [];
          const b = btn.getBoundingClientRect();
          return Array.from(document.querySelectorAll<HTMLAnchorElement>('.footer a'))
            .filter((a) => {
              const r = a.getBoundingClientRect();
              return !(
                r.right <= b.left ||
                r.left >= b.right ||
                r.bottom <= b.top ||
                r.top >= b.bottom
              );
            })
            .map((a) => `${w}px: ${(a.textContent || '').trim()}`);
        }, width)
      )
      .toEqual([]);
  }
});

test('the pause control never occludes in-page copy, from a phone to a centred column', async ({
  page,
}) => {
  // .office-ctl is position:fixed, so its band is CONSTANT across the whole scroll — every section's copy passes it.
  // Each spot scrolls its OWN midpoint onto the band's midpoint (worst case); scrollIntoView({block:'center'}) centers in the VIEWPORT and misses it.
  await gotoLive(page);

  async function assertClearOfPause(selector: string, nth = 0): Promise<void> {
    const overlap = await page.evaluate(
      ([sel, i]) => {
        const el = document.querySelectorAll<HTMLElement>(sel)[i];
        const btn = document.getElementById('office-pause') as HTMLElement | null;
        if (!el || !btn || btn.hidden) return { found: !!el, overlap: false };
        const b = btn.getBoundingClientRect();
        const r = el.getBoundingClientRect();
        const elAbsMid = (r.top + r.bottom) / 2 + window.scrollY;
        const bandMid = (b.top + b.bottom) / 2;
        window.scrollTo({ top: Math.max(0, Math.round(elAbsMid - bandMid)), behavior: 'instant' });
        const r2 = el.getBoundingClientRect();
        const b2 = btn.getBoundingClientRect();
        const overlap = !(
          r2.right <= b2.left ||
          r2.left >= b2.right ||
          r2.bottom <= b2.top ||
          r2.top >= b2.bottom
        );
        return { found: true, overlap };
      },
      [selector, nth] as const
    );
    const where = `${page.viewportSize()!.width}px: ${selector} #${nth}`;
    expect(overlap.found, `${where} not found`).toBe(true);
    expect(overlap.overlap, `${where} overlaps #office-pause's fixed band`).toBe(false);
  }

  // A phone, a tablet, the widest the (max-width: 960px) block reaches, the studio's two tracks at
  // their narrowest, a column that fills the page, and a centred column whose margin alone left
  // its copy under the controls.
  for (const width of [390, 768, 960, 980, 1024, 1128]) {
    await page.setViewportSize({ width, height: 844 });
    await assertClearOfPause('.hero__ghost[href="#showcase-vibing"]');
    await assertClearOfPause('.office-gap:not(.office-gap--closer) .gap-caption');
    await assertClearOfPause('.how__step:first-child .how__detail p');
    await assertClearOfPause('[data-vibing-time-label]');
    // Every roster row: above a phone's width the grid's last column ends at `.container`'s edge.
    for (let i = 0; i < (await page.locator('.roster__row').count()); i++) {
      await assertClearOfPause('.roster__row', i);
    }
    // Every dial channel: a dial wider than its panel runs past its edge.
    for (let i = 0; i < (await page.locator('.dial__ch').count()); i++) {
      await assertClearOfPause('.dial__ch', i);
    }
  }
  // Past the gutter's reach the column keeps its usual padding at both ends.
  await page.setViewportSize({ width: 1280, height: 844 });
  const [start, end] = await page
    .locator('main .container')
    .first()
    .evaluate((el) => {
      const style = getComputedStyle(el);
      return [style.paddingInlineStart, style.paddingInlineEnd];
    });
  expect(end).toBe(start);
});

test('an install copy from the Install section hires a coworker: pix:install-copy → pix:hired', async ({
  page,
  context,
}) => {
  await context.grantPermissions(['clipboard-write']);
  const errors = watchErrors(page);
  await page.addInitScript(() => {
    sessionStorage.setItem('pix-booted', '1');
    (window as { __hired?: boolean }).__hired = false;
    document.addEventListener(
      'pix:hired',
      () => ((window as { __hired?: boolean }).__hired = true)
    );
  });
  await page.goto('./');
  // hire() is a no-op before the first live frame — wait for the office.
  await expect(page.locator('.backdrop.is-live')).toBeAttached({ timeout: 15_000 });
  await page.evaluate(() =>
    document.getElementById('install')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  await page.locator('.install__panel.is-active .install__copy').click();
  await expect
    .poll(() => page.evaluate(() => (window as { __hired?: boolean }).__hired), {
      timeout: 10_000,
    })
    .toBe(true);
  expect(errors()).toEqual([]);
});

test('proof split: replay clip plays in view and obeys the page pause', async ({ page }) => {
  const errors = watchErrors(page);
  await gotoLive(page);
  await page.evaluate(() =>
    document.getElementById('proof')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  const vid = page.locator('.proof__video--wide');
  await expect(page.locator('.proof__video--tall')).toBeHidden();
  await expect
    .poll(() => vid.evaluate((v) => (v as HTMLVideoElement).currentTime))
    .toBeGreaterThan(0);
  expect(await vid.evaluate((v) => (v as HTMLVideoElement).currentSrc)).toMatch(/proof\.webm$/);
  const paused = () => vid.evaluate((v) => (v as HTMLVideoElement).paused);
  await page.evaluate(() =>
    document.dispatchEvent(new CustomEvent('pix:paused', { detail: { paused: true } }))
  );
  await expect.poll(paused).toBe(true);
  await page.evaluate(() =>
    document.dispatchEvent(new CustomEvent('pix:paused', { detail: { paused: false } }))
  );
  await expect.poll(paused).toBe(false);
  await expect(page.locator('.proof__coda')).toContainText('pixtuoid floating');
  expect(errors()).toEqual([]);
});

test('a clip the browser will not play by itself shows its native controls', async ({ page }) => {
  await page.addInitScript(() => {
    sessionStorage.setItem('pix-booted', '1');
    HTMLMediaElement.prototype.play = () =>
      Promise.reject(new DOMException('refused', 'NotAllowedError'));
  });
  await page.goto('./#showcase-agents');
  for (const clip of ['[data-stage="agents"] video', '.proof__video--wide']) {
    await page
      .locator(clip)
      .evaluate((v) => v.scrollIntoView({ block: 'center', behavior: 'instant' }));
    await expect(page.locator(clip)).toHaveAttribute('controls', '');
  }
});

// The posters' WHY is on ProofSplit; the clips wait on `preload="none"`.
for (const variant of [
  { name: 'wide', viewport: { width: 1280, height: 800 }, mobile: false },
  { name: 'narrow', viewport: { width: 390, height: 820 }, mobile: true },
]) {
  test(`proof split (${variant.name}): its demos are fetched only for the active variant, and only once the section nears the viewport`, async ({
    browser,
  }) => {
    const context = await browser.newContext({
      viewport: variant.viewport,
      isMobile: variant.mobile,
      hasTouch: variant.mobile,
    });
    const page = await context.newPage();
    const demos: string[] = [];
    page.on('request', (r) => {
      const m = /\/demos\/(proof[^/]*)$/.exec(r.url());
      if (m) demos.push(m[1]);
    });
    await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
    await page.goto('./');
    await page.waitForLoadState('networkidle');
    expect(demos, 'nothing at load — the section is screens away').toEqual([]);
    await page.evaluate(() =>
      document.getElementById('proof')!.scrollIntoView({ block: 'center', behavior: 'instant' })
    );
    const active = variant.mobile ? 'proof-tall-poster.png' : 'proof-poster.png';
    await expect.poll(() => demos).toContain(active);
    // The CAUSE, not a race with the network: the hidden variant was never promoted.
    const idle = page.locator(variant.mobile ? '.proof__video--wide' : '.proof__video--tall');
    await expect(idle).toHaveAttribute('data-poster', /poster\.png/);
    await expect(idle).not.toHaveAttribute('poster');
    const hidden = demos.filter((demo) => demo.startsWith('proof-tall') !== variant.mobile);
    expect(hidden, 'never the hidden variant').toEqual([]);
    await context.close();
  });
}

test('proof split: without JS the poster still shows, as a plain image', async ({ browser }) => {
  // Nothing promotes a data-poster without script, so the fallback is markup.
  const context = await browser.newContext({ javaScriptEnabled: false });
  const page = await context.newPage();
  await page.goto('./');
  const fallback = page.locator('#proof img.proof__video');
  await expect(fallback).toHaveAttribute('src', /proof-poster/);
  await fallback.scrollIntoViewIfNeeded();
  await expect(fallback).toBeVisible();
  await expect(page.locator('.proof__video--wide')).toBeHidden();
  await expect(page.locator('.proof__video--tall')).toBeHidden();
  await context.close();
});

test("a demo waits in a box of its own image's size", async ({ browser }) => {
  // Script off, so the proof's <noscript> image is in the DOM, as the test above finds it.
  const context = await browser.newContext({ javaScriptEnabled: false });
  const page = await context.newPage();
  for (const path of ['./', './no-such-desk/']) {
    await page.goto(path);
    const boxes = await page
      // The live channel's box holds the office's own units, not its poster's pixels.
      .locator(
        '.proof__video, .pantry__still img, .terminal__screen:not([data-units-w], [data-vibing-poster])'
      )
      .evaluateAll((els) =>
        Promise.all(
          els.map(async (el) => {
            const url = ['data-poster', 'poster', 'data-src', 'src']
              .map((name) => el.getAttribute(name))
              .find(Boolean)!;
            const image = new Image();
            image.src = url;
            await image.decode();
            return {
              url,
              box: [el.getAttribute('width'), el.getAttribute('height')],
              image: [`${image.naturalWidth}`, `${image.naturalHeight}`],
            };
          })
        )
      );
    expect(boxes.length).toBeGreaterThan(0);
    expect(boxes.map(({ url, box }) => ({ url, box }))).toEqual(
      boxes.map(({ url, image }) => ({ url, box: image }))
    );
  }
  await context.close();
});

// Nothing opens the burger, the Docs menu or an Install tab without script.
for (const viewport of [
  { width: 390, height: 844 },
  { width: 1280, height: 800 },
]) {
  test(`without JS at ${viewport.width}px every nav link and install method shows, and the nav's and Install's script-only controls go`, async ({
    browser,
  }) => {
    const context = await browser.newContext({ javaScriptEnabled: false, viewport });
    const page = await context.newPage();
    // The home page too: its floating nav has no ground of its own until this state gives it one.
    for (const path of ['./config/', './']) {
      await page.goto(path);
      const links = page.locator('#nav-links a');
      expect(await links.count()).toBeGreaterThan(0);
      const main = (await page.locator('main').boundingBox())!;
      for (const link of await links.all()) {
        await expect(link, path).toBeVisible();
        // The open links sit above the page, never over it.
        const box = (await link.boundingBox())!;
        expect(box.y + box.height, path).toBeLessThanOrEqual(main.y);
      }
      // Each link's ink against every pixel painted under it, read off a screenshot with
      // the links hidden, so whatever the page shows there is graded, the poster under a
      // ground-less bar included.
      const inks = await links.evaluateAll((as) => as.map((a) => getComputedStyle(a).color));
      await links.evaluateAll((as) => as.forEach((a) => (a.style.visibility = 'hidden')));
      const png = (await page.screenshot()).toString('base64');
      const grounds = await links.evaluateAll(async (as, png) => {
        const bytes = Uint8Array.from(atob(png), (c) => c.charCodeAt(0));
        const bmp = await createImageBitmap(new Blob([bytes], { type: 'image/png' }));
        const ctx = new OffscreenCanvas(bmp.width, bmp.height).getContext('2d')!;
        ctx.drawImage(bmp, 0, 0);
        return as.map((a) => {
          const r = a.getBoundingClientRect();
          const { data } = ctx.getImageData(r.left, r.top, r.width, r.height);
          const seen = new Set<string>();
          for (let p = 0; p < data.length; p += 4)
            seen.add(`${data[p]},${data[p + 1]},${data[p + 2]}`);
          return [...seen].map((s) => s.split(',').map(Number));
        });
      }, png);
      for (const [i, ground] of grounds.entries()) {
        const ink = parseRgb(inks[i]).slice(0, 3) as [number, number, number];
        const worst = Math.min(
          ...ground.map((px) => contrastRatio(ink, px as [number, number, number]))
        );
        expect(worst, `${path} link ${i}`).toBeGreaterThanOrEqual(AA_TEXT);
      }
      for (const button of ['#nav-burger', '#docs-btn', '#theme-toggle'])
        await expect(page.locator(button), path).toBeHidden();
      const overflow = await page.evaluate(
        () => document.documentElement.scrollWidth - document.documentElement.clientWidth
      );
      expect(overflow, path).toBeLessThanOrEqual(0);
    }

    const install = page.locator('#install');
    await install.scrollIntoViewIfNeeded();
    await expect(install.locator('.section-head.reveal')).toHaveCSS('opacity', '1');
    const panels = install.locator('.install__panel');
    expect(await panels.count()).toBeGreaterThan(1);
    for (const panel of await panels.all()) await expect(panel.locator('pre')).toBeVisible();
    await expect(install.locator('.install__tabs')).toBeHidden();
    for (const copy of await install.locator('.install__copy').all())
      await expect(copy).toBeHidden();
    await context.close();
  });
}

test('proof split: narrow viewport swaps to the tall stack of the SAME render', async ({
  browser,
}) => {
  const context = await browser.newContext({
    viewport: { width: 390, height: 820 },
    isMobile: true,
    hasTouch: true,
  });
  const page = await context.newPage();
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.evaluate(() =>
    document.getElementById('proof')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  await expect(page.locator('.proof__video--tall')).toBeVisible();
  await expect(page.locator('.proof__video--wide')).toBeHidden();
  await context.close();
});

test('proof split: narrow + reduced motion shows the tall poster, not a blank box', async ({
  browser,
}) => {
  // Nothing plays here, so the poster is all this variant ever shows.
  const context = await browser.newContext({
    viewport: { width: 390, height: 844 },
    isMobile: true,
    hasTouch: true,
    reducedMotion: 'reduce',
  });
  const page = await context.newPage();
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.evaluate(() =>
    document.getElementById('proof')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  const tall = page.locator('.proof__video--tall');
  const wide = page.locator('.proof__video--wide');
  await expect(tall).toBeVisible();
  await expect(wide).toBeHidden();
  await expect(tall).toHaveAttribute('poster', /proof-tall-poster/);
  await expect.poll(() => tall.evaluate((v) => (v as HTMLVideoElement).paused)).toBe(true);
  await context.close();
});

async function resolvedColor(
  page: Page,
  prop: 'color' | 'backgroundColor',
  cssVar: string
): Promise<string> {
  return page.evaluate(
    ([prop, cssVar]) => {
      const probe = document.createElement('span');
      probe.style[prop] = `var(${cssVar})`;
      document.body.appendChild(probe);
      const c = getComputedStyle(probe)[prop];
      probe.remove();
      return c;
    },
    [prop, cssVar] as const
  );
}

test('audit C1: night theme does not repaint chrome anchors coral (a:not(.btn) is :where()-scoped)', async ({
  page,
}) => {
  await page.addInitScript(() => {
    sessionStorage.setItem('pix-booted', '1');
    localStorage.setItem('pix-theme', 'night');
  });
  await page.goto('./');
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'night');
  // The night `a:not(.btn)` repaint (global.css) must not reach these anchors'
  // own colours; `.pantry__cite a` holds its cite ink by `color: inherit`.
  const coral = await resolvedColor(page, 'color', '--coral');
  for (const sel of ['.hero__ghost', '.nav__logo', '.tools__plaque-link', '.pantry__cite a']) {
    const color = await page
      .locator(sel)
      .first()
      .evaluate((e) => getComputedStyle(e).color);
    expect(color, `${sel} must not be the a:not(.btn) coral in night`).not.toBe(coral);
  }
});

test('audit C1 (docs): the /config pager link is not coral in night', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('pix-theme', 'night'));
  await page.goto('/config/');
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'night');
  const coral = await resolvedColor(page, 'color', '--coral');
  const color = await page
    .locator('.wing__pager-link')
    .first()
    .evaluate((e) => getComputedStyle(e).color);
  expect(color).not.toBe(coral);
});

test('audit C3/C4: tools board How column is un-dimmed (opacity 1) and OS cells centre', async ({
  page,
}) => {
  await gotoLive(page);
  const how = await page
    .locator('.tools__board td.tools__how')
    .first()
    .evaluate((e) => getComputedStyle(e).opacity);
  expect(how, 'tools__how must be opacity 1 on the board, not the base 0.7 (audit C3)').toBe('1');
  const align = await page
    .locator('.tools__cell')
    .first()
    .evaluate((e) => getComputedStyle(e).textAlign);
  expect(align, 'tools__cell must centre its LED (audit C4)').toBe('center');
});

test('audit C9: pausing the office before the pantry reveals keeps the FAQ visible', async ({
  page,
}) => {
  await gotoLive(page);
  // Pause while the pantry is off-screen, THEN reveal it — that order is the
  // repro: the pre-fix inline animationPlayState froze the pop at opacity:0.
  await page.evaluate(() =>
    document.dispatchEvent(new CustomEvent('pix:paused', { detail: { paused: true } }))
  );
  await page.evaluate(() =>
    document
      .querySelector('.pantry__scene')!
      .scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  const bubble = page.locator('.pantry__bubble').first();
  await expect(bubble).toBeVisible();
  await expect
    .poll(() => bubble.evaluate((e) => parseFloat(getComputedStyle(e).opacity)))
    .toBeGreaterThan(0.5);
});

test('resuming a paused page leaves the FAQ it has already shown in place', async ({ page }) => {
  await gotoLive(page);
  const scene = page.locator('.pantry__scene');
  const setPaused = (paused: boolean) =>
    page.evaluate(
      (p) => document.dispatchEvent(new CustomEvent('pix:paused', { detail: { paused: p } })),
      paused
    );
  await scene.evaluate((el) => el.scrollIntoView({ block: 'center', behavior: 'instant' }));
  await expect(scene).toHaveClass(/(^| )in( |$)/);
  await setPaused(true);
  await setPaused(false);
  const lines = scene.locator('.pantry__bubble, .pantry__cite');
  const opacities = await lines.evaluateAll((els) => els.map((el) => getComputedStyle(el).opacity));
  expect(new Set(opacities)).toEqual(new Set(['1']));
});

test('audit C5: ♩ hides and never persists a silent "playing" when the AudioContext constructor throws', async ({
  page,
}) => {
  // WebAudio disabled (Tor / hardened Firefox / enterprise) → `new AudioContext()`
  // THROWS, but headless Chromium's ctor SUCCEEDS — force the throw path here.
  const errors = watchErrors(page);
  await page.addInitScript(() => {
    const Throwing = function () {
      throw new Error('WebAudio disabled');
    } as unknown as typeof AudioContext;
    window.AudioContext = Throwing;
  });
  await gotoLive(page);
  const btn = page.locator('#office-audio');
  await expect(btn).toBeVisible({ timeout: 15_000 });
  await btn.click();
  await expect(btn).toBeHidden();
  await expect(btn).toHaveAttribute('aria-pressed', 'false');
  expect(await page.evaluate(() => localStorage.getItem('pix:audio'))).not.toBe('1');
  expect(errors()).toEqual([]);
});

// The tagline is baked into the page at build; no other test reads the built title.
test("the home page's title carries Cargo.toml's tagline", async ({ page }) => {
  const tagline = workspacePackageField(
    readFileSync(new URL('../../../Cargo.toml', import.meta.url), 'utf8'),
    'description'
  );
  await page.goto('./');
  await expect(page).toHaveTitle(`pixtuoid — ${tagline.replace(/\.$/, '')}`);
});

// Nothing scrolls a printed page into view, so neither the reveal observer nor the light switch acts there.
test('a printed page shows what waits to be revealed, and the hero copy the lights faded', async ({
  page,
}) => {
  await page.emulateMedia({ media: 'print' });
  await page.goto('./');
  const hidden = await page
    .locator('.reveal:not(.in)')
    .evaluateAll((els) => els.filter((el) => getComputedStyle(el).opacity !== '1').length);
  expect(await page.locator('.reveal:not(.in)').count()).toBeGreaterThan(0);
  expect(hidden).toBe(0);
  await expect(page.locator('.hero .hl')).toHaveCSS('print-color-adjust', 'exact');

  const hero = page.locator('.hero__copy');
  await page.emulateMedia({ media: 'screen' });
  await page.evaluate(() =>
    document.getElementById('install')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  await expect(hero).toHaveCSS('opacity', '0.001');
  await page.emulateMedia({ media: 'print' });
  await expect(hero).toHaveCSS('opacity', '1');
});

test('paper takes the day colours, no fixed bar, and every line of code whole', async ({
  page,
}) => {
  await page.setViewportSize({ width: 700, height: 900 });
  await page.emulateMedia({ media: 'print' });
  const printed: Record<string, string[]> = {
    './404.html': ['.eyebrow'],
    './': ['.hero__badge', '.hero__badge-code', '.install__note a'],
    './contributing/': ['.prose a'],
  };
  for (const [path, inked] of Object.entries(printed)) {
    const inks = async (theme: string) => {
      await page.goto(`${path}?theme=${theme}`);
      return page.evaluate(
        (selectors) => selectors.map((s) => getComputedStyle(document.querySelector(s)!).color),
        inked
      );
    };
    const day = await inks('day');
    for (const theme of VALID_THEMES.filter((t) => t !== 'day')) {
      expect(await inks(theme), `${path} in ${theme}: ${inked}`).toEqual(day);
    }
  }
  await expect(page.locator('.statusline')).toBeHidden();
  await expect(page.locator('.skip-link')).toBeHidden();
  const whole = await page
    .locator('.prose pre')
    .evaluateAll((els) =>
      els.map((el) => el.checkVisibility() && el.scrollWidth <= el.clientWidth)
    );
  expect(new Set(whole)).toEqual(new Set([true]));
});

test("at phone width the floating nav's buttons end as far from the right edge as its logo starts from the left, and the footer keeps its own padding", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  const { left, right, width, footer } = await page.evaluate(() => {
    const line = getComputedStyle(document.querySelector('.footer__line')!);
    return {
      left: document.querySelector('.nav__logo')!.getBoundingClientRect().left,
      right: document.querySelector('.nav__toggle')!.getBoundingClientRect().right,
      width: document.documentElement.clientWidth,
      footer: [line.paddingInlineStart, line.paddingInlineEnd],
    };
  });
  expect(Math.abs(width - right - left)).toBeLessThanOrEqual(1);
  expect(footer[1]).toBe(footer[0]);
});

for (const device of ['Galaxy Z Flip 6 Cover', 'Pixel 5 landscape']) {
  test(`on a ${device}'s viewport the nav bar ends left of the office controls`, async ({
    page,
  }) => {
    await page.setViewportSize(devices[device].viewport);
    await gotoLive(page);
    // Their columns, not their boxes: how high the controls sit follows the footer's wrap, which
    // follows the clock.
    const { nav, controls } = await page.evaluate(() => {
      const boxes = (sel: string) =>
        [...document.querySelectorAll<HTMLElement>(sel)]
          .filter((el) => !el.hidden && el.getClientRects().length > 0)
          .map((el) => el.getBoundingClientRect());
      return {
        nav: boxes('#theme-toggle, #nav-burger, .nav__links > *').map((box) => box.right),
        controls: boxes('.office-ctl').map((box) => box.left),
      };
    });
    // teeth: with either set empty, the comparison below would pass vacuously.
    expect(nav.length).toBeGreaterThan(0);
    expect(controls.length).toBeGreaterThan(0);
    expect(Math.max(...nav)).toBeLessThanOrEqual(Math.min(...controls));
  });
}

// The office is a fixed layer over the viewport alone, so what an overscroll shows past the
// viewport's edge is the page's own ground (opinion).
test("past the viewport's edge the landing page shows the theme's ground", async ({ page }) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  for (const theme of VALID_THEMES) {
    await page.goto(`./?theme=${theme}`);
    await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
    const [root, body] = await page.evaluate(() =>
      [document.documentElement, document.body].map((el) => {
        const { backgroundColor, backgroundImage } = getComputedStyle(el);
        return { backgroundColor, backgroundImage };
      })
    );
    const painted = ({ backgroundColor, backgroundImage }: typeof root) =>
      backgroundImage === 'none' && parseRgb(backgroundColor)[3] === 0
        ? null
        : `${backgroundImage} ${backgroundColor}`;
    // The canvas takes the root's background, or the body's where the root has none (CSS
    // Backgrounds 3, 2.11.1-2, https://www.w3.org/TR/css-backgrounds-3/#special-backgrounds).
    const canvasBackground = painted(root) ?? painted(body);
    const ground = `none ${await resolvedColor(page, 'backgroundColor', '--bg')}`;
    expect(canvasBackground, theme).toBe(ground);
  }
});
