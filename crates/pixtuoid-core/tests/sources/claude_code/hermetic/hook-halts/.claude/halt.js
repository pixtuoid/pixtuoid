// Stops Claude at a call, and at a prompt that asks for it.
let input = "";
process.stdin.on("data", (chunk) => (input += chunk));
process.stdin.on("end", () => {
  const { hook_event_name, prompt } = JSON.parse(input);
  if (hook_event_name === "PostToolUse" || prompt === "HERMETIC-HALT") {
    console.log(JSON.stringify({ continue: false, stopReason: "halted" }));
  }
});
