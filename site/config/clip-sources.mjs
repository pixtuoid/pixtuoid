/**
 * The encodes `gen-media.py` writes of each clip, as `<source>`s in the order a
 * browser tries them. AV1's `type` names its codec, so a browser without a
 * decoder for it takes the next one without fetching it
 * (https://html.spec.whatwg.org/multipage/media.html#concept-media-load-algorithm).
 * `clip-sources.demos.mjs` holds the string to the files.
 */
export const CLIP_SOURCES = [
  { ext: 'webm', type: 'video/webm; codecs="av01.0.08M.08"' },
  { ext: 'mp4', type: 'video/mp4' },
];

/** Every file a clip's `<video>` names: its sources and its poster. */
export const clipFiles = (clip) => [
  ...CLIP_SOURCES.map(({ ext }) => `${clip}.${ext}`),
  `${clip}-poster.png`,
];
