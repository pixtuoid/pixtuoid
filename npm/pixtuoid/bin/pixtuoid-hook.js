#!/usr/bin/env node
"use strict";

// Launcher shim for `pixtuoid-hook` — the shim an agent CLI invokes on every
// hook event. INVARIANT #5 is sacred here: NEVER block the agent. So this shim
// ALWAYS exits 0, NEVER writes to stderr, and NEVER throws — on any failure it
// exits 0 silently (the visualizer just misses that event; the agent is never
// blocked). It forwards the JSON payload (stdin) to the native shim, whose send
// its `transport::WRITE_TIMEOUT` watchdog bounds.

try {
  const fs = require("fs");
  const os = require("os");
  const { become, binaryPath } = require("./resolve");
  const bin = binaryPath("pixtuoid-hook");
  if (!bin) {
    process.exit(0);
  }
  const args = process.argv.slice(2);
  // Points stderr at the null device before the shell starts: one whose working
  // directory is gone complains before its script runs (npm/launcher.test.mjs),
  // so the script can't silence it. On Unix the open takes fd 2, the lowest free
  // (https://pubs.opengroup.org/onlinepubs/9799919799/functions/V2_chap02.html#tag_16_06).
  fs.closeSync(2);
  fs.openSync(os.devNull, "w");
  // The native shim takes its nearest ancestor that isn't a shell for the agent
  // CLI, so a shell may wait for it here and a Node process may not. The shell
  // exits 0 even where the shim is damaged and gets killed.
  become("/bin/sh", ["-c", '"$0" "$@" || exit 0', bin, ...args]);
  require("child_process").spawnSync(bin, args, {
    stdio: "inherit",
    shell: false,
  });
  // Exit 0 UNCONDITIONALLY. The hook's exit code is not consumed by the
  // visualizer — only "never block the agent" matters — so invariant #5 holds
  // STRUCTURALLY here, not by depending on the native binary always exiting 0.
  process.exit(0);
} catch (_e) {
  process.exit(0);
}
