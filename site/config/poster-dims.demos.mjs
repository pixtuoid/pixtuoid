// ProofSplit's markup and showcase.json restate the OUTPUT size of gen-media's
// jobs so a box holds its aspect before its image lands. A re-render at another
// grid would leave one stale, and the section would jump when the image arrives.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import { clipPoster } from './clip-sources.mjs';

const component = readFileSync(
  new URL('../src/components/ProofSplit.astro', import.meta.url),
  'utf8'
);

function pngSize(name) {
  // IHDR: width and height are the two big-endian u32s at byte 16.
  const png = readFileSync(new URL(`../public/demos/${name}`, import.meta.url));
  return { width: png.readUInt32BE(16), height: png.readUInt32BE(20) };
}

test("each showcase channel declares its images' aspect", () => {
  const showcase = JSON.parse(
    readFileSync(new URL('../src/showcase.json', import.meta.url), 'utf8')
  );
  for (const { id, kind, status, asset, variants, w, h } of showcase) {
    if (status === 'soon' || kind === 'live') continue;
    const images = kind === 'clip' ? [clipPoster(asset)] : variants.map(({ src }) => src);
    for (const image of images) {
      const { width, height } = pngSize(image);
      assert.equal(w * height, h * width, `${id} is ${w}x${h}, ${image} ${width}x${height}`);
    }
  }
});

function declaredSize(variant) {
  const tag = new RegExp(`<video[^>]*proof__video--${variant}[^>]*>`).exec(component)?.[0] ?? '';
  return {
    width: Number(/\bwidth="(\d+)"/.exec(tag)?.[1]),
    height: Number(/\bheight="(\d+)"/.exec(tag)?.[1]),
  };
}

test("each proof video declares its own poster's pixel size", () => {
  assert.deepEqual(declaredSize('wide'), pngSize(clipPoster('proof')));
  assert.deepEqual(declaredSize('tall'), pngSize(clipPoster('proof-tall')));
});

test("the no-JS fallback image declares the wide poster's size too", () => {
  const img = /<noscript>[\s\S]*?<img[\s\S]*?\/>/.exec(component)?.[0] ?? '';
  assert.deepEqual(
    {
      width: Number(/width="(\d+)"/.exec(img)?.[1]),
      height: Number(/height="(\d+)"/.exec(img)?.[1]),
    },
    pngSize(clipPoster('proof'))
  );
});
