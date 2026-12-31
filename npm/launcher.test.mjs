#!/usr/bin/env node
// The launcher when something is wrong: the platform or the binary.
// generate.test.mjs runs it over the packages it generates.

import { test } from "node:test";
import assert from "node:assert/strict";
import { chmodSync, cpSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { join, dirname, isAbsolute } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const BIN = join(dirname(fileURLToPath(import.meta.url)), "pixtuoid", "bin");

const POSIX = process.platform !== "win32";
// The package npm installs on this host, named apart from resolve.js.
const HOST_PACKAGE = `@pixtuoid/cli-${process.platform}-${process.arch}`;

/**
 * The launcher alone in a scratch dir, its manifest stamped as generate.mjs
 * stamps it, with no platform package for `require.resolve` to find.
 * @param {import("node:test").TestContext} t
 * @param {Record<string, string>} [optionalDependencies]
 */
function launcher(t, optionalDependencies = {}) {
  const dir = mkdtempSync(join(tmpdir(), "pixtuoid-launcher-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  cpSync(BIN, join(dir, "bin"), { recursive: true });
  writeFileSync(join(dir, "package.json"), JSON.stringify({ name: "pixtuoid", optionalDependencies }));
  return dir;
}

/**
 * @param {string} dir
 * @param {Record<string, string>} [env]
 */
function run(dir, env = {}) {
  return spawnSync(process.execPath, [join(dir, "bin", "pixtuoid.js")], {
    env: { PATH: process.env.PATH, HOME: dir, ...env },
    encoding: "utf8",
  });
}

test("a relative PIXTUOID_BINARY resolves to an absolute path", (t) => {
  const dir = launcher(t);
  writeFileSync(join(dir, POSIX ? "pixtuoid" : "pixtuoid.exe"), "");
  const resolve = join(dir, "bin", "resolve.js");
  for (const override of [".", "pixtuoid"]) {
    const r = spawnSync(
      process.execPath,
      ["-p", `require(${JSON.stringify(resolve)}).binaryPath()`],
      { cwd: dir, env: { ...process.env, PIXTUOID_BINARY: override }, encoding: "utf8" },
    );
    assert.equal(isAbsolute(r.stdout.trim()), true, `${override}: ${r.stdout}${r.stderr}`);
  }
});

test(
  "pixtuoid says why its binary cannot start, on a Node that aborts when an execve fails",
  { skip: !POSIX && "an exec bit is a unix permission" },
  (t) => {
    const dir = launcher(t);
    writeFileSync(join(dir, "pixtuoid"), "#!/bin/sh\n");
    chmodSync(join(dir, "pixtuoid"), 0o644);
    const oldNode = join(dir, "old-node.cjs");
    writeFileSync(oldNode, "process.execve = () => process.abort();\n");
    const r = run(dir, { PIXTUOID_BINARY: dir, NODE_OPTIONS: `--require ${oldNode}` });
    assert.equal(r.status, 1);
    assert.match(r.stderr, /EACCES/);
  },
);

test("pixtuoid sends a platform no package ships for to a source install", (t) => {
  const r = run(launcher(t));
  assert.equal(r.status, 1);
  assert.match(r.stderr, new RegExp(`no prebuilt binary for ${process.platform}-${process.arch}`));
  assert.match(r.stderr, /brew install pixtuoid/);
  assert.match(r.stderr, /cargo install pixtuoid pixtuoid-hook/);
  assert.doesNotMatch(r.stderr, /releases/, "no release carries a build for it");
});

test("pixtuoid tells an install that skipped its platform's package to keep optional dependencies", (t) => {
  const r = run(launcher(t, { [HOST_PACKAGE]: "1.2.3" }));
  assert.equal(r.status, 1);
  assert.ok(r.stderr.includes(HOST_PACKAGE), r.stderr);
  assert.match(r.stderr, /--include=optional/, "an `omit=optional` in npmrc would omit it again");
  assert.doesNotMatch(r.stderr, /no prebuilt binary/);
});
