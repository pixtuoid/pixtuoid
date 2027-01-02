// What office-host.js puts on a canvas, over a stand-in for the office wasm. With no `window` here, the module serves
// `self`, as it does in its worker.
import { test } from 'node:test';
import assert from 'node:assert/strict';

// The stand-in's `step` writes every frame but the one at HELD, and `frame_len` is one pixel's 4 bytes; any other
// method answers 1.
const HELD = 0;
const WRITTEN = 1;
const WASM = `data:text/javascript,${encodeURIComponent(`
  export default async () => ({ memory: { buffer: new ArrayBuffer(8) } });
  export function Office() {
    const office = { step: (now) => now !== ${HELD}, frame_len: () => 4 };
    return new Proxy(office, { get: (o, method) => o[method] ?? (() => 1) });
  }
`)}`;

globalThis.ImageData = class {
  constructor(w, h) {
    this.data = new Uint8ClampedArray(w * h * 4);
  }
};
globalThis.self = {};
await import('../public/office-host.js');

const ask = (op, args) =>
  new Promise((resolve, reject) => {
    self.postMessage = ({ value, error }) => (error ? reject(new Error(error)) : resolve(value));
    self.onmessage({ data: { op, ...args } });
  });

test('a frame the flash hold keeps back is never the first on a canvas', async () => {
  let painted = 0;
  const canvas = { getContext: () => ({ putImageData: () => painted++ }) };
  await ask('init', { wasmJsUrl: WASM });
  await ask('open', { id: 1, seed: 1, canvas });
  const paintedAfter = async (now, draw) => {
    await ask('frame', { id: 1, now, w: 1, h: 1, draw });
    return painted;
  };
  await paintedAfter(WRITTEN, null); // a step that draws nothing
  assert.equal(await paintedAfter(HELD, 1), 0, 'the picture of that step');
  await paintedAfter(WRITTEN, 1); // puts the first picture up
  assert.equal(await paintedAfter(HELD, 0.5), 2, 'the boot roll moves on under a held frame');
});
