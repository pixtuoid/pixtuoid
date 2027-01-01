#!/usr/bin/env node
// Tests for generate.mjs — the per-platform package generator — and the
// launcher that runs what it packages.

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  mkdtempSync,
  mkdirSync,
  writeFileSync,
  readFileSync,
  existsSync,
  rmSync,
  copyFileSync,
  cpSync,
  renameSync,
  readdirSync,
} from "node:fs";
import { join, dirname } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";
import { tableField, workspacePackageField } from "../site/config/workspace-package.mjs";

const SCRIPT = join(dirname(fileURLToPath(import.meta.url)), "generate.mjs");

// The same matrix generate.mjs ships, transcribed independently so the test fails
// loudly if the production table is edited without updating the contract.
const TARGETS = [
  { rust: "aarch64-apple-darwin", pkg: "darwin-arm64", os: "darwin", cpu: "arm64", win: false },
  { rust: "x86_64-apple-darwin", pkg: "darwin-x64", os: "darwin", cpu: "x64", win: false },
  { rust: "x86_64-pc-windows-msvc", pkg: "win32-x64", os: "win32", cpu: "x64", win: true },
  { rust: "aarch64-pc-windows-msvc", pkg: "win32-arm64", os: "win32", cpu: "arm64", win: true },
];

const POSIX = process.platform !== "win32";

// The packaged binary's stand-in is a copy of Node, the one executable every host
// has, handed this script as its first argument: it records its parent's pid, its
// other arguments and its stdin where $RECORD names, and exits with a status that
// the launcher must pass on.
const FAKE_STATUS = 3;
const RECORDER = `
const stdin = require("fs").readFileSync(0, "utf8");
require("fs").writeFileSync(process.env.RECORD, JSON.stringify({ parent: process.ppid, args: process.argv.slice(2), stdin }));
process.exit(${FAKE_STATUS});
`;

/** @param {import("node:test").TestContext} t */
function scaffold(t) {
  const dir = mkdtempSync(join(tmpdir(), "pixtuoid-gen-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));

  const npmDir = join(dir, "npm");
  mkdirSync(join(npmDir, "pixtuoid"), { recursive: true });
  writeFileSync(
    join(npmDir, "pixtuoid", "package.json"),
    JSON.stringify(
      {
        name: "pixtuoid",
        version: "0.0.0",
        // A target since dropped: the generator owns the whole list.
        optionalDependencies: { "@pixtuoid/cli-retired": "0.0.0" },
      },
      null,
      2,
    ),
  );

  const artifacts = join(dir, "artifacts");
  for (const tg of TARGETS) {
    const tdir = join(artifacts, tg.rust);
    mkdirSync(tdir, { recursive: true });
    const ext = tg.win ? ".exe" : "";
    writeFileSync(join(tdir, "pixtuoid" + ext), "");
    writeFileSync(join(tdir, "pixtuoid-hook" + ext), "");
    writeFileSync(join(tdir, "A-NOTICE"), "");
    mkdirSync(join(tdir, "notices", "fonts"), { recursive: true });
    writeFileSync(join(tdir, "notices", "fonts", "OFL.txt"), "");
  }
  return { dir, npmDir, artifacts };
}

/**
 * @param {string} npmDir
 * @param {string} artifacts
 * @param {string} version
 * @param {...string} extra
 */
function run(npmDir, artifacts, version, ...extra) {
  return spawnSync(
    process.execPath,
    [SCRIPT, "--version", version, "--artifacts", artifacts, "--npm-dir", npmDir, ...extra],
    { encoding: "utf8" },
  );
}

test("refuses a flag it does not know rather than ignore it", (t) => {
  const { npmDir, artifacts } = scaffold(t);
  const r = run(npmDir, artifacts, "1.2.3", "--bogus");
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /--bogus/);
});

test("stamps launcher + every platform package", (t) => {
  const { npmDir, artifacts } = scaffold(t);
  const r = run(npmDir, artifacts, "1.2.3");
  assert.equal(r.status, 0, r.stderr);

  const launcher = JSON.parse(readFileSync(join(npmDir, "pixtuoid", "package.json"), "utf8"));
  assert.equal(launcher.version, "1.2.3", "launcher version stamped");
  const cargoToml = readFileSync(join(dirname(SCRIPT), "..", "Cargo.toml"), "utf8");
  assert.equal(
    launcher.description,
    workspacePackageField(cargoToml, "description"),
    "the launcher's description is the workspace's tagline",
  );
  const homepage = workspacePackageField(cargoToml, "homepage");
  assert.equal(launcher.homepage, homepage, "the launcher's homepage is the workspace's");
  const repository = workspacePackageField(cargoToml, "repository");
  assert.deepEqual(
    launcher.repository,
    { type: "git", url: `git+${repository}.git` },
    "the launcher's repository is the workspace's",
  );
  assert.equal(
    launcher.license,
    workspacePackageField(cargoToml, "license"),
    "the launcher's license is the workspace's",
  );
  assert.deepEqual(
    Object.keys(launcher.optionalDependencies).sort(),
    TARGETS.map((tg) => `@pixtuoid/cli-${tg.pkg}`).sort(),
    "the launcher depends on exactly the packages generated",
  );
  for (const key of /** @type {const} */ (["os", "cpu"])) {
    assert.deepEqual(
      [...(launcher[key] ?? [])].sort(),
      [...new Set(TARGETS.map((tg) => tg[key]))].sort(),
      `the launcher's ${key} is the targets' own`,
    );
  }

  const crateToml = readFileSync(join(dirname(SCRIPT), "..", "crates/pixtuoid/Cargo.toml"), "utf8");
  const binaryLicense = tableField(crateToml, "package", "license");
  for (const tg of TARGETS) {
    const name = `@pixtuoid/cli-${tg.pkg}`;
    assert.equal(launcher.optionalDependencies[name], "1.2.3", `${name} pinned in launcher`);

    const pkgPath = join(npmDir, "@pixtuoid", `cli-${tg.pkg}`, "package.json");
    assert.ok(existsSync(pkgPath), `${name} package.json written`);
    const pkg = JSON.parse(readFileSync(pkgPath, "utf8"));
    assert.equal(pkg.version, "1.2.3");
    assert.equal(pkg.homepage, homepage);
    assert.deepEqual(pkg.repository, launcher.repository);
    assert.equal(pkg.license, binaryLicense, `${name}'s license is the pixtuoid crate's`);
    assert.deepEqual(pkg.os, [tg.os]);
    assert.deepEqual(pkg.cpu, [tg.cpu]);

    const archive = readdirSync(join(artifacts, tg.rust), { recursive: true }).sort();
    assert.deepEqual(
      readdirSync(dirname(pkgPath), { recursive: true }).sort(),
      [...archive, "package.json"].sort(),
      `${name} holds its archive whole`,
    );
  }
  assert.deepEqual(
    readdirSync(join(npmDir, "pixtuoid")).sort(),
    ["LICENSE", "README.md", "package.json"],
    "the launcher carries LICENSE and README.md, and no licenses/: it ships no binary",
  );
  assert.equal(
    readFileSync(join(npmDir, "pixtuoid", "README.md"), "utf8"),
    readFileSync(join(dirname(SCRIPT), "..", "README.md"), "utf8"),
    "the launcher's npm page is the repository's README",
  );
});

test("accepts a prerelease semver", (t) => {
  const { npmDir, artifacts } = scaffold(t);
  assert.equal(run(npmDir, artifacts, "0.6.0-rc.1").status, 0);
});

test("rejects a non-semver version without writing", (t) => {
  const { npmDir, artifacts } = scaffold(t);
  const r = run(npmDir, artifacts, "1.2");
  assert.equal(r.status, 1);
  assert.match(r.stderr, /non-semver/);
  const launcher = JSON.parse(readFileSync(join(npmDir, "pixtuoid", "package.json"), "utf8"));
  assert.equal(launcher.version, "0.0.0");
});

test("release.yml build matrix targets == npm TARGETS (npm ships every built platform)", () => {
  const releaseYml = readFileSync(
    join(dirname(SCRIPT), "..", ".github", "workflows", "release.yml"),
    "utf8",
  );
  const matrixTargets = [...releaseYml.matchAll(/^\s+- target:\s*(\S+)/gm)].map((m) => m[1]);
  assert.deepEqual(
    [...matrixTargets].sort(),
    TARGETS.map((t) => t.rust).sort(),
    "release.yml build matrix targets must match npm TARGETS — a new build target the " +
      "generator doesn't know ships NOWHERE on npm (silent). Update both.",
  );
});

test("the launcher runs the binary generate.mjs packages for a shipped target", (t) => {
  const shipped = TARGETS.find((tg) => tg.win === !POSIX);
  assert.ok(shipped, "the release ships no target of this host's kind");
  const { dir, npmDir, artifacts } = scaffold(t);
  copyFileSync(process.execPath, join(artifacts, shipped.rust, shipped.win ? "pixtuoid.exe" : "pixtuoid"));
  assert.equal(run(npmDir, artifacts, "1.2.3").status, 0);
  // What `npm i -g pixtuoid` leaves on that target's host: the launcher
  // beside the one package whose os/cpu match.
  const modules = join(dir, "node_modules");
  const pkg = join("@pixtuoid", `cli-${shipped.pkg}`);
  cpSync(join(dirname(SCRIPT), "pixtuoid", "bin"), join(modules, "pixtuoid", "bin"), { recursive: true });
  mkdirSync(join(modules, "@pixtuoid"));
  renameSync(join(npmDir, pkg), join(modules, pkg));
  const recorder = join(dir, "recorder.cjs");
  writeFileSync(recorder, RECORDER);
  // The launcher runs as on that host, whichever this one is: a `--require`
  // preload (https://nodejs.org/docs/v26.14.0/api/cli.html#-require-module) sets the
  // platform and arch it names its package by, and hides `process.execve` as
  // a Node without it does.
  const host = join(dir, "host.cjs");
  const target =
    `Object.defineProperty(process, "platform", { value: ${JSON.stringify(shipped.os)} });\n` +
    `Object.defineProperty(process, "arch", { value: ${JSON.stringify(shipped.cpu)} });\n`;

  for (const execve of [true, false]) {
    writeFileSync(host, target + (execve ? "" : "process.execve = undefined;\n"));
    const record = join(dir, "record");
    const r = spawnSync(
      process.execPath,
      ["--require", host, join(modules, "pixtuoid", "bin", "pixtuoid.js"), recorder, "--source", "x"],
      {
        input: "payload",
        env: { PATH: process.env.PATH, HOME: dir, RECORD: record },
        encoding: "utf8",
      },
    );
    const which = execve ? "with execve" : "without execve";
    assert.equal(r.status, FAKE_STATUS, `${which}: signal ${r.signal}, error ${r.error}, stderr ${r.stderr}`);
    assert.equal(r.stderr, "", `${which}: the launcher writes nothing of its own to stderr`);
    const { parent, args, stdin } = JSON.parse(readFileSync(record, "utf8"));
    // Windows has no execve
    // (https://nodejs.org/docs/v26.14.0/api/process.html#processexecvefile-args-env).
    assert.equal(parent, execve && POSIX ? process.pid : r.pid, `${which}: the binary's parent`);
    assert.deepEqual({ args, stdin }, { args: ["--source", "x"], stdin: "payload" }, `${which}: argv and stdin`);
  }
});
