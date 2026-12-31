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
  statSync,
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

// The crates' and Rust's, which `just stage-notices` puts at `licenses`' top.
const COMPILED_NOTICES = ["crates.txt", "rust-std.html"];

/**
 * Each file under `dir` with its text.
 * @param {string} dir
 */
const filesIn = (dir) =>
  readdirSync(dir, { recursive: true, encoding: "utf8" })
    .filter((f) => statSync(join(dir, f)).isFile())
    .sort()
    .map((f) => [f, readFileSync(join(dir, f), "utf8")]);

const POSIX = process.platform !== "win32";

// A packaged binary's stand-in is a copy of Node, the one executable every host
// has, handed this script as its first argument: it records its parent's pid and
// name, its other arguments and its stdin where $RECORD names, and fails, which
// the hook shim must not pass on. Windows has no `ps`.
const FAKE_STATUS = 3;
const RECORDER = `
const parent = ${POSIX} ? require("child_process").execFileSync("ps", ["-o", "comm=", "-p", String(process.ppid)], { encoding: "utf8" }).trim() : "";
const stdin = require("fs").readFileSync(0, "utf8");
require("fs").writeFileSync(process.env.RECORD, JSON.stringify({ pid: process.ppid, parent, args: process.argv.slice(2), stdin }));
process.exit(${FAKE_STATUS});
`;

/**
 * @param {import("node:test").TestContext} t
 * @param {{ skip?: string, skipNotices?: string }} [omit]
 */
function scaffold(t, { skip, skipNotices } = {}) {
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
    if (tg.rust === skip) continue;
    const tdir = join(artifacts, tg.rust);
    mkdirSync(tdir, { recursive: true });
    const ext = tg.win ? ".exe" : "";
    writeFileSync(join(tdir, "pixtuoid" + ext), "");
    writeFileSync(join(tdir, "pixtuoid-hook" + ext), "");
    if (tg.rust === skipNotices) continue;
    writeFileSync(join(tdir, "LICENSE"), "");
    const licenses = join(tdir, "licenses");
    const fonts = spawnSync("bash", ["scripts/lib/stage-font-notices.sh", licenses], {
      cwd: join(dirname(SCRIPT), ".."),
      encoding: "utf8",
    });
    assert.equal(fonts.status, 0, fonts.stderr);
    for (const f of COMPILED_NOTICES) writeFileSync(join(licenses, f), `notice ${f}`);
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
  const crateToml = readFileSync(join(dirname(SCRIPT), "..", "crates/pixtuoid/Cargo.toml"), "utf8");
  assert.equal(
    launcher.license,
    tableField(crateToml, "package", "license"),
    "the launcher's license is the pixtuoid crate's",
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

  for (const tg of TARGETS) {
    const name = `@pixtuoid/cli-${tg.pkg}`;
    assert.equal(launcher.optionalDependencies[name], "1.2.3", `${name} pinned in launcher`);

    const pkgPath = join(npmDir, "@pixtuoid", `cli-${tg.pkg}`, "package.json");
    assert.ok(existsSync(pkgPath), `${name} package.json written`);
    const pkg = JSON.parse(readFileSync(pkgPath, "utf8"));
    assert.equal(pkg.version, "1.2.3");
    assert.equal(pkg.homepage, homepage);
    assert.deepEqual(pkg.repository, launcher.repository);
    assert.equal(pkg.license, launcher.license);
    assert.deepEqual(pkg.os, [tg.os]);
    assert.deepEqual(pkg.cpu, [tg.cpu]);

    const ext = tg.win ? ".exe" : "";
    assert.deepEqual(
      pkg.files.sort(),
      ["pixtuoid" + ext, "pixtuoid-hook" + ext, "LICENSE", "licenses"].sort(),
    );
    for (const f of pkg.files) {
      assert.ok(existsSync(join(npmDir, "@pixtuoid", `cli-${tg.pkg}`, f)), `${f} copied`);
    }
    assert.deepEqual(
      filesIn(join(npmDir, "@pixtuoid", `cli-${tg.pkg}`, "licenses")),
      filesIn(join(artifacts, tg.rust, "licenses")),
      `${name} carries its archive's licenses`,
    );
  }
  assert.ok(existsSync(join(npmDir, "pixtuoid", "LICENSE")), "launcher carries LICENSE");
  assert.deepEqual(
    filesIn(join(npmDir, "pixtuoid", "licenses")),
    filesIn(join(artifacts, TARGETS[0].rust, "licenses")).filter(
      ([f]) => !COMPILED_NOTICES.includes(f),
    ),
    "the launcher carries the fonts' licenses, and has no binary for a compiled notice",
  );
  assert.equal(
    readFileSync(join(npmDir, "pixtuoid", "README.md"), "utf8"),
    readFileSync(join(dirname(SCRIPT), "..", "README.md"), "utf8"),
    "the launcher's npm page is the repository's README",
  );
});

test("throws when a target's archive lacks the notices", (t) => {
  const { npmDir, artifacts } = scaffold(t, { skipNotices: "x86_64-pc-windows-msvc" });
  const r = run(npmDir, artifacts, "1.2.3");
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /missing LICENSE in .*x86_64-pc-windows-msvc/);
});

test("the launcher publishes the notices it is given", () => {
  const launcher = JSON.parse(
    readFileSync(join(dirname(SCRIPT), "pixtuoid", "package.json"), "utf8"),
  );
  assert.ok(launcher.files.includes("LICENSE") && launcher.files.includes("licenses/"));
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

test("throws when a target's prebuilt binary is missing", (t) => {
  const { npmDir, artifacts } = scaffold(t, { skip: "x86_64-apple-darwin" });
  const r = run(npmDir, artifacts, "1.2.3");
  assert.notEqual(r.status, 0);
  assert.match(r.stderr, /missing prebuilt binary for x86_64-apple-darwin/);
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

test("the launcher runs the binaries generate.mjs packages for a shipped target", (t) => {
  const shipped = TARGETS.find((tg) => tg.win === !POSIX);
  assert.ok(shipped, "the release ships no target of this host's kind");
  const { dir, npmDir, artifacts } = scaffold(t);
  for (const shim of ["pixtuoid", "pixtuoid-hook"]) {
    copyFileSync(process.execPath, join(artifacts, shipped.rust, shim + (shipped.win ? ".exe" : "")));
  }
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

  // With execve the hook launcher leaves a shell, which the native shim's
  // `cli_pid` looks past. Windows has no execve
  // (https://nodejs.org/docs/v26.14.0/api/process.html#processexecvefile-args-env).
  for (const [shim, execve, status, parent] of /** @type {const} */ ([
    ["pixtuoid", true, FAKE_STATUS, "whoever ran the launcher"],
    ["pixtuoid-hook", true, 0, "a shell"],
    ["pixtuoid", false, FAKE_STATUS, "the launcher"],
    ["pixtuoid-hook", false, 0, "the launcher"],
  ])) {
    writeFileSync(host, target + (execve ? "" : "process.execve = undefined;\n"));
    const record = join(dir, `${shim}.record`);
    const r = spawnSync(
      process.execPath,
      ["--require", host, join(modules, "pixtuoid", "bin", `${shim}.js`), recorder, "--source", "x"],
      {
        input: "payload",
        env: { PATH: process.env.PATH, HOME: dir, RECORD: record },
        encoding: "utf8",
      },
    );
    const which = `${shim} ${execve ? "with" : "without"} execve`;
    assert.equal(r.status, status, `${which}: signal ${r.signal}, error ${r.error}, stderr ${r.stderr}`);
    assert.equal(r.stderr, "", `${which} writes nothing of its own to stderr`);
    const { pid, parent: name, args, stdin } = JSON.parse(readFileSync(record, "utf8"));
    // A shell in the launcher's place has its pid; one it started doesn't.
    const found =
      pid === process.pid ? "whoever ran the launcher"
      : pid !== r.pid ? "a child of the launcher"
      : /sh$/.test(name) ? "a shell"
      : "the launcher";
    assert.equal(found, POSIX ? parent : "the launcher", `${which}: the binary's parent, ${name}`);
    assert.deepEqual({ args, stdin }, { args: ["--source", "x"], stdin: "payload" }, `${which} forwards argv and stdin`);
  }
});
