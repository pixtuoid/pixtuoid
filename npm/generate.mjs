#!/usr/bin/env node
// Generate the per-platform `@pixtuoid/cli-*` npm packages + stamp the launcher.
//
// Usage: node npm/generate.mjs --version X.Y.Z --artifacts <dir> [--npm-dir <dir>]
// Writes into the npm/ tree in place; --npm-dir points it at a temp copy so the
// test doesn't mutate the tracked launcher.

import {
  existsSync,
  mkdirSync,
  copyFileSync,
  cpSync,
  chmodSync,
  readFileSync,
  writeFileSync,
  rmSync,
  statSync,
} from "node:fs";
import { basename, dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
// The launcher's own naming, so each package lands where it looks.
import { exeName, packageName } from "./pixtuoid/bin/resolve.js";
import { tableField, workspacePackageField } from "../site/config/workspace-package.mjs";

const BINS = ["pixtuoid", "pixtuoid-hook"];
// What the release archive carries beside the binaries (`just stage-notices`):
// the licenses, which travel with each copy.
const NOTICES = ["LICENSE", "licenses"];
// Those in `licenses` for what is compiled into a binary.
const COMPILED_NOTICES = ["crates.txt", "rust-std.html"];

// Must stay equal to release.yml's build matrix; npm/generate.test.mjs pins that,
// so a missing target fails `just npm-check` instead of silently shipping nowhere.
const TARGETS = [
  { rust: "aarch64-apple-darwin", os: "darwin", cpu: "arm64" },
  { rust: "x86_64-apple-darwin", os: "darwin", cpu: "x64" },
  { rust: "x86_64-pc-windows-msvc", os: "win32", cpu: "x64" },
  { rust: "aarch64-pc-windows-msvc", os: "win32", cpu: "arm64" },
];

const {
  values: { version, artifacts, "npm-dir": NPM_DIR },
} = parseArgs({
  options: {
    version: { type: "string" },
    artifacts: { type: "string" },
    "npm-dir": { type: "string", default: dirname(fileURLToPath(import.meta.url)) },
  },
});
if (!version || !artifacts) {
  console.error("usage: node npm/generate.mjs --version X.Y.Z --artifacts <dir>");
  process.exit(1);
}
if (!/^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$/.test(version)) {
  console.error(`refusing to stamp a non-semver version: ${version}`);
  process.exit(1);
}

// Copy `NOTICES` from a target's extracted archive into `pkgDir`.
/**
 * @param {string} from
 * @param {string} pkgDir
 * @param {string[]} [but] the names of those left out
 */
function copyNotices(from, pkgDir, but = []) {
  for (const notice of NOTICES) {
    const src = join(from, notice);
    if (!existsSync(src)) throw new Error(`missing ${notice} in ${from}`);
    cpSync(src, join(pkgDir, notice), {
      recursive: true,
      filter: (file) => !but.includes(basename(file)),
    });
  }
}

const launcherPath = join(NPM_DIR, "pixtuoid", "package.json");
const launcher = JSON.parse(readFileSync(launcherPath, "utf8"));
launcher.optionalDependencies = {};
// npm refuses to install or update a package whose `os`/`cpu` leave the host
// out (EBADPLATFORM: npm-install-checks v9.0.0 `lib/index.js:25-57`, applied to
// every required node by npm v12.2.2's arborist `build-ideal-tree.js:212-228`),
// so a host no target ships keeps its working install.
launcher.os = [...new Set(TARGETS.map((t) => t.os))];
launcher.cpu = [...new Set(TARGETS.map((t) => t.cpu))];
const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const cargoToml = readFileSync(join(ROOT, "Cargo.toml"), "utf8");
launcher.description = workspacePackageField(cargoToml, "description");
launcher.homepage = workspacePackageField(cargoToml, "homepage");
const repository = workspacePackageField(cargoToml, "repository");
launcher.repository = { type: "git", url: `git+${repository}.git` };
launcher.bugs = { url: `${repository}/issues` };
const crateToml = readFileSync(join(ROOT, "crates", "pixtuoid", "Cargo.toml"), "utf8");
launcher.license = tableField(crateToml, "package", "license");

for (const t of TARGETS) {
  const pkgName = packageName(t.os, t.cpu);
  const pkgDir = join(NPM_DIR, ...pkgName.split("/"));
  rmSync(pkgDir, { recursive: true, force: true });
  mkdirSync(pkgDir, { recursive: true });

  const files = [];
  for (const bin of BINS) {
    const exe = exeName(bin, t.os);
    const src = join(artifacts, t.rust, exe);
    if (!existsSync(src) || !statSync(src).isFile()) {
      throw new Error(`missing prebuilt binary for ${t.rust}: ${src}`);
    }
    const dst = join(pkgDir, exe);
    copyFileSync(src, dst);
    // the upload/download-artifact round-trip strips the exec bit — restore it.
    if (t.os !== "win32") chmodSync(dst, 0o755);
    files.push(exe);
  }
  copyNotices(join(artifacts, t.rust), pkgDir);
  files.push(...NOTICES);

  const pkg = {
    name: pkgName,
    version,
    description: `pixtuoid prebuilt binaries for ${t.os}-${t.cpu}`,
    license: launcher.license,
    repository: launcher.repository,
    homepage: launcher.homepage,
    os: [t.os],
    cpu: [t.cpu],
    files,
  };
  writeFileSync(join(pkgDir, "package.json"), JSON.stringify(pkg, null, 2) + "\n");
  launcher.optionalDependencies[pkgName] = version;
  console.log(`generated ${pkgName}@${version} (${files.join(", ")})`);
}

// The launcher ships no binary, so no crate's notice and not Rust's, but its
// license field names the fonts too.
copyNotices(join(artifacts, TARGETS[0].rust), dirname(launcherPath), COMPILED_NOTICES);
// npm shows a package's own README on its page
// (https://docs.npmjs.com/about-package-readme-files).
copyFileSync(join(ROOT, "README.md"), join(dirname(launcherPath), "README.md"));
launcher.version = version;
writeFileSync(launcherPath, JSON.stringify(launcher, null, 2) + "\n");
console.log(`stamped launcher pixtuoid@${version} (${TARGETS.length} optionalDependencies)`);
