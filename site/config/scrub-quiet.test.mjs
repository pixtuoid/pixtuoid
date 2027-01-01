// The Showcase scrubber lands each jump on office-driver.js's quietInstant: the
// engine's strike-free tail of a lightning bucket. Its two constants are copies
// of pixtuoid-scene's, pinned here so an engine change can't let a scrub flash.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import process from 'node:process';
import { fileURLToPath } from 'node:url';
import { nextHour, quietInstant } from '../public/office-driver.js';

const read = (rel) => readFileSync(fileURLToPath(new URL(rel, import.meta.url)), 'utf8');
const SKY = read('../../crates/pixtuoid-scene/src/sky/mod.rs');
const DRIVER = read('../public/office-driver.js');
const engine = (name) => Number(SKY.match(new RegExp(`const ${name}: u64 = (\\d+);`))?.[1]);

for (const name of ['LIGHTNING_PERIOD_MS', 'STRIKE_GAP_MS']) {
  test(`office-driver.js's ${name} is the engine's`, () => {
    const js = DRIVER.match(new RegExp(`const ${name} = (\\d+);`));
    assert.ok(js, `office-driver.js declares ${name}`);
    assert.equal(Number(js[1]), engine(name));
  });
}

test('quietInstant lands in its own bucket\u2019s strike-free tail', () => {
  const [period, gap] = [engine('LIGHTNING_PERIOD_MS'), engine('STRIKE_GAP_MS')];
  for (const t of [0, 1, period - 1, period, 1_767_000_123_456, 1_767_000_014_999]) {
    const bucket = Math.floor(t / period) * period;
    const q = quietInstant(t);
    assert.ok(q >= bucket + period - gap && q < bucket + period, `${t} -> ${q}`);
  }
});

test('nextHour reads the hour asked for, strike-free, and never goes back', () => {
  // A day whose clocks skip its first hour (https://github.com/eggert/tz/blob/2026f/africa#L338), so the
  // 0:00 asked for is the next day's.
  process.env.TZ = 'Africa/Cairo';
  let reached = Date.parse('2026-04-24T01:00:00Z');
  for (const hour of [0, 18, 8.5, 24]) {
    const next = nextHour(hour, reached);
    const at = new Date(next);
    assert.equal(at.getHours() + at.getMinutes() / 60, hour % 24);
    assert.equal(next, quietInstant(next));
    assert.ok(next >= reached, `${hour}: ${next} < ${reached}`);
    assert.ok(next - reached < 25 * 3_600_000, `${hour}: a day was skipped`);
    reached = next;
  }
});

test('the Showcase clock is anchored through nextHour alone', () => {
  const showcase = read('../src/components/Showcase.astro');
  assert.deepEqual(showcase.match(/vBase = (?!new Date\().*/g), [
    'vBase = vDriver.nextHour(vHour, officeNow());',
  ]);
});
