#!/usr/bin/env node
"use strict";

// Launcher for `pixtuoid`: execs the native binary in the one platform package,
// an optionalDependency, that npm installed for the host. No postinstall, no
// download.

const { spawnSync } = require("child_process");
const fs = require("fs");
const path = require("path");
const { packageName } = require("./names");

/**
 * @param {string} why
 * @returns {never}
 */
function fail(why) {
  process.stderr.write("pixtuoid: " + why + "\n");
  process.exit(1);
}

function nativeBinary() {
  const { platform, arch } = process;
  const name = packageName(platform, arch);
  try {
    return require.resolve(name + "/pixtuoid" + (platform === "win32" ? ".exe" : ""));
  } catch (_e) {
    // generate.mjs stamps the launcher's optionalDependencies from TARGETS, so a
    // platform they don't name has no prebuilt package, and one they name but
    // that didn't resolve was left out by the install, which may omit optional
    // dependencies (https://docs.npmjs.com/cli/v11/commands/npm-install#omit).
    const manifest = JSON.parse(fs.readFileSync(path.join(__dirname, "..", "package.json"), "utf8"));
    return fail(
      Object.hasOwn(manifest.optionalDependencies ?? {}, name)
        ? `npm left out the optional dependency ${name}; reinstall with optional ` +
            "dependencies included: `npm install -g pixtuoid --include=optional`"
        : `no prebuilt binary for ${platform}-${arch}; install from source: ` +
            "`brew install pixtuoid` or `cargo install pixtuoid pixtuoid-hook`"
    );
  }
}

const bin = nativeBinary();
const args = process.argv.slice(2);
// Replaces this process, so no launcher stands between the native binary and
// whoever started it. The spawn below is for where it can't: Windows, a Node
// without `execve`, a binary that isn't executable.
try {
  // Checked first, since an execve the system refuses aborts Node before 26.1
  // (https://nodejs.org/docs/v26.14.0/api/process.html#processexecvefile-args-env).
  fs.accessSync(bin, fs.constants.X_OK);
  process.execve?.(bin, [bin, ...args]);
} catch (_e) {
  // The spawn reports what is wrong.
}
const result = spawnSync(bin, args, { stdio: "inherit", shell: false });
if (result.error) {
  fail(result.error.message);
}
process.exit(result.status == null ? 1 : result.status);
