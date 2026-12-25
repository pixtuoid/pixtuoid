// Contract test for `crates/pixtuoid/src/install/openclaw_plugin.js`: drives the
// rendered module the way OpenClaw's plugin loader does, so the spawn path, the
// one that must never block the gateway, is exercised, not stubbed. The shim is
// spawned DETACHED, so delivery is asynchronous by design.

import assert from "node:assert/strict";
import test from "node:test";
import { POSIX, assertRegisters, assertShimContract, lines, recorded, render, row } from "./lib/plugin-harness.mjs";

const SOURCE = "openclaw";
const { id, name, registers } = row(SOURCE);
const PORT = 19790;
// Distinct from `PORT`, so a port from the config, the environment or another hook
// can't pass for the bound one.
const OTHER_PORT = 20100;
process.env.OPENCLAW_GATEWAY_PORT = String(OTHER_PORT);
// Long enough that two shims spawned together would overlap in the trace.
const HOLD_MS = 100;

/**
 * @param {import("node:test").TestContext} t
 * @param {Parameters<typeof render>[2]} [options]
 */
async function renderPlugin(t, options) {
  const rendered = await render(t, SOURCE, options);
  return { ...rendered, plugin: rendered.module.default };
}

/**
 * A process that loaded the plugin: the hooks it fires, and the agent events it
 * hands each subscription to their stream and phase, as OpenClaw does
 * (https://github.com/openclaw/openclaw/blob/v2026.12.20/src/plugins/host-hook-runtime.ts#L282-L298).
 * @param {any} plugin
 */
function load(plugin) {
  /** @type {Record<string, (ev: any, ctx?: any) => any>} */
  const hooks = {};
  /** @type {any[]} */
  const subscriptions = [];
  plugin.register({
    config: { gateway: { port: OTHER_PORT } },
    /** @param {string} hook @param {(ev: any, ctx?: any) => any} handler */
    on(hook, handler) {
      hooks[hook] = handler;
    },
    agent: {
      events: {
        /** @param {any} subscription */
        registerAgentEventSubscription(subscription) {
          subscriptions.push(subscription);
        },
      },
    },
  });
  return {
    registered: [...Object.keys(hooks), ...subscriptions.flatMap((s) => s.streams)],
    /** @param {string} hook @param {any} [ev] */
    fire: (hook, ev = {}) => hooks[hook]({ port: OTHER_PORT, ...ev }, { port: OTHER_PORT, sessionId: "s" }),
    /** @param {string} runId @param {{ phase: string } & Record<string, unknown>} data */
    lifecycle(runId, data) {
      for (const { streams, phases, handle } of subscriptions) {
        if (streams.includes("lifecycle") && phases.includes(data.phase)) {
          handle({ runId, sessionId: "s", stream: "lifecycle", seq: 1, ts: 1, data }, {});
        }
      }
    },
  };
}

/**
 * `load` in a gateway's process, the only one that sends.
 * @param {any} plugin
 */
function loadInGateway(plugin) {
  const host = load(plugin);
  host.fire("gateway_start", { port: PORT });
  return host;
}

test("registers exactly the contract's events", async (t) => {
  const { plugin } = await renderPlugin(t);
  assertRegisters(SOURCE, load(plugin).registered);
});

// A moved or broken binary behind the baked path. The runner fails on an error
// nobody handles (https://nodejs.org/docs/v26.14.0/api/test.html#extraneous-asynchronous-activity).
for (const shim of /** @type {const} */ (["missing", "throwing"])) {
  test(`a ${shim} shim never throws into the gateway`, async (t) => {
    const { outFile, plugin } = await renderPlugin(t, { shim });
    const host = loadInGateway(plugin);
    host.lifecycle("r", { phase: "start" });
    assert.deepEqual(await recorded(outFile), []);
  });
}

test("forwards named ids and outcomes, never content", { skip: !POSIX }, async (t) => {
  const { outFile, plugin } = await renderPlugin(t);
  const host = loadInGateway(plugin);
  host.fire("session_start", { sessionId: "SECRET_SESSION", sessionFile: "/SECRET/PATH" });
  host.lifecycle("r", {
    phase: "error",
    executionSettled: true,
    aborted: false,
    error: "SECRET_ERROR",
    terminalReply: "SECRET_REPLY",
  });
  const identity = { gatewayPort: PORT, _pid: process.pid };
  const byType = Object.fromEntries((await recorded(outFile)).map((p) => [p.type, p]));
  assert.deepEqual(byType, {
    gateway_start: { type: "gateway_start", ...identity },
    session_start: { type: "session_start", ...identity },
    lifecycle: { type: "lifecycle", runId: "r", phase: "error", aborted: false, ...identity },
  });
});

test("a run outside the gateway reports nothing", { skip: !POSIX }, async (t) => {
  const { outFile, plugin } = await renderPlugin(t);
  const host = load(plugin);
  const failedTurn = () => {
    host.fire("session_start");
    host.lifecycle("r", { phase: "start" });
    host.lifecycle("r", { phase: "error", executionSettled: true });
  };

  failedTurn();
  assert.deepEqual(await recorded(outFile), [], "a run outside the gateway was reported");

  host.fire("gateway_start", { port: PORT });
  failedTurn();
  assert.deepEqual(
    (await recorded(outFile)).map((p) => [p.type, p.gatewayPort]),
    [
      ["gateway_start", PORT],
      ["session_start", PORT],
      ["lifecycle", PORT],
      ["lifecycle", PORT],
    ],
    "the gateway's own turn is reported, under the port it bound",
  );
});

// Each run's events as a v2026.12.20 gateway published them.
for (const [run, events, sent] of /** @type {[string, ({ phase: string } & Record<string, unknown>)[], string[]][]} */ ([
  [
    "a clean run",
    [{ phase: "start" }, { phase: "finishing" }, { phase: "end", aborted: false, executionSettled: true }],
    ["start", "end"],
  ],
  [
    "a run that fails, then answers on a retry",
    [
      { phase: "start" },
      { phase: "finishing", error: "overloaded" },
      { phase: "start" },
      { phase: "finishing" },
      { phase: "end", aborted: false, executionSettled: true },
    ],
    ["start", "start", "end"],
  ],
  [
    "a cancelled run",
    [
      { phase: "start" },
      { phase: "end", status: "cancelled", aborted: true },
      { phase: "error", aborted: true, executionSettled: true },
    ],
    ["start", "error aborted"],
  ],
])) {
  test(`${run} reaches the shim in order and ends once, with its settled outcome`, { skip: !POSIX }, async (t) => {
    const { outFile, plugin, traceFile } = await renderPlugin(t, { holdMs: HOLD_MS });
    const host = loadInGateway(plugin);
    for (const event of events) host.lifecycle("r", event);
    const payloads = await recorded(outFile);
    assert.deepEqual(
      payloads.map((p) => (p.type === "lifecycle" ? (p.aborted ? `${p.phase} aborted` : p.phase) : p.type)),
      ["gateway_start", ...sent],
    );
    assert.deepEqual(await lines(traceFile), payloads.flatMap(() => ["begin", "end"]));
  });
}

test("every forwarded event keeps the shim contract", { skip: !POSIX }, async (t) => {
  // `--source openclaw` is how the shim stamps `_pixtuoid_source` — its ONLY
  // attribution channel, and the reason a payload reaches the daemon lane at all.
  const { argvFile, module, outFile, plugin } = await renderPlugin(t);
  assert.equal(module.default.id, id, "the export id must match the manifest id");
  assert.equal(module.default.name, name, "the export name must match the manifest name");
  const host = loadInGateway(plugin);
  for (const hook of registers.filter((r) => r !== "gateway_start" && r !== "lifecycle")) host.fire(hook);
  host.lifecycle("r", { phase: "start" });
  const payloads = await recorded(outFile);
  assert.deepEqual(payloads.map((p) => p.type).sort(), [...registers].sort());
  await assertShimContract(SOURCE, argvFile, payloads);
});
