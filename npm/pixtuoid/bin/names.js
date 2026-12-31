"use strict";

// The names generate.mjs publishes the platform packages and their binaries
// under, which the launcher looks up.

// npm matches `os`/`cpu` against `process.platform`/`process.arch`
// (https://docs.npmjs.com/cli/v11/configuring-npm/package-json#os), so this
// names the one package npm installed.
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

module.exports = { exeName, packageName };
