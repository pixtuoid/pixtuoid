import type { SourceStatus } from "./contract";

/** A `pixtuoid` command that changes a source. */
export type Change = "connect" | "disconnect";

/** The change to offer for `s`. No connect of a CLI pixtuoid doesn't detect, as in its Sources panel: one that
 *  registers pixtuoid's plugin through its own command fails without that command. */
export function offeredChange(s: Pick<SourceStatus, "connected" | "cli_present">): Change | undefined {
  if (s.connected) return "disconnect";
  return s.cli_present ? "connect" : undefined;
}
