// @pixtuoid-opencode-plugin — managed by pixtuoid (connect/disconnect opencode in pixtuoid's Sources panel: press s).
//
// opencode has no config-level shell hook, so pixtuoid integrates as a tiny plugin
// (auto-discovered from `<config>/plugins/*.ts`) that pipes the session lifecycle /
// tool / permission / form events into the `pixtuoid-hook` shim on stdin. It never breaks
// opencode, and its only wait is bounded: each send by the shim's write-timeout
// watchdog (`transport::WRITE_TIMEOUT`, invariant #5), and unload by DRAIN_MS.
// Every error here is swallowed.
//
// HOOK_PATH is baked in at install time (a JSON-encoded absolute path). Safe to
// delete — disconnecting opencode in pixtuoid's Sources panel replaces this
// with a removed-marker stub.
import { spawn } from "node:child_process"
import type { Plugin } from "@opencode/plugin"
import type { Fields } from "./plugin-types.js"

const HOOK_PATH: string = "{{HOOK_PATH_JSON}}"

// opencode's plugin host awaits the cleanup `setup` returns
// (https://github.com/anomalyco/opencode/blob/v2.4.2/packages/plugin/src/promise/adapter.ts#L722-L726),
// and a standalone server shuts down the moment its `run` exits, with the turn's
// last events still queued here; its client kills it 3s after SIGTERM
// (https://github.com/anomalyco/opencode/blob/v2.4.2/packages/cli/src/services/standalone.ts#L26-L31),
// so the drain ends first.
const DRAIN_MS = 2000
// How long nothing may be in flight before the drain is done: an event already
// published reaches the loop well within it.
const QUIET_MS = 50

type Event = Plugin.Context["event"]["subscribe"] extends (
  ...args: never[]
) => AsyncIterable<infer E>
  ? E
  : never

const SETTLED = [
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
] as const satisfies readonly Event["type"][]
const SETTLES = new Set<string>(SETTLED)
const settles = (event: Event): event is Extract<Event, { type: (typeof SETTLED)[number] }> => SETTLES.has(event.type)

// Only forward what pixtuoid maps: the decoder (`source/opencode.rs`) refuses
// anything else as drift.
const FORWARDED = [
  "session.deleted",
  "session.execution.started",
  ...SETTLED,
  "session.tool.input.started",
  "session.tool.success",
  "session.tool.failed",
  "permission.asked",
  "permission.replied",
  "form.created",
  "form.replied",
  "form.cancelled",
] as const satisfies readonly Event["type"][]
const FORWARD = new Set<string>(FORWARDED)
type Forwarded = Extract<Event, { type: (typeof FORWARDED)[number] }>
const forwarded = (event: Event): event is Forwarded => FORWARD.has(event.type)

type SessionRecord = Awaited<ReturnType<Plugin.Context["session"]["get"]>>
type Form = Extract<Forwarded, { type: "form.created" }>["data"]["form"]
// A forwarded event's data, or the record a turn's start merges in.
type Data = Fields<Forwarded["data"] | SessionRecord>

// Copied field by field, so no prompt, tool input or output leaves opencode.
const allowlisted = (data: Data | undefined) => ({
  sessionID: data?.sessionID,
  parentID: data?.parentID,
  location: data?.location && { directory: data.location.directory },
  model: data?.model && { id: data.model.id },
  id: data?.id,
  assistantMessageID: data?.assistantMessageID,
  name: data?.name,
  action: data?.action,
  source: data?.source && { id: data.source.id, messageID: data.source.messageID },
  requestID: data?.requestID,
})
// Only a form's `metadata` is copied: a tool's can hold the user's answers
// (https://github.com/anomalyco/opencode/blob/v2.6.6/packages/core/src/tool/plugin/question.ts#L109).
const allowlistedForm = (form: Form) => ({
  sessionID: form.sessionID,
  id: form.id,
  metadata: form.metadata && { kind: form.metadata.kind },
})

// Resolves once the shim exits or fails to start; never rejects.
const send = (payload: string) =>
  new Promise<void>((resolve) => {
    try {
      const child = spawn(HOOK_PATH, ["--source", "opencode"], {
        stdio: ["pipe", "ignore", "ignore"],
        windowsHide: true,
      })
      child.on("error", () => resolve())
      child.on("close", () => resolve())
      child.stdin?.on("error", () => {})
      child.stdin?.end(payload)
    } catch {
      resolve()
    }
  })

// A session's record, or nothing when it cannot be read: `ctx.session.get`'s
// endpoint answers `{ data: PublicSessionInfo }`
// (https://github.com/anomalyco/opencode/blob/v2.4.2/packages/protocol/src/groups/session.ts#L277-L280,
// https://github.com/anomalyco/opencode/blob/v2.4.2/packages/protocol/src/groups/session.ts#L48-L51),
// whose lone `data` the promise adapter unwraps
// (https://github.com/anomalyco/opencode/blob/v2.4.2/packages/plugin/src/promise/adapter.ts#L187-L198),
// so it returns the `Session.Info`
// (https://github.com/anomalyco/opencode/blob/v2.4.2/packages/schema/src/session.ts#L32-L63). A fork's
// row keeps its source in `fork_session_id` with `parent_id` null
// (https://github.com/anomalyco/opencode/blob/v2.4.2/packages/core/src/session/projector.ts#L167-L168),
// read back as `fork`, not `parentID`
// (https://github.com/anomalyco/opencode/blob/v2.4.2/packages/core/src/session/info.ts#L18-L25), so a fork
// stays a root.
const record = async (ctx: Plugin.Context, sessionID: SessionRecord["id"]): Promise<Partial<SessionRecord>> => {
  try {
    return (await ctx.session.get({ sessionID })) ?? {}
  } catch {
    return {}
  }
}

export default {
  id: "pixtuoid",
  setup(ctx) {
    const controller = new AbortController()
    let inFlight = 0
    let lastActivity = 0
    // Each session's open execution, by its start's durable seq. A settle
    // carries its own seq, so it is stamped with its start's: the turn it
    // ends. One execution runs per session at a time
    // (`packages/core/src/session/run-coordinator.ts:6` at v2.2.0), and the
    // bus delivers in order, so a session's next settle is its start's. A
    // settle whose start this process never saw goes unstamped.
    const openTurns = new Map<SessionRecord["id"], number>()
    const turnOf = (event: Forwarded): number | undefined => {
      if (event.type === "session.execution.started") {
        const session = event.data.sessionID
        const seq = event.durable?.seq
        if (typeof seq !== "number") {
          openTurns.delete(session)
          return undefined
        }
        openTurns.set(session, seq)
        return seq
      }
      if (!settles(event)) return undefined
      const session = event.data.sessionID
      const seq = openTurns.get(session)
      openTurns.delete(session)
      return seq
    }
    // Not awaited: setup returns at once, and the loop's own awaits only pace
    // this subscription, whose queue is unbounded.
    void (async () => {
      try {
        for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
          if (!forwarded(event)) continue
          inFlight++
          try {
            const turn = turnOf(event)
            // A turn's start carries only `sessionID`; the session's record adds
            // the location, parent and model it registers with.
            const data =
              event.type === "session.execution.started"
                ? allowlisted({ ...(await record(ctx, event.data.sessionID)), ...event.data })
                : event.type === "form.created"
                  ? allowlistedForm(event.data.form)
                  : allowlisted(event.data)
            await send(
              JSON.stringify({
                type: event.type,
                location: event.location && { directory: event.location.directory },
                turn,
                data,
                // The opencode server's pid; the daemon's HookPidWatch ends a
                // sprite once the last such pid bound to it dies.
                _pid: process.pid,
              }),
            )
          } finally {
            inFlight--
            lastActivity = Date.now()
          }
        }
      } catch {
        // Best-effort: a failed stream must never surface in opencode.
      }
    })()
    return async () => {
      const start = Date.now()
      while (
        Date.now() - start < DRAIN_MS &&
        (inFlight > 0 || Date.now() - Math.max(lastActivity, start) < QUIET_MS)
      ) {
        await new Promise((resolve) => setTimeout(resolve, QUIET_MS))
      }
      controller.abort()
    }
  },
} satisfies Plugin.Plugin
