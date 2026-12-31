// Blocks a subagent's first stop; the stop of the turn it continued with goes through.
let input = "";
process.stdin.on("data", (chunk) => (input += chunk));
process.stdin.on("end", () => {
  const { agent_id, stop_hook_active } = JSON.parse(input);
  if (agent_id === "main" || stop_hook_active) process.exit(0);
  process.stderr.write("HERMETIC-STOP: read it again.");
  process.exit(2);
});
