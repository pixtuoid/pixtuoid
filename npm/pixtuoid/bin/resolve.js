"use strict";

// Finding the native binary for the launcher, and getting the launcher out of its
// way. npm installs exactly the ONE `@pixtuoid/cli-<platform>-<arch>`
// optionalDependency that matches the host, by each platform package's `os` and
// `cpu` (https://docs.npmjs.com/cli/v11/configuring-npm/package-json#os), and we
// `require.resolve` the native binary out of it. No postinstall, no download.

const fs = require("fs");
const path = require("path");

// npm matches `os`/`cpu` against `process.platform`/`process.arch`
// (https://docs.npmjs.com/cli/v11/configuring-npm/package-json#os), and
// generate.mjs names each package it publishes here, so this names the one
// npm installed.
/**
 * @param {string} platform
 * @param {string} arch
 */
function packageName(platform, arch) {
  return "@pixtuoid/cli-" + platform + "-" + arch;
}

/**
 * @param {string} bin
 * @param {string} [platform]
 */
function exeName(bin, platform = process.platform) {
  return bin + (platform === "win32" ? ".exe" : "");
}

/**
 * Null when no binary resolves.
 * @returns {string | null}
 */
function binaryPath() {
  // Dev / CI override: PIXTUOID_BINARY points at a directory holding the
  // binaries, or at the pixtuoid binary itself.
  const override = process.env.PIXTUOID_BINARY;
  if (override) {
    const isDir = fs.statSync(override, { throwIfNoEntry: false })?.isDirectory();
    // Absolute: a spawn looks a bare name up on PATH and could find this
    // launcher, which would run itself again.
    const p = path.resolve(isDir ? override : path.dirname(override), exeName("pixtuoid"));
    if (fs.existsSync(p)) return p;
  }

  try {
    return require.resolve(packageName(process.platform, process.arch) + "/" + exeName("pixtuoid"));
  } catch (_e) {
    return null;
  }
}

// generate.mjs stamps the launcher's optionalDependencies from TARGETS, so a
// platform they don't name has no prebuilt package, and one they name but
// that didn't resolve was left out by the install, which may omit optional
// dependencies (https://docs.npmjs.com/cli/v11/commands/npm-install#omit).
/**
 * @param {string} platform
 * @param {string} arch
 */
function isShipped(platform, arch) {
  const manifest = JSON.parse(fs.readFileSync(path.join(__dirname, "..", "package.json"), "utf8"));
  return Object.hasOwn(manifest.optionalDependencies ?? {}, packageName(platform, arch));
}

// Replaces this process with `file`, so no launcher stands between the native
// binary and whoever started it. Returns where it can't, and the caller spawns:
// Windows, a Node without `execve`, a `file` that isn't executable.
/**
 * @param {string} file
 * @param {string[]} args
 */
function become(file, args) {
  try {
    // Checked first, since an execve the system refuses aborts Node before 26.1
    // (https://nodejs.org/docs/v26.14.0/api/process.html#processexecvefile-args-env).
    fs.accessSync(file, fs.constants.X_OK);
    process.execve?.(file, [file, ...args]);
  } catch (_e) {
    // The caller's spawn reports what is wrong.
  }
}

module.exports = { become, binaryPath, exeName, isShipped, packageName };
