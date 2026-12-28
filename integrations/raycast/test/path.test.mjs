import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, test } from "node:test";
import { adoptShellPath, findOnShellPath, onPath } from "../src/path.ts";

const { PATH: RAYCASTS, HOME } = process.env;
afterEach(() => Object.assign(process.env, { PATH: RAYCASTS, HOME }));

const scratch = () => mkdtempSync(join(tmpdir(), "path-"));

function executable(path, body) {
  writeFileSync(path, `#!/bin/sh\n${body}\n`);
  chmodSync(path, 0o755);
  return path;
}

/** A stand-in for the user's shell, whose rc files run `rc` before its command. */
const shellWith = (rc) =>
  executable(join(scratch(), "shell"), `[ "$1" = -ilc ] || exit 2\n${rc}\n/bin/sh -c "$2"\necho bye`);

test("a child finds what only the user's shell has on its PATH", async () => {
  const dir = scratch();
  executable(join(dir, "some-cli"), "echo found");
  await adoptShellPath(shellWith(`echo hello\nexport PATH='${dir}':"$PATH"`));
  assert.equal(execFileSync("some-cli", { encoding: "utf8" }), "found\n");
  assert.equal(onPath("some-cli"), join(dir, "some-cli"));
});

// iTerm2's zsh integration leaves a line unfinished
// (https://github.com/gnachman/iTerm2-shell-integration/blob/4f464bce7ebcdec8c97a680c24b499c7cc186c6b/shell_integration/zsh#L668),
// and a trap that sets the terminal's title prints before each command.
test("nothing an rc file prints hides the shell's PATH", async () => {
  const [home, dir] = [scratch(), scratch()];
  const rc = `export PATH='${dir}':"$PATH"\ntrap 'echo -ne "\\033]0;$BASH_COMMAND\\007"' DEBUG\nprintf title\n`;
  writeFileSync(join(home, ".bash_profile"), rc);
  process.env.HOME = home;
  await adoptShellPath("/bin/bash");
  assert.ok(process.env.PATH.startsWith(`${dir}:`), process.env.PATH);
});

test("a shell that gives no PATH leaves the one there was", async () => {
  await adoptShellPath(shellWith("exit 1"));
  assert.ok(process.env.PATH.startsWith(`${RAYCASTS}:`), process.env.PATH);
});

test("a shell stuck in its rc files is killed at the deadline", { timeout: 15_000 }, async () => {
  // An interactive bash ignores SIGTERM too, as `shellPath` cites.
  await adoptShellPath(shellWith("trap '' TERM\nwhile :; do sleep 0.1; done"), 500);
  assert.ok(process.env.PATH.startsWith(`${RAYCASTS}:`), process.env.PATH);
});

test("a shell whose rc files ask a question gets no answer, not a wait", { timeout: 4_000 }, async () => {
  const dir = scratch();
  await adoptShellPath(shellWith(`read answer\nexport PATH='${dir}':"$PATH"`));
  assert.ok(process.env.PATH.startsWith(`${dir}:`), process.env.PATH);
});

test("a dir or a plain file of the name is no program", () => {
  const [first, second, third] = [scratch(), scratch(), scratch()];
  mkdirSync(join(first, "some-cli"));
  writeFileSync(join(second, "some-cli"), "");
  const program = executable(join(third, "some-cli"), "");
  process.env.PATH = [first, second, third].join(":");
  assert.equal(onPath("some-cli"), program);
});

test("only an answer the program was found by is kept", async () => {
  const [dir, state] = [scratch(), scratch()];
  const [log, answers] = [join(state, "log"), join(state, "answers")];
  const shell = shellWith(`echo >>'${log}'\n[ -e '${answers}' ] || exit 1\nexport PATH='${dir}':"$PATH"`);
  const asked = () => readFileSync(log, "utf8").length;

  await findOnShellPath(() => "found all the same", shell);
  writeFileSync(answers, "");
  assert.equal(await findOnShellPath(() => onPath("some-cli"), shell), undefined);
  assert.equal(asked(), 2, "a shell that failed is asked again");

  const program = executable(join(dir, "some-cli"), "");
  for (const why of ["what was not found is looked up again", "what was found is kept"]) {
    assert.equal(await findOnShellPath(() => onPath("some-cli"), shell), program);
    assert.equal(asked(), 3, why);
  }
  assert.equal(process.env.PATH.split(":").filter((d) => d === dir).length, 1);
});
