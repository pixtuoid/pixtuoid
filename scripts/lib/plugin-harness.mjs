// Drives a plugin template the way its host loads it, against a real recorder
// executable baked in as its shim, and holds it to the contract the Rust side
// writes (`plugin-contract.json`): the Rust tests can only see a template as
// text, so this is where a plugin's behaviour is executed.

import assert from "node:assert/strict";
import childProcess from "node:child_process";
import { chmod, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { syncBuiltinESMExports } from "node:module";
import { tmpdir } from "node:os";
import { dirname, extname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import contract from "../../crates/pixtuoid/src/install/plugin-contract.json" with { type: "json" };

/** @import { TestContext } from "node:test" */

const INSTALL_DIR = join(dirname(dirname(dirname(fileURLToPath(import.meta.url)))), "crates", "pixtuoid", "src", "install");
const POLL_DEADLINE_MS = 10_000;
const POLL_TICK_MS = 25;

export const POSIX = process.platform !== "win32";

// Every child this process spawned that has yet to emit `close`, a
// ChildProcess's last event (https://nodejs.org/docs/v26.14.0/api/child_process.html#event-close).
/** @type {Set<import("node:child_process").ChildProcess>} */
const open = new Set();
/** @type {(import("node:child_process").SpawnOptions | undefined)[]} */
const spawnedWith = [];
const { spawn } = childProcess;
childProcess.spawn = /** @type {typeof spawn} */ (
  /** @param {unknown[]} args */
  (...args) => {
    /** @type {import("node:child_process").ChildProcess} */
    const child = Reflect.apply(spawn, childProcess, args);
    open.add(child);
    spawnedWith.push(/** @type {import("node:child_process").SpawnOptions | undefined} */ (args[2]));
    child.once("close", () => open.delete(child));
    return child;
  }
);
// A plugin's imported `spawn` reaches this wrapper once the builtin's live
// bindings are resynced (https://nodejs.org/docs/v26.14.0/api/module.html#modulesyncbuiltinesmexports).
syncBuiltinESMExports();

/**
 * @param {string} source
 * @returns {{ source: string, file: string, registers: string[], id?: string, name?: string, data_fields?: string[], turn_key?: string }}
 */
export function row(source) {
  const found = contract.plugins.find((p) => p.source === source);
  assert.ok(found, `plugin-contract.json has no ${source} row`);
  return found;
}

let bust = 0;

/**
 * `source`'s template rendered with a shim and imported fresh, so module state
 * never leaks between cases. The recorder appends each call's argv, stdin and
 * begin/end marks to files; `holdMs` keeps each call open so overlapping calls
 * interleave their marks; `"missing"` bakes a path that does not exist, which
 * `spawn` reports as an event, and `"throwing"` one through a file, on which it
 * throws.
 * @param {TestContext} t
 * @param {string} source
 * @param {{ shim?: "recorder" | "missing" | "throwing", holdMs?: number }} [options]
 */
export async function render(t, source, { shim = "recorder", holdMs = 0 } = {}) {
  const root = await mkdtemp(join(tmpdir(), `pixtuoid-${source}-plugin-`));
  // A shim still writing into `root` races the removal (ENOTEMPTY).
  t.after(async () => {
    try {
      await settled();
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
  const { file } = row(source);
  const template = await readFile(join(INSTALL_DIR, file), "utf8");
  assert.equal(template.split(contract.hook_placeholder).length, 2, "one hook placeholder, which the bake replaces");

  const outFile = join(root, "payloads.ndjson");
  const argvFile = join(root, "argv.txt");
  const traceFile = join(root, "trace.txt");
  const entry = join(root, `index${extname(file)}`);
  const hookPath = { recorder: join(root, "recorder-hook"), missing: join(root, "absent-hook"), throwing: join(entry, "hook") }[shim];
  if (shim === "recorder") {
    const hold = holdMs ? `sleep ${holdMs / 1000}\n` : "";
    await writeFile(
      hookPath,
      `#!/bin/sh\necho begin >> ${JSON.stringify(traceFile)}\n${hold}` +
        `printf '%s\\n' "$*" >> ${JSON.stringify(argvFile)}\n` +
        `cat >> ${JSON.stringify(outFile)}\necho >> ${JSON.stringify(outFile)}\n` +
        `echo end >> ${JSON.stringify(traceFile)}\n`,
    );
    await chmod(hookPath, 0o755);
  }
  await writeFile(entry, template.replace(contract.hook_placeholder, JSON.stringify(hookPath)));
  bust += 1;
  const module = await import(`${pathToFileURL(entry)}?v=${bust}`);
  return { argvFile, module, outFile, traceFile };
}

/** Resolves once no shim is left open, including any a queue spawns meanwhile. */
async function settled() {
  const deadline = Date.now() + POLL_DEADLINE_MS;
  // Checked only after a timer: a queue spawns each shim in microtasks, its
  // first after the handler returns, each next in its previous one's `close`.
  do {
    if (Date.now() > deadline) throw new Error(`timed out with ${open.size} shim(s) still open`);
    await new Promise((r) => setTimeout(r, POLL_TICK_MS));
  } while (open.size > 0);
}

/**
 * `file`'s non-empty lines once `settled`, so a count or set read from them
 * includes whatever extra a plugin sent.
 * @param {string} file
 */
export async function lines(file) {
  await settled();
  const text = await readFile(file, "utf8").catch(() => "");
  return text.split("\n").filter((l) => l.trim().length > 0);
}

/**
 * Every payload the shim received.
 * @param {string} outFile
 * @returns {Promise<any[]>} JSON, as the shim received it
 */
export async function recorded(outFile) {
  return (await lines(outFile)).map((l) => JSON.parse(l));
}

/**
 * The shim contract every plugin keeps: each call says which source it speaks
 * for and opens no console window, and each payload carries its host's pid.
 * @param {string} source
 * @param {string} argvFile
 * @param {Record<string, unknown>[]} payloads
 */
export async function assertShimContract(source, argvFile, payloads) {
  assert.deepEqual(await lines(argvFile), Array(payloads.length).fill(`${contract.source_flag} ${source}`));
  // Otherwise each shim opens a console window on Windows when its host has none to inherit
  // (https://learn.microsoft.com/en-us/windows/console/creation-of-a-console).
  for (const options of spawnedWith) assert.equal(options?.windowsHide, true, "a shim was spawned without `windowsHide`");
  for (const p of payloads) assert.equal(p[contract.pid_key], process.pid, `${JSON.stringify(p)} lacks the host pid`);
}

/**
 * What a plugin registered with its host is the contract's set exactly.
 * @param {string} source
 * @param {Iterable<string>} registered
 */
export function assertRegisters(source, registered) {
  assert.deepEqual([...registered].sort(), [...row(source).registers].sort());
}
