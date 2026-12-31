// Contract test for `crates/pixtuoid/src/install/omp_extension.ts`: drives the
// rendered extension the way omp's loader does, calling its default export
// with the API (https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/extensibility/extensions/loader.ts#L92-L95,
// https://github.com/can1357/oh-my-pi/blob/v19.3.0/packages/coding-agent/src/extensibility/extensions/loader.ts#L523),
// with `Bun.spawn` as Bun documents it (https://bun.com/docs/runtime/child-process)
// over a real recorder.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import test from "node:test";
import { POSIX, assertRegisters, assertShimContract, recorded, render } from "./lib/plugin-harness.mjs";

const SOURCE = "omp";

Object.assign(globalThis, {
  Bun: {
    /**
     * @param {string[]} cmd
     * @param {{ stdin: Uint8Array, windowsHide?: boolean }} options
     */
    spawn([file, ...args], { stdin, windowsHide }) {
      // Bun throws for a missing program, before there is a child
      // (https://github.com/oven-sh/bun/blob/bun-v1.5.0/test/js/bun/spawn/spawn.test.ts#L2757-L2779).
      if (!existsSync(file)) throw new Error(`ENOENT: ${file}`);
      const child = spawn(file, args, { stdio: ["pipe", "ignore", "ignore"], windowsHide });
      const exited = new Promise((resolve) => child.on("close", resolve));
      child.stdin.on("error", () => {});
      child.stdin.end(stdin);
      return { exited };
    },
  },
});

const ctx = {
  cwd: "/r",
  sessionManager: { getSessionFile: () => "/h/.omp/s.jsonl", getSessionId: () => "u" },
};

/**
 * The extension API surface it touches: `on`, recording each registration.
 * @param {any} module
 * @param {(name: string) => void} [refuse] throws for a name this omp lacks
 */
function load(module, refuse = () => {}) {
  /** @type {Record<string, (ev: unknown, ctx: unknown) => Promise<void>>} */
  const handlers = {};
  module.default({
    /** @param {string} name @param {(ev: unknown, ctx: unknown) => Promise<void>} handler */
    on(name, handler) {
      refuse(name);
      handlers[name] = handler;
    },
  });
  return handlers;
}

test("registers exactly the contract's events", async (t) => {
  const { module } = await render(t, SOURCE);
  assertRegisters(SOURCE, Object.keys(load(module)));
});

test("one event omp lacks leaves the others registered", async (t) => {
  const { module } = await render(t, SOURCE);
  const handlers = load(module, (name) => {
    if (name === "session_branch") throw new Error(`unknown event ${name}`);
  });
  assert.equal(Object.keys(handlers).length, Object.keys(load(module)).length - 1);
});

test("each event reaches the shim as its own type, with only the allowlist", { skip: !POSIX }, async (t) => {
  const { argvFile, module, outFile } = await render(t, SOURCE);
  const handlers = load(module);
  const secret = {
    messages: ["SECRET_MESSAGE"],
    arguments: { command: "SECRET_ARGUMENT" },
    result: "SECRET_RESULT",
    title: "SECRET_TITLE",
    planContent: "SECRET_PLAN",
  };
  for (const name of Object.keys(handlers)) {
    // Its own instance: a prompt is forwarded only where no earlier event named its session.
    await load(module)[name](
      { ...secret, type: name, previousSessionFile: "/h/.omp/p.jsonl", reviewId: "r1", toolCallId: "c1", toolName: "bash", reason: "why", approved: true },
      ctx,
    );
  }
  const payloads = await recorded(outFile);
  assert.deepEqual(
    payloads.map((p) => p.type),
    Object.keys(handlers),
  );
  const at = { sessionFile: "/h/.omp/s.jsonl", sessionId: "u", cwd: "/r", _pid: process.pid };
  for (const p of payloads) {
    assert.deepEqual(p, { type: p.type, ...at, previousSessionFile: "/h/.omp/p.jsonl", reviewId: "r1" });
  }
  await assertShimContract(SOURCE, argvFile, payloads);
});

test("a prompt names its session only once omp has moved it to another file or folder", { skip: !POSIX }, async (t) => {
  const { module, outFile } = await render(t, SOURCE);
  const { session_switch, agent_start } = load(module);
  const moved = {
    ...ctx,
    sessionManager: { getSessionFile: () => "/h/.omp/fork.jsonl", getSessionId: () => "f" },
  };
  await session_switch({ type: "session_switch", previousSessionFile: "/h/.omp/p.jsonl" }, ctx);
  for (const at of [ctx, moved, moved]) await agent_start({ type: "agent_start" }, at);
  assert.deepEqual(
    (await recorded(outFile)).map((p) => [p.type, p.sessionFile]),
    [
      ["session_switch", "/h/.omp/s.jsonl"],
      ["agent_start", "/h/.omp/fork.jsonl"],
    ],
  );
});

test("a session with no file is named again once `/move` took it elsewhere", { skip: !POSIX }, async (t) => {
  const { module, outFile } = await render(t, SOURCE);
  const { session_start, agent_start } = load(module);
  const inMemory = { getSessionFile: () => undefined, getSessionId: () => "u" };
  const at = (/** @type {string} */ cwd) => ({ cwd, sessionManager: inMemory });
  await session_start({ type: "session_start" }, at("/a"));
  for (const cwd of ["/a", "/b", "/b"]) await agent_start({ type: "agent_start" }, at(cwd));
  assert.deepEqual(
    (await recorded(outFile)).map((p) => [p.type, p.cwd]),
    [
      ["session_start", "/a"],
      ["agent_start", "/b"],
    ],
  );
});

test("a reload's shutdown is not the session's end", { skip: !POSIX }, async (t) => {
  const { module, outFile } = await render(t, SOURCE);
  const { session_shutdown } = load(module);
  await session_shutdown({ type: "session_shutdown", reason: "reload" }, ctx);
  assert.ok(!existsSync(outFile));
  await session_shutdown({ type: "session_shutdown", reason: "shutdown" }, ctx);
  assert.equal((await recorded(outFile)).length, 1);
});

test("a broken session manager or shim never rejects into omp", async (t) => {
  const { module } = await render(t, SOURCE, { shim: "missing" });
  const handlers = load(module);
  const broken = {
    sessionManager: {
      getSessionFile() {
        throw new Error("gone");
      },
    },
  };
  for (const name of Object.keys(handlers)) await handlers[name]({ type: name }, broken);
});
