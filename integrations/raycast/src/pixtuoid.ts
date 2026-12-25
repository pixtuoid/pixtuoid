import { getPreferenceValues } from "@raycast/api";
import { execFile } from "node:child_process";
import { homedir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
// `SourceStatus` and `OutcomeRow` are GENERATED from the Rust serde types
// (crates/pixtuoid/src/sources.rs) via committed JSON Schemas — regenerate them
// with `npm run gen:contract`.
import type { SourceStatus } from "./contract";
import type { OutcomeRow } from "./contract-outcome";
import { notesOf, rowsOf } from "./conforms";
import { LaunchFailedError, launchUntilReady } from "./launch";
import { adoptShellPath, isExecutable, onPath } from "./path";
// Pinned against the binary by `cli_packaging`'s `the_floating_launch_contract_holds`.
import floatingLaunch from "../contract/floating-launch.json";
import outcomeRowSchema from "../contract/outcome-row.schema.json";
import sourceStatusSchema from "../contract/source-status.schema.json";

const pExecFile = promisify(execFile);

/** A row of `pixtuoid sources --json`. */
export type { SourceStatus };

/** A row of `pixtuoid connect|disconnect <id> --json`: `outcome` ∈
 *  `"connected" | "disconnected" | "failed"`, with the human detail on failure in
 *  the optional `message`. (`"no_op"` comes only from `pixtuoid sources set`,
 *  which this extension never calls.) */
export type { OutcomeRow };

/** The UI distinguishes this (offer the preference / install docs) from a
 *  runtime error. */
export class BinaryNotFoundError extends Error {
  constructor() {
    super("pixtuoid executable not found");
    this.name = "BinaryNotFoundError";
  }
}

function expandTilde(p: string): string {
  if (p === "~") return homedir();
  if (p.startsWith("~/")) return join(homedir(), p.slice(2));
  return p;
}

let shellPathAdopted: Promise<void> | undefined;

/**
 * Resolve the pixtuoid binary, on the `PATH` this process then runs it with.
 * Only asking the shell for that `PATH` is memoized for the process's life: the
 * preference is re-read and the dirs are searched on every call, so setting the
 * one or installing into the other + Refresh takes effect immediately.
 */
export async function resolveBinary(): Promise<string> {
  await (shellPathAdopted ??= adoptShellPath(process.env.SHELL || "/bin/zsh"));
  const chosen = getPreferenceValues<Preferences>().binaryPath?.trim();
  const p = chosen ? expandTilde(chosen) : onPath("pixtuoid");
  if (p && isExecutable(p)) return p;
  throw new BinaryNotFoundError();
}

/** Run pixtuoid with `args` — no shell, so a source id can never be interpreted
 *  as a shell token. */
async function runPixtuoid(args: string[]): Promise<{ stdout: string; stderr: string }> {
  const bin = await resolveBinary();
  try {
    return await pExecFile(bin, args, { timeout: 20000 });
  } catch (e) {
    // `connect`/`disconnect --json` print their outcome rows to stdout AND exit
    // non-zero when any op failed, so promisified execFile rejects — with the
    // child's output attached to the error. Recover that JSON array; a genuine
    // failure (missing binary, panic, non-JSON output) still rethrows.
    const { stdout, stderr } = e as { stdout?: unknown; stderr?: unknown };
    if (typeof stdout === "string" && stdout.trim().startsWith("[")) {
      return { stdout, stderr: String(stderr ?? "") };
    }
    throw e;
  }
}

export async function getSources(): Promise<SourceStatus[]> {
  const { stdout } = await runPixtuoid(["sources", "--json"]);
  return rowsOf<SourceStatus>(stdout, sourceStatusSchema, "sources --json");
}

/** The change's row, and the notes the CLI printed beside it. */
export async function toggleSource(id: string, connected: boolean): Promise<{ row: OutcomeRow; notes: string[] }> {
  const cmd = connected ? "disconnect" : "connect";
  const { stdout, stderr } = await runPixtuoid([cmd, id, "--json"]);
  const row = rowsOf<OutcomeRow>(stdout, outcomeRowSchema, `${cmd} --json`)[0];
  // An empty array means the change was NOT applied — never a silent success.
  if (!row) {
    throw new Error(`pixtuoid ${cmd} ${id} returned no outcome`);
  }
  return { row, notes: notesOf(stderr, id) };
}

/** Open `pixtuoid floating`, settling once its window is up: a boot that fails
 *  (a config error, no GPU adapter) rejects with its reason instead of passing
 *  for an open window. */
export async function startFloating(): Promise<void> {
  await launchUntilReady(await resolveBinary(), floatingLaunch.args, floatingLaunch.error_prefix);
}

/** Whether `e` is an exit with the contract's `usage_exit`: a binary too old for
 *  the launch's args rejects them so. */
export function predatesFloatingLaunch(e: unknown): boolean {
  return e instanceof LaunchFailedError && e.code === floatingLaunch.usage_exit;
}
