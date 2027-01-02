// Refuses the session's first prompt, after long enough for a sample of the registry.
const { mkdirSync } = require("fs");
try {
  mkdirSync(`${__dirname}/refused`);
} catch {
  process.exit(0);
}
setTimeout(() => {
  process.stderr.write("HERMETIC-REFUSED");
  process.exit(2);
}, 500);
