// Contract test for `crates/pixtuoid/src/install/openclaw_plugin.js`: drives the
// rendered module the way OpenClaw's plugin loader does, so the spawn path, the
// one that must never block the gateway, is exercised, not stubbed. The shim is
// spawned DETACHED, so delivery is asynchronous by design.

import assert from "node:assert/strict";
import test from "node:test";
import { POSIX, assertRegisters, assertShimContract, recorded, render, row } from "./lib/plugin-harness.mjs";

const SOURCE = "openclaw";
const { id, name, registers, consumes } = row(SOURCE);
const FORWARDED = registers.filter((hook) => !consumes.includes(hook));
const PORT = 19790;
// Distinct from `PORT`, so a port read from the config can't pass for the bound one.
const CONFIG_PORT = 20100;

/**
 * @param {import("node:test").TestContext} t
 * @param {{ shim?: "recorder" | "missing" }} [options]
 */
async function renderPlugin(t, options) {
  const rendered = await render(t, SOURCE, options);
  return { ...rendered, plugin: rendered.module.default };
}

/** @param {any} plugin */
function register(plugin) {
  /** @type {Record<string, (ev: any, ctx?: any) => any>} */
  const handlers = {};
  plugin.register({
    config: { gateway: { port: CONFIG_PORT } },
    /** @param {string} name @param {(ev: any, ctx?: any) => any} handler */
    on(name, handler) {
      handlers[name] = handler;
    },
  });
  return handlers;
}

/**
 * `register` in a gateway's process, the only one that sends.
 * @param {any} plugin
 */
function registerInGateway(plugin) {
  const handlers = register(plugin);
  handlers["gateway_start"]({ port: PORT }, { port: PORT });
  return handlers;
}

/**
 * What the shim got beside `registerInGateway`'s own `gateway_start`.
 * @param {string} outFile
 */
async function recordedSinceStart(outFile) {
  return (await recorded(outFile)).filter((payload) => payload.type !== "gateway_start");
}

test("registers exactly the contract's hooks", async (t) => {
  const { plugin } = await renderPlugin(t);
  assertRegisters(SOURCE, Object.keys(register(plugin)));
});

test("the decision hook passes EXPLICITLY and the observers are void", async (t) => {
  const { plugin } = await renderPlugin(t);
  const handlers = register(plugin);
  // Exactly one key: an extra key is a malformed decision upstream and FAILS CLOSED.
  /** @type {any} */
  const decision = handlers["before_agent_run"]({ runId: "r" }, {});
  assert.deepEqual(decision, { outcome: "pass" });
  assert.deepEqual(Object.keys(decision), ["outcome"]);
  // A FRESH object per decision, not one shared module-level literal: under a shared
  // literal a key a consumer stamps on persists into every later turn, failing closed.
  Object.assign(decision, { reason: "a consumer stamped this" });
  const next = handlers["before_agent_run"]({ runId: "r2" }, {});
  assert.deepEqual(Object.keys(next), ["outcome"], "each decision must be a fresh object");
  for (const hook of registers.filter((h) => h !== "before_agent_run")) {
    assert.equal(handlers[hook]({}, {}), undefined, `${hook} must return nothing`);
  }
});

test("an unspawnable shim still passes the gate and never throws", async (t) => {
  // A moved binary dangles the baked shim path; a throw here discards the prompt.
  const { plugin } = await renderPlugin(t, { shim: "missing" });
  const handlers = registerInGateway(plugin);
  assert.deepEqual(handlers["before_agent_run"]({ runId: "r" }, {}), { outcome: "pass" });
  for (const hook of registers) {
    assert.doesNotThrow(() => handlers[hook]({ runId: "r" }, { sessionId: "s" }));
  }
});

test("forwards ONLY the allowlist plus identity, never content", { skip: !POSIX }, async (t) => {
  const { module, outFile, plugin } = await renderPlugin(t);
  assert.equal(typeof module.default.register, "function", "loader needs a callable register");
  const handlers = registerInGateway(plugin);

  handlers["before_agent_run"](
    {
      messages: [{ content: "SECRET_MESSAGE" }],
      prompt: "SECRET_PROMPT",
      runId: "event-run",
      sessionFile: "/SECRET/PATH",
      systemPrompt: "SECRET_SYSTEM",
    },
    { runId: "context-run", sessionId: "context-session" },
  );
  handlers["agent_end"](
    {
      error: "SECRET_ERROR",
      messages: [{ content: "SECRET_MESSAGE" }],
      runId: "event-run",
      sessionId: "event-session",
      success: false,
    },
    {},
  );

  // BY TYPE: the shims are detached, so their appends race — arrival order is
  // deliberately not part of the contract.
  const payloads = await recordedSinceStart(outFile);
  assert.equal(payloads.length, 2);
  const byType = new Map(payloads.map((l) => [l.type, l]));
  const run = byType.get("before_agent_run");
  const end = byType.get("agent_end");
  assert.deepEqual(run, {
    type: "before_agent_run",
    // ctx wins over the event for ids.
    runId: "context-run",
    sessionId: "context-session",
    gatewayPort: PORT,
    _pid: process.pid,
  });
  assert.deepEqual(end, {
    type: "agent_end",
    runId: "event-run",
    sessionId: "event-session",
    errored: true,
    gatewayPort: PORT,
    _pid: process.pid,
  });
  const serialized = JSON.stringify([run, end]);
  assert.ok(!serialized.includes("SECRET"), `no content may leak: ${serialized}`);
});

// `openclaw agent exec` loads this plugin and runs a turn's hooks in a process that
// never gets `gateway_start`: the port its config names is a gateway that had no part
// in the turn.
test("a run outside the gateway reports nothing", { skip: !POSIX }, async (t) => {
  const { outFile, plugin } = await renderPlugin(t);
  const handlers = register(plugin);
  const failedTurn = () => {
    const decision = handlers["before_agent_run"]({ runId: "r" }, { sessionId: "s" });
    handlers["model_call_ended"]({ runId: "r", callId: "c", outcome: "error" }, {});
    handlers["agent_end"]({ runId: "r", success: true }, { sessionId: "s" });
    return decision;
  };

  assert.deepEqual(failedTurn(), { outcome: "pass" }, "the gate still passes the turn");
  assert.deepEqual(await recorded(outFile), [], "its turn was booked on a gateway");

  handlers["gateway_start"]({ port: PORT }, { port: PORT });
  failedTurn();
  assert.deepEqual(
    (await recorded(outFile)).map((p) => [p.type, p.gatewayPort]).sort(),
    [
      ["agent_end", PORT],
      ["before_agent_run", PORT],
      ["gateway_start", PORT],
    ],
    "the gateway's own turn is reported, under the port it bound",
  );
});

test("agent_end forwards the errored verdict, never the error string", { skip: !POSIX }, async (t) => {
  // Upstream builds `success` as `!aborted && !promptError`, so success:false alone
  // cannot tell a user CANCELLING a turn from a prompt error. Only a prompt error
  // carries `error`, so its PRESENCE is the signal; the string can embed prompt
  // content and must never leave the gateway.
  const { outFile, plugin } = await renderPlugin(t);
  const handlers = registerInGateway(plugin);
  handlers["agent_end"](
    { runId: "r1", sessionId: "s1", success: false, error: "context overflow: my secret prompt" },
    {},
  );
  handlers["agent_end"]({ runId: "r2", sessionId: "s1", success: false }, {});
  handlers["agent_end"]({ runId: "r3", sessionId: "s1", success: true }, {});
  const rows = await recordedSinceStart(outFile);
  assert.equal(rows.length, 3);
  const byRun = new Map(rows.map((r) => [r.runId, r]));

  assert.equal(byRun.get("r1").errored, true, "a prompt error is a real failure");
  assert.equal(byRun.get("r2").errored, false, "an abort carries no error → not degraded");
  assert.equal(byRun.get("r3").errored, false, "a clean run is no failure");
  for (const row of rows) {
    assert.ok(!("success" in row), `the ambiguous success stays in the gateway: ${JSON.stringify(row)}`);
    assert.equal(row.error, undefined, "the error STRING must never be forwarded");
    assert.ok(
      !JSON.stringify(row).includes("my secret prompt"),
      `no error text may leak: ${JSON.stringify(row)}`,
    );
  }
});

test("an out-of-range port names no gateway", { skip: !POSIX }, async (t) => {
  // pixtuoid's decoder rejects a payload whose port is unusable.
  const { outFile, plugin } = await renderPlugin(t);
  const handlers = register(plugin);
  for (const port of [0, -1, 65_536, 1.5, "19001", null]) handlers["gateway_start"]({ port }, {});
  assert.deepEqual(await recorded(outFile), [], "a bogus port was adopted");
});

test("every forwarded hook keeps the shim contract", { skip: !POSIX }, async (t) => {
  // `--source openclaw` is how the shim stamps `_pixtuoid_source` — its ONLY
  // attribution channel, and the reason a payload reaches the daemon lane at all.
  const { argvFile, module, outFile, plugin } = await renderPlugin(t);
  assert.equal(module.default.id, id, "the export id must match the manifest id");
  assert.equal(module.default.name, name, "the export name must match the manifest name");
  const handlers = register(plugin);
  for (const hook of FORWARDED) handlers[hook]({ reason: "shutdown", port: PORT }, {});
  const payloads = await recorded(outFile);
  assert.deepEqual(payloads.map((p) => p.type).sort(), [...FORWARDED].sort());
  await assertShimContract(SOURCE, argvFile, payloads);
});

// A failed provider's `agent_end` carries no `error` — it is no prompt error — so the
// run's LAST model call decides: a provider failure degrades, a later call in the run
// that completes clears it, and the user's own abort is none.
test("a run's last model call decides errored, and the call itself is never forwarded", { skip: !POSIX }, async (t) => {
  const { outFile, plugin } = await renderPlugin(t);
  const handlers = registerInGateway(plugin);
  /**
   * @param {string} runId
   * @param {string} outcome
   * @param {string} [failureKind]
   */
  const call = (runId, outcome, failureKind) =>
    handlers["model_call_ended"]({ runId, callId: "c", outcome, failureKind }, {});
  call("down", "error");
  call("down", "error", "connection_reset");
  call("retried", "error");
  call("retried", "completed");
  call("aborted", "error", "aborted");
  call("clean", "completed");
  for (const runId of ["down", "retried", "aborted", "clean", "no-calls"]) {
    handlers["agent_end"]({ runId, sessionId: "s", success: true }, {});
  }
  const rows = await recordedSinceStart(outFile);
  assert.deepEqual(
    rows.map((r) => r.type),
    Array(5).fill("agent_end"),
    "model_call_ended must never reach the shim",
  );
  const errored = Object.fromEntries(rows.map((r) => [r.runId, r.errored]));
  assert.deepEqual(errored, {
    down: true,
    retried: false,
    aborted: false,
    clean: false,
    "no-calls": false,
  });
});

test("a run's failure is its own, and agent_end forgets it", { skip: !POSIX }, async (t) => {
  const { outFile, plugin } = await renderPlugin(t);
  const handlers = registerInGateway(plugin);
  handlers["model_call_ended"]({ runId: "a", outcome: "error" }, {});
  // Shims finish in any order, so each end is told apart by its sessionId.
  handlers["agent_end"]({ runId: "b", sessionId: "b", success: true }, {});
  handlers["agent_end"]({ runId: "a", sessionId: "a-first", success: true }, {});
  handlers["agent_end"]({ runId: "a", sessionId: "a-again", success: true }, {});
  const rows = await recordedSinceStart(outFile);
  assert.equal(rows.length, 3);
  assert.deepEqual(Object.fromEntries(rows.map((r) => [r.sessionId, r.errored])), {
    b: false,
    "a-first": true,
    "a-again": false,
  });
});

test("the failed-call ledger is bounded, the least recently called run first", { skip: !POSIX }, async (t) => {
  // A run upstream ends without `agent_end` never clears its entry.
  const { module, outFile, plugin } = await renderPlugin(t);
  const handlers = registerInGateway(plugin);
  const cap = module.MAX_TRACKED_RUNS;
  assert.ok(Number.isInteger(cap) && cap > 0);
  const failed = (/** @type {string} */ runId) => handlers["model_call_ended"]({ runId, outcome: "error" }, {});
  for (let i = 0; i < cap; i++) failed(`r${i}`);
  failed("r0"); // still calling: now the most recent
  failed(`r${cap}`);
  for (const runId of ["r0", "r1", "r2"]) {
    handlers["agent_end"]({ runId, success: true }, {});
  }
  const rows = await recordedSinceStart(outFile);
  assert.equal(rows.length, 3);
  assert.deepEqual(
    Object.fromEntries(rows.map((r) => [r.runId, r.errored])),
    { r0: true, r1: false, r2: true },
    "one past the cap evicts only the run whose last call is oldest",
  );
});
