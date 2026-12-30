// A clip beyond the profile, tier, level or bit depth its `type` declares is
// still offered to a device that decodes no more than that, which then can't
// play it.
import assert from 'node:assert/strict';
import { Buffer } from 'node:buffer';
import { readFileSync, readdirSync } from 'node:fs';
import test from 'node:test';

import { CLIP_SOURCES } from './clip-sources.mjs';

const DEMOS = new URL('../public/demos/', import.meta.url);

/** Matroska's CodecPrivate id (https://www.rfc-editor.org/rfc/rfc9559#name-codecprivate-element). */
const CODEC_PRIVATE = Buffer.from([0x63, 0xa2]);

/**
 * What an AV1 webm's CodecPrivate says of its stream: it opens with the four
 * bytes of an `av1C` record
 * (https://github.com/ietf-wg-cellar/matroska-specification/blob/master/codec/av1.md#codecprivate-1).
 * The search starts at the CodecID, since the sizes and offsets before it can
 * hold the same two bytes. One length byte precedes the record, which is short.
 */
function av1Config(webm) {
  const codec = webm.indexOf('V_AV1');
  assert.notEqual(codec, -1, 'is AV1');
  const at = webm.indexOf(CODEC_PRIVATE, codec) + CODEC_PRIVATE.length + 1;
  const [profileLevel, tierDepth] = webm.subarray(at + 1, at + 3);
  return {
    profile: profileLevel >> 5,
    level: profileLevel & 0x1f,
    highTier: Boolean(tierDepth & 0x80),
    highDepth: Boolean(tierDepth & 0x40),
  };
}

test('each AV1 clip fits the codec string its source declares', () => {
  const { type } = CLIP_SOURCES.find(({ ext }) => ext === 'webm');
  const [, profile, level, tier, depth] = /av01\.(\d)\.(\d\d)([MH])\.(\d\d)/.exec(type);
  const clips = readdirSync(DEMOS).filter((name) => name.endsWith('.webm'));
  assert.ok(clips.length > 0);
  for (const name of clips) {
    const stream = av1Config(readFileSync(new URL(name, DEMOS)));
    assert.equal(stream.profile, Number(profile), `${name}: profile`);
    assert.ok(stream.level <= Number(level), `${name}: level ${stream.level} > ${level}`);
    assert.equal(stream.highTier, tier === 'H', `${name}: tier`);
    assert.equal(stream.highDepth, depth !== '08', `${name}: bit depth`);
  }
});
