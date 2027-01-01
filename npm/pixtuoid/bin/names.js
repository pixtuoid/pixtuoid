"use strict";

// The names generate.mjs publishes the platform packages under, which the
// launcher looks up.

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

module.exports = { packageName };
