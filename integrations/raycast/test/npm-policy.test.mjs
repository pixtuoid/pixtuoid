import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

import { tableField } from "../../../site/config/workspace-package.mjs";

const root = new URL("../", import.meta.url);
const manifest = JSON.parse(readFileSync(new URL("package.json", root), "utf8"));
const npmrc = new Set(readFileSync(new URL(".npmrc", root), "utf8").split(/\r?\n/).filter(Boolean));

test("install scripts fail closed", () => {
  assert.ok(npmrc.has("strict-allow-scripts=true"));
});

test("install-script permissions stay at least privilege", () => {
  assert.deepEqual(manifest.allowScripts, { "esbuild@0.28.2": true });
});

test("neither CI's Node nor its types run ahead of Raycast's Node", () => {
  const { packages } = JSON.parse(readFileSync(new URL("package-lock.json", root), "utf8"));
  // Raycast moves these types with the Node it runs an extension on
  // (https://developers.raycast.com/misc/changelog).
  const raycast = parseInt(packages["node_modules/@raycast/api"].peerDependencies["@types/node"]);
  const mise = readFileSync(new URL("../../mise.toml", root), "utf8");
  // Not equal: an `@raycast/api` bump that moves Raycast's Node lands before CI's does.
  assert.ok(parseInt(tableField(mise, "tools", "node")) <= raycast, "mise.toml's node");
  assert.ok(parseInt(packages["node_modules/@types/node"].version) <= raycast, "@types/node");
});
