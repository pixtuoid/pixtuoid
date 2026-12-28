// @pixtuoid-omp-extension — managed by pixtuoid (connect/disconnect omp in pixtuoid's Sources panel: press s).
//
// omp's transcripts stay pixtuoid's durable authority; this bridge forwards
// ONLY what they can never carry — pre-persist presence and empty-session
// shutdown — into the `pixtuoid-hook` shim.
// It NEVER blocks omp: it registers NO gating handlers (omp's `tool_call`
// gate fails CLOSED on a throw/timeout:
// https://github.com/can1357/oh-my-pi/blob/v19.8.14/packages/coding-agent/src/extensibility/extensions/runner.ts#L2797-L2800),
// and every handler is try/catch'd. The ONE awaited thing is the shim itself —
// bounded by its own write-timeout watchdog, always exit 0 — so an empty session's
// shutdown is sent before omp, which waits for the handler
// (https://github.com/can1357/oh-my-pi/blob/v19.8.14/packages/coding-agent/src/session/agent-session.ts#L9016-L9020),
// exits.
//
// Privacy allowlist: event type, session file/id (plus the previous session's
// file on a switch or branch), cwd, and process.pid. Never prompts, messages,
// tool arguments, tool results, or model output.
//
// HOOK_PATH is baked in at install time (a JSON-encoded absolute path). Safe
// to delete — disconnecting omp in pixtuoid's Sources panel replaces this
// with a removed-marker stub. Already-running omp sessions load extensions at
// startup, so they must restart to pick this up.
import type {
  ExtensionAPI,
  ExtensionContext,
  ExtensionFactory,
  SessionBranchEvent,
  SessionShutdownEvent,
  SessionStartEvent,
  SessionSwitchEvent,
} from "@oh-my-pi/pi-coding-agent"
import type { Fields } from "./plugin-types.js"

const HOOK_PATH: string = "{{HOOK_PATH_JSON}}"

type Observed = Fields<
  | SessionStartEvent
  | SessionSwitchEvent
  | SessionBranchEvent
  | SessionShutdownEvent
>

export default ((pi: ExtensionAPI) => {
  const forward = async (type: string, ev: Observed, ctx: ExtensionContext) => {
    try {
      const payload: Record<string, unknown> = { type }
      // The CONTEXT's session, not the events' own copy: ctx names the FILE
      // both transports key on, and the two agreed in every recorded round.
      try {
        payload.sessionFile = ctx.sessionManager.getSessionFile()
      } catch {}
      try {
        payload.sessionId = ctx.sessionManager.getSessionId()
      } catch {}
      if (typeof ctx.cwd === "string") payload.cwd = ctx.cwd
      if (typeof ev.previousSessionFile === "string") payload.previousSessionFile = ev.previousSessionFile
      // The omp process pid (extensions run in-process) — the PluginStamp
      // channel: focus and the abrupt-exit watch ride it.
      payload._pid = process.pid
      // Buffer stdin: no writable stream, no EPIPE window.
      const proc = Bun.spawn([HOOK_PATH, "--source", "omp"], {
        stdin: new TextEncoder().encode(JSON.stringify(payload)),
        stdout: "ignore",
        stderr: "ignore",
        windowsHide: true,
      })
      await proc.exited
    } catch {
      // Best-effort: a broken shim must never surface in omp.
    }
  }
  // Observe-only lifecycle events; the decoder
  // (`pixtuoid-core/src/source/omp.rs`) claims exactly this set. Each
  // registration is try/catch'd so one unknown event name cannot take the
  // whole bridge down.
  const observe = (register: () => void) => {
    try {
      register()
    } catch {}
  }
  observe(() => pi.on("session_start", (ev, ctx) => forward("session_start", ev, ctx)))
  observe(() => pi.on("session_switch", (ev, ctx) => forward("session_switch", ev, ctx)))
  observe(() => pi.on("session_branch", (ev, ctx) => forward("session_branch", ev, ctx)))
  observe(() => pi.on("session_shutdown", (ev, ctx) => forward("session_shutdown", ev, ctx)))
}) satisfies ExtensionFactory
