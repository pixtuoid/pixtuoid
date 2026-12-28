// Kept out of `pixtuoid.ts` for the reason `launch.ts` is.
import { execFile } from "node:child_process";
import { accessSync, constants, statSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";

const pExecFile = promisify(execFile);

/** Where an install can land that the shell's `PATH` lacks. */
const INSTALL_DIRS = [
  "/opt/homebrew/bin",
  "/usr/local/bin",
  join(homedir(), ".cargo", "bin"),
  join(homedir(), ".local", "bin"),
];

/** Raycast's own `PATH`, captured once: each lookup builds from it, so asking the shell again
 *  never repeats a dir. */
const INHERITED = process.env.PATH;

/** Tells `PATH`'s line from what the shell's rc files print. */
const MARK = "_PIXTUOID_PATH_";

/** The `PATH` that `shell` gives a terminal. Interactive as well as login, as VS Code asks
 *  (https://github.com/microsoft/vscode/blob/1.151.1/src/vs/platform/shell/node/shellEnv.ts#L150-L156):
 *  a version manager adds its dir in a file that only an interactive shell reads, as nvm does
 *  (https://github.com/nvm-sh/nvm/blob/v0.42.0/README.md?plain=1#L238) in `.zshrc`
 *  (https://zsh.sourceforge.io/Doc/Release/Files.html). */
async function shellPath(shell: string, deadlineMs: number): Promise<string | undefined> {
  // One command prints the mark and the value on a line of their own: an rc file can leave a
  // line unfinished, or print before every command. The mark stays out of the format: a trap
  // that prints the command with `echo -e` breaks the line at the format's `\n`, and a mark
  // there would start a line. The test "nothing an rc file prints hides the shell's PATH" has a
  // real bash leave a line unfinished and run such a trap.
  const tell = `/bin/sh -c 'printf "\\n%s%s\\n" ${MARK} "$PATH"'`;
  const asked = pExecFile(shell, ["-ilc", tell], {
    env: { ...process.env, PATH: INHERITED },
    timeout: deadlineMs,
    // An interactive bash ignores SIGTERM (https://www.gnu.org/software/bash/manual/html_node/Signals.html).
    killSignal: "SIGKILL",
  });
  // An rc file that asks a question reads this end instead of waiting.
  asked.child.stdin?.end();
  const { stdout } = await asked;
  return new RegExp(`^${MARK}(.+)$`, "m").exec(stdout)?.[1];
}

/** Give this process, and so each child it starts, the user's own `PATH`, on which pixtuoid
 *  looks each agent CLI up. Raycast, like any app not started from a shell, has nothing the rc
 *  files set (https://github.com/microsoft/vscode-docs/blob/98fd20ed40dfda56a143a4f10fa7f244e70ad07a/docs/supporting/faq.md?plain=1#L390).
 *  Returns whether `shell` gave that `PATH`. */
export async function adoptShellPath(shell: string, deadlineMs = 5_000): Promise<boolean> {
  const path = await shellPath(shell, deadlineMs).catch(() => undefined);
  process.env.PATH = [path ?? INHERITED, ...INSTALL_DIRS].filter(Boolean).join(":");
  return path !== undefined;
}

let adopted: Promise<boolean> | undefined;

/** What `find` finds once this process has the user's own `PATH`. The answer `shell` gave is
 *  kept for the process's life once `find` has succeeded with it. */
export async function findOnShellPath<T>(find: () => T | undefined, shell: string): Promise<T | undefined> {
  const told = await (adopted ??= adoptShellPath(shell));
  const found = find();
  // Before trying again, the user may mend an rc file, or install into a dir that one adds.
  if (!told || found === undefined) adopted = undefined;
  return found;
}

export function isExecutable(p: string): boolean {
  try {
    accessSync(p, constants.X_OK);
    return statSync(p).isFile();
  } catch {
    return false;
  }
}

/** The first program called `name` on this process's `PATH`. */
export function onPath(name: string): string | undefined {
  return (process.env.PATH ?? "")
    .split(":")
    .map((dir) => join(dir, name))
    .find(isExecutable);
}
