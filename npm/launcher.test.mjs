#!/usr/bin/env node
// The launcher shims when something is wrong: the platform, the binary or the
// working directory. generate.test.mjs runs them over the packages it generates.

import { test } from "node:test";
import assert from "node:assert/strict";
import { chmodSync, cpSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { join, dirname, isAbsolute } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const BIN = join(dirname(fileURLToPath(import.meta.url)), "pixtuoid", "bin");

const POSIX = process.platform !== "win32";
// The native shim's file name on this host.
const HOOK = POSIX ? "pixtuoid-hook" : "pixtuoid-hook.exe";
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
 * @param {string} shim
 * @param {Record<string, string>} [env]
 * @param {string[]} [via] a command that starts the launcher
 */
function run(dir, shim, env = {}, via = []) {
  const [file, ...args] = [...via, process.execPath, join(dir, "bin", `${shim}.js`)];
  return spawnSync(file, args, {
    input: "{}",
    env: { PATH: process.env.PATH, HOME: dir, ...env },
    encoding: "utf8",
  });
}

test("pixtuoid-hook exits 0 and prints nothing when no binary resolves", (t) => {
  for (const shipped of [{}, { [HOST_PACKAGE]: "1.2.3" }]) {
    const dir = launcher(t, shipped);
    for (const env of /** @type {Record<string, string>[]} */ ([{}, { PIXTUOID_BINARY: join(dir, "missing") }])) {
      const r = run(dir, "pixtuoid-hook", env);
      assert.equal(r.status, 0, JSON.stringify({ shipped, env }));
      assert.equal(r.stdout + r.stderr, "", JSON.stringify({ shipped, env }));
    }
  }
});

/**
 * The hook launcher over a native shim of `script` stays quiet and exits 0.
 * @param {import("node:test").TestContext} t
 * @param {string} script
 * @param {number} mode
 */
function hookStaysQuiet(t, script, mode) {
  const dir = launcher(t);
  const bin = join(dir, HOOK);
  writeFileSync(bin, script);
  chmodSync(bin, mode);
  // An exported `errexit` reaches the launcher's shell too, where that is bash
  // (SHELLOPTS in https://manpages.ubuntu.com/manpages/resolute/en/man1/bash.1.html).
  const r = run(dir, "pixtuoid-hook", { PIXTUOID_BINARY: dir, SHELLOPTS: "errexit" });
  assert.equal(r.status, 0);
  assert.equal(r.stdout + r.stderr, "");
}

test("pixtuoid-hook exits 0 and prints nothing when the native shim cannot start", (t) => {
  // Found by the override, but no program.
  hookStaysQuiet(t, "not a program", 0o644);
});

test(
  "pixtuoid-hook exits 0 and prints nothing when the native shim is killed",
  { skip: !POSIX && "the shim that kills itself is a shell script" },
  (t) => {
    hookStaysQuiet(t, "#!/bin/sh\nkill -9 $$\n", 0o755);
  },
);

test("a relative PIXTUOID_BINARY resolves to an absolute path", (t) => {
  const dir = launcher(t);
  writeFileSync(join(dir, HOOK), "");
  const resolve = join(dir, "bin", "resolve.js");
  for (const override of [".", "pixtuoid"]) {
    const r = spawnSync(
      process.execPath,
      ["-p", `require(${JSON.stringify(resolve)}).binaryPath("pixtuoid-hook")`],
      { cwd: dir, env: { ...process.env, PIXTUOID_BINARY: override }, encoding: "utf8" },
    );
    assert.equal(isAbsolute(r.stdout.trim()), true, `${override}: ${r.stdout}${r.stderr}`);
  }
});

test(
  "pixtuoid-hook prints nothing when its working directory is gone",
  { skip: !POSIX && "Windows keeps a directory in use" },
  (t) => {
    const dir = launcher(t);
    // Not a script: a shell of its own would complain about the directory too.
    symlinkSync("/usr/bin/true", join(dir, "pixtuoid-hook"));
    const gone = join(dir, "gone");
    mkdirSync(gone);
    const r = run(dir, "pixtuoid-hook", { PIXTUOID_BINARY: dir }, [
      "/bin/sh", "-c", 'cd "$0" && rmdir "$0" && exec "$@"', gone,
    ]);
    assert.equal(r.status, 0);
    assert.equal(r.stdout + r.stderr, "");
  },
);

test(
  "pixtuoid says why its binary cannot start, on a Node that aborts when an execve fails",
  { skip: !POSIX && "an exec bit is a unix permission" },
  (t) => {
    const dir = launcher(t);
    writeFileSync(join(dir, "pixtuoid"), "#!/bin/sh\n");
    chmodSync(join(dir, "pixtuoid"), 0o644);
    const oldNode = join(dir, "old-node.cjs");
    writeFileSync(oldNode, "process.execve = () => process.abort();\n");
    const r = run(dir, "pixtuoid", { PIXTUOID_BINARY: dir, NODE_OPTIONS: `--require ${oldNode}` });
    assert.equal(r.status, 1);
    assert.match(r.stderr, /EACCES/);
  },
);

test("pixtuoid sends a platform no package ships for to a source install", (t) => {
  const r = run(launcher(t), "pixtuoid");
  assert.equal(r.status, 1);
  assert.match(r.stderr, new RegExp(`no prebuilt binary for ${process.platform}-${process.arch}`));
  assert.match(r.stderr, /brew install pixtuoid/);
  assert.match(r.stderr, /cargo install pixtuoid pixtuoid-hook/);
  assert.doesNotMatch(r.stderr, /releases/, "no release carries a build for it");
});

test("pixtuoid tells an install that skipped its platform's package to keep optional dependencies", (t) => {
  const r = run(launcher(t, { [HOST_PACKAGE]: "1.2.3" }), "pixtuoid");
  assert.equal(r.status, 1);
  assert.ok(r.stderr.includes(HOST_PACKAGE), r.stderr);
  assert.match(r.stderr, /--include=optional/, "an `omit=optional` in npmrc would omit it again");
  assert.doesNotMatch(r.stderr, /no prebuilt binary/);
});
