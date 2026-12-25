import { floorById } from '../../config/floors.mjs';
import { expect, test, type Page } from '@playwright/test';
import { readingRoutes } from '../../config/blog.mjs';
import { DOC_DIR } from '../../config/docs.mjs';
import { REPO_BLOB } from '../../config/github.mjs';
import docs from '../../src/docs.json' with { type: 'json' };

// Runs against the PRODUCTION build (see playwright.config.ts).

function watchErrors(page: Page): () => string[] {
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(`pageerror: ${e.message}`));
  page.on('console', (msg) => {
    if (msg.type() === 'error') errors.push(`console.error: ${msg.text()}`);
  });
  return () => errors;
}

test('docs mount the statusline: route path left, install chip right, no index-only organs', async ({
  page,
}) => {
  const errors = watchErrors(page);
  await page.goto('./config/');
  const bar = page.locator('#statusline');
  await expect(bar).toBeVisible();
  await expect(bar).toContainText('~ pixtuoid docs · /config');
  await expect(bar.locator('#sl-install')).toBeAttached();
  await expect(bar.locator('[data-floor-toggle]')).toHaveCount(0);
  await expect(bar.locator('.sl__feed')).toHaveCount(0);
  await expect(bar.locator('.sl__keys')).toHaveCount(0);
  expect(errors()).toEqual([]);
});

test("every doc page's source link names its own file in this repo", async ({ page }) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  for (const { route, file } of docs) {
    await page.goto(`./${route}`);
    await expect(page.locator('.wing__source a'), route).toHaveAttribute(
      'href',
      `${REPO_BLOB}/${DOC_DIR}/${file}`
    );
  }
});

test('404 mounts the statusline too', async ({ page }) => {
  await page.goto('./no-such-desk/');
  // The 404 page is in no wing.
  await expect(page.locator('#statusline .sl__path')).toHaveText('~ pixtuoid · /404');
});

// GitHub Pages redirects a page's unslashed URL to its slashed one
// (https://github.com/slorber/trailing-slash-guide/blob/9a184c710c7d6e955a979d22c472b5a028f84b9e/README.md?plain=1#L47),
// so a link that differs from the canonical costs every click and hover-prefetch a round trip.
test("every link to one of the site's pages names that page's canonical URL", async ({
  page,
  request,
}) => {
  const canonicalPath = (html: string) =>
    new URL(/<link rel="canonical" href="([^"]+)"/.exec(html)![1]).pathname;
  const targets = new Set<string>();
  for (const from of ['./', ...readingRoutes().map((r) => `./${r}`)]) {
    await page.goto(from);
    const canonical = await page.locator('link[rel="canonical"]').getAttribute('href');
    const site = new URL(canonical!).origin;
    for (const href of await page
      .locator('a[href]')
      .evaluateAll((as) => as.map((a) => (a as HTMLAnchorElement).href))) {
      const url = new URL(href);
      const internal = url.origin === site || url.origin === new URL(page.url()).origin;
      // A file (an image, a feed) has no canonical to name.
      if (internal && !/\.[^/]+$/.test(url.pathname)) targets.add(url.pathname);
    }
  }
  expect(targets.size).toBeGreaterThan(1);
  for (const path of targets) {
    const response = await request.get(path);
    expect(response.ok(), path).toBe(true);
    expect(canonicalPath(await response.text()), path).toBe(path);
  }
});

test('the docs sidebar is an elevator panel: current-doc LED + a building bank from FLOORS', async ({
  page,
}) => {
  await page.setViewportSize({ width: 1280, height: 900 }); // rails hide below 1000px
  await page.goto('./config/');
  const panel = page.locator('.wing__sidebar');
  await expect(panel).toHaveClass(/hw-panel/);
  await expect(panel.locator('a[aria-current="page"] .led-dot')).toHaveClass(/led-selected/);
  expect(await panel.locator('.led-dot.led-selected').count()).toBe(1);
  // A bank's label sits nearer the list it names than the one above it.
  const [above, label, list] = await panel
    .locator('.wing__list, .wing__bank')
    .evaluateAll((els) => els.slice(1).map((el) => el.getBoundingClientRect()))
    .then((r) => r.map(({ y, height }) => ({ y, end: y + height })));
  expect(label.y - above.end).toBeGreaterThan(list.y - label.end);
  // the building bank lists every floor the landing page stamps from FLOORS
  const building = panel.locator('.wing__list--building a');
  await expect(building.first()).toHaveAttribute('href', /^\/#/);
  const listed = await building.count();
  await page.goto('./');
  await expect(page.locator('[data-floor]')).toHaveCount(listed);
});

test('markdown callouts render as terminal windows (note + warning)', async ({ page }) => {
  // CONTRIBUTING.md carries a "**Don't …**" blockquote → warning;
  // ARCHITECTURE.md a plain editorial one → note.
  await page.goto('./contributing/');
  const warn = page.locator('.callout--warn').first();
  await expect(warn).toBeVisible();
  await expect(warn.locator('.callout__title')).toHaveText('~ warning');
  await expect(warn.locator('.terminal__dot--r')).toBeAttached();
  await page.goto('./how-it-works/');
  const note = page.locator('.callout--note').first();
  await expect(note).toBeVisible();
  await expect(note.locator('.callout__title')).toHaveText('~ note');
});

test('tenant board: hw-panel screen, LED dots with shape distinction, sr-only values survive', async ({
  page,
}) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.evaluate(() =>
    document.getElementById('tools')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  const board = page.locator('#tools .tools__board');
  await expect(board).toHaveClass(/hw-panel/);
  // every supported CLI runs on macOS, so each row lights at least one LED
  expect(await board.locator('.tools__led--on').count()).toBeGreaterThanOrEqual(
    await board.locator('tbody:not(.tools__planned) tr').count()
  );
  expect(await board.locator('.tools__led--exp').count()).toBeGreaterThan(0);
  await expect(board.locator('td.tools__cell .sr-only').first()).toHaveText(
    /supported|experimental/
  );
});

// The lobby row wraps (`flex-wrap`), so the plaque sits beside the board only
// where the row fits both.
test('the star plaque hangs beside the tenant board when wide and under it on a phone', async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  const plaque = page.locator('#tools .tools__plaque');
  const board = page.locator('#tools .tools__board');
  for (const [width, beside] of [
    [1280, true],
    [390, false],
  ] as const) {
    await page.setViewportSize({ width, height: 844 });
    await page.goto('./');
    await expect(plaque).toHaveClass(/hw-panel/);
    await expect(plaque).toContainText('★');
    const p = (await plaque.boundingBox())!;
    const b = (await board.boundingBox())!;
    if (beside) {
      expect(p.x, `${width}px: right of the board`).toBeGreaterThanOrEqual(b.x + b.width);
      expect(p.y, `${width}px: on the board's row`).toBeLessThan(b.y + b.height);
    } else {
      expect(p.y, `${width}px: under the board`).toBeGreaterThanOrEqual(b.y + b.height);
    }
  }
});

// The board scrolls sideways when its table is wider than it, and nothing on screen says so.
test('the tenant board shows its Windows column at phone widths', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  const board = page.locator('#tools .tools__board');
  const windows = board.getByRole('columnheader', { name: 'Windows' });
  await page.goto('./');
  for (const width of [360, 390, 430, 500]) {
    await page.setViewportSize({ width, height: 844 });
    const b = (await board.boundingBox())!;
    const col = (await windows.boundingBox())!;
    expect(col.x + col.width, `${width}px: past the board's right edge`).toBeLessThanOrEqual(
      b.x + b.width
    );
  }
});

test('the skip link passes the rail: Tab goes on into the text', async ({ page }) => {
  await page.goto('./config/');
  await page.keyboard.press('Tab');
  await expect(page.locator('.skip-link')).toBeFocused();
  await page.keyboard.press('Enter');
  await page.keyboard.press('Tab');
  await expect(page.locator('.prose :focus')).toBeVisible();
});

test('in a short window every link of the rails can be reached', async ({ page }) => {
  await page.setViewportSize({ width: 1100, height: 320 });
  await page.goto('./contributing/');
  const bar = (await page.locator('#statusline').boundingBox())!;
  for (const rail of ['.wing__sidebar', '.wing__toc']) {
    expect(
      await page.locator(rail).evaluate((el) => el.scrollHeight > el.clientHeight),
      `${rail} must overflow at this height for the test to bite`
    ).toBe(true);
    const last = page.locator(`${rail} a`).last();
    await last.scrollIntoViewIfNeeded();
    const box = (await last.boundingBox())!;
    expect(box.y + box.height, `${rail}: its last link runs under the bar`).toBeLessThan(bar.y + 1);
  }
});

test('the rail marks the section being read, wherever the scroll came from', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  const mark = page.locator('[data-toc-link][aria-current]');
  for (const height of [800, 1300]) {
    await page.setViewportSize({ width: 1440, height });
    await page.goto('./config/');
    await page.locator('[data-toc-link="themes"]').click();
    await expect(mark, `${height}px: clicked`).toHaveAttribute('data-toc-link', 'themes');
    // Down past the next heading, then back up into the section.
    await page.locator('#logging--troubleshooting').evaluate((h) => h.scrollIntoView());
    await expect(mark).toHaveAttribute('data-toc-link', 'logging--troubleshooting');
    await page.evaluate(() => window.scrollBy(0, -100));
    await expect(mark, `${height}px: scrolled back up`).not.toHaveAttribute(
      'data-toc-link',
      'logging--troubleshooting'
    );
  }
});

test('a clicked contents entry is marked where the page ends too soon to raise its heading', async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.goto('./how-it-works/');
  const entry = (n: number) => page.locator('[data-toc-link]').nth(n);
  // As tall as the last three sections, so the last two stop short of the top, at one scroll position.
  const height = await entry(-3).evaluate((a) => {
    const heading = document.getElementById((a as HTMLElement).dataset.tocLink!)!;
    return document.documentElement.scrollHeight - heading.getBoundingClientRect().top - scrollY;
  });
  await page.setViewportSize({ width: 1280, height: Math.ceil(height) });
  const stops = new Set<number>();
  for (const n of [-2, -1, -2]) {
    await entry(n).click();
    await expect(entry(n), `entry ${n}`).toHaveAttribute('aria-current', 'location');
    await expect(page.locator('[data-toc-link][aria-current]')).toHaveCount(1);
    stops.add(await page.evaluate(() => scrollY));
  }
  expect(stops.size, 'the entries scroll to one place').toBe(1);
});

test('pantry FAQ: an indented answer stays inside the chat column', async ({ page }) => {
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  for (const width of [390, 1280]) {
    await page.setViewportSize({ width, height: 844 });
    await page.goto('./');
    const overhangs = await page.evaluate(() => {
      const column = document.querySelector('.pantry__chat')!.getBoundingClientRect().right;
      return [...document.querySelectorAll('.pantry__bubble')].map(
        (b) => b.getBoundingClientRect().right - column
      );
    });
    expect(overhangs.length, `${width}px: no bubble rendered`).toBeGreaterThan(0);
    expect(Math.max(...overhangs), `${width}px`).toBeLessThanOrEqual(0);
  }
});

test('pantry FAQ: every answer cites its source as a link', async ({ page }) => {
  await page.goto('./');
  const answers = await page.locator('.pantry__bubble--a').count();
  const cites = page.locator('.pantry__cite a');
  await expect(cites).toHaveCount(answers);
  for (const cite of await cites.all())
    await expect(cite).toHaveAttribute('href', /\/blob\/main\/[\w.-]+\.md#[\w-]+$/);
});

test('pantry FAQ: a cite focused before its turn pops shows at once', async ({ page }) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.evaluate(() =>
    document.querySelector('.pantry')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  await expect(page.locator('.pantry__scene')).toHaveClass(/\bin\b/);
  // The last cite's turn comes latest, seconds after the reveal.
  const cite = page.locator('.pantry__cite').last();
  await cite.locator('a').focus();
  await expect
    .poll(() => cite.evaluate((el) => getComputedStyle(el).opacity), { timeout: 1_000 })
    .toBe('1');
});

test('pantry FAQ: bubbles pop in sequence, join pix:paused, reduced-motion is static', async ({
  page,
  browser,
}) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./');
  await page.evaluate(() =>
    document.querySelector('.pantry')!.scrollIntoView({ block: 'center', behavior: 'instant' })
  );
  const first = page.locator('.pantry__bubble').first();
  await expect
    .poll(() => first.evaluate((el) => getComputedStyle(el).opacity), { timeout: 10_000 })
    .toBe('1');
  // pausing toggles .is-paused, which DROPS the pop animation so a bubble rests
  // at its base opacity:1 — never frozen at the backwards-fill opacity:0.
  await page.evaluate(() =>
    document.dispatchEvent(new CustomEvent('pix:paused', { detail: { paused: true } }))
  );
  await expect(page.locator('.pantry__scene')).toHaveClass(/\bis-paused\b/);
  await expect.poll(() => first.evaluate((el) => getComputedStyle(el).animationName)).toBe('none');
  await expect(first).toBeVisible();
  const ctx = await browser.newContext({ reducedMotion: 'reduce' });
  const m = await ctx.newPage();
  await m.goto('./');
  const mb = m.locator('.pantry__bubble').first();
  expect(await mb.evaluate((el) => getComputedStyle(el).animationName)).toBe('none');
  expect(await mb.evaluate((el) => getComputedStyle(el).opacity)).toBe('1');
  await ctx.close();
});

test("off the index, the install chip leaves for the install floor, whatever the page's own ids", async ({
  page,
}) => {
  await page.addInitScript(() => sessionStorage.setItem('pix-booted', '1'));
  await page.goto('./config/');
  // A heading that slugs to the floor's id must not catch the chip.
  await page.evaluate((id) => {
    const heading = document.createElement('h2');
    heading.id = id;
    document.querySelector('article')!.append(heading);
  }, floorById('install').id);
  await page.locator('#sl-install [data-sl-install-link]').click();
  await expect(page).toHaveURL(new RegExp(`/#${floorById('install').id}$`));
  expect(new URL(page.url()).pathname).toBe('/');
});
