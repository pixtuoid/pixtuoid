import type { SourceStatus } from "./contract";

/** A `pixtuoid` command that changes a source. */
export type Change = "connect" | "disconnect";

/** The change to offer for `s`. No connect of a CLI this machine lacks: it fails where the CLI's own command
 *  installs the plugin, and pixtuoid's Sources panel offers none either. */
export function offeredChange(s: Pick<SourceStatus, "connected" | "cli_present">): Change | undefined {
  if (s.connected) return "disconnect";
  return s.cli_present ? "connect" : undefined;
}
