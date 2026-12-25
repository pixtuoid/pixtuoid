// @pixtuoid-openclaw-plugin
//
// Forwards OpenClaw gateway daemon-presence signals to pixtuoid's `pixtuoid-hook`
// shim, which relays them to the running pixtuoid office.
//
// PRIVACY (load-bearing): name every field sent, ids and outcomes ONLY — NEVER
// message content, prompts, error text, or file paths, and never a whole event.
//
// GATEWAY IDENTITY (`gatewayPort`): OpenClaw supports several isolated gateways
// per host, each on its own base port, so the port is the runtime identity
// pixtuoid keys a mascot on. `gateway_start`'s REAL bound port is its only
// source: a `--port` override reaches NEITHER `api.config.gateway.port` NOR
// `OPENCLAW_GATEWAY_PORT`. A reload that first loads or replaces this plugin
// replays the hook for it
// (https://github.com/openclaw/openclaw/blob/v2026.11.3/src/gateway/server-plugin-reload.ts#L442,
// https://github.com/openclaw/openclaw/blob/v2026.11.3/src/gateway/server-plugin-reload-cleanup.ts#L210-L219,
// https://github.com/openclaw/openclaw/blob/v2026.11.3/src/gateway/server-plugin-reload-cleanup.ts#L370-L383).
//
// Deliberately NO `import { resolveGatewayPort } from "openclaw/plugin-sdk/core"`:
// this file is dropped into OpenClaw's state dir, whose path chain contains no
// `node_modules/openclaw` for a globally installed CLI, so a bare-specifier
// import would fail module resolution and take the WHOLE plugin down; its
// `@import`s are comments only tsc reads.

/** @import { OpenClawPluginApi, OpenClawPluginDefinition } from "openclaw/plugin-sdk/plugin-entry" */

import { spawn } from "node:child_process";

const HOOK_PATH = "{{HOOK_PATH_JSON}}";

/** @type {number | undefined} */
let gatewayPort;

let queue = Promise.resolve();

/** @param {{ type: string, runId?: string, phase?: unknown, aborted?: unknown }} fields */
function send(fields) {
  // No fallback port: `openclaw agent exec` loads this plugin and runs a turn
  // in a process of its own
  // (https://github.com/openclaw/openclaw/blob/v2026.12.20/docs/cli/agent.md?plain=1#L39,
  // https://github.com/openclaw/openclaw/blob/v2026.12.20/docs/cli/agent.md?plain=1#L63),
  // so a port read from the config or the environment would show that turn on a
  // gateway that never ran it.
  if (gatewayPort === undefined) return;
  // The pid rides EVERY event, not just gateway_start, so a MID-ATTACH or reconnect
  // — where pixtuoid never observed gateway_start — can still adopt the live pid
  // for its abrupt-down watch.
  const line = JSON.stringify({ ...fields, gatewayPort, _pid: process.pid }) + "\n";
  // One shim at a time, in emit order: shims spawned together race to the socket,
  // and an end that lands before its start leaves the turn running.
  queue = queue
    .then(
      () =>
        new Promise((/** @type {(value?: undefined) => void} */ settled) => {
          const proc = spawn(HOOK_PATH, ["--source", "openclaw"], {
            stdio: ["pipe", "ignore", "ignore"],
            detached: true,
          });
          proc.on("error", () => settled());
          proc.on("close", () => settled());
          // With no listener, an `error` event is thrown in the gateway
          // (https://nodejs.org/docs/v26.14.0/api/events.html#error-events).
          proc.stdin.on("error", () => {});
          proc.stdin.end(line);
          proc.unref();
        }),
    )
    // A `spawn` that throws must neither stop the later events nor go unhandled in
    // the gateway.
    .catch(() => {});
}

/** @satisfies {OpenClawPluginDefinition} */
export default {
  id: "pixtuoid",
  name: "Pixtuoid",
  /** @param {OpenClawPluginApi} api */
  register(api) {
    api.on("gateway_start", ({ port }) => {
      gatewayPort = port;
      send({ type: "gateway_start" });
    });
    api.on("gateway_stop", () => send({ type: "gateway_stop" }));
    api.on("session_start", () => send({ type: "session_start" }));
    api.on("session_end", () => send({ type: "session_end" }));
    // Turns come from this stream, not from `before_agent_run` and `agent_end`: those
    // run once per attempt, and only the event with `executionSettled` is the run's
    // outcome
    // (https://github.com/openclaw/openclaw/blob/v2026.12.20/docs/plugins/sdk-runtime.md?plain=1#L77-L84).
    api.agent.events.registerAgentEventSubscription({
      id: "pixtuoid",
      streams: ["lifecycle"],
      phases: ["start", "end", "error"],
      payload: "metadata",
      handle({ runId, data: { phase, aborted, executionSettled } }) {
        if (phase === "start" || executionSettled === true) {
          send({ type: "lifecycle", runId, phase, aborted });
        }
      },
    });
  },
};
