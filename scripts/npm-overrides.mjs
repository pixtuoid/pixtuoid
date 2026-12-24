// Fails on an `overrides` entry that lifts no dependent past its own range, or
// holds one below it. npm applies an entry for as long as it stands, so one
// whose reason is gone goes on pinning, and `npm audit` can't see it.

import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { gtr, ltr } from "semver";

/** @typedef {Partial<Record<"dependencies" | "optionalDependencies" | "peerDependencies", Record<string, string>>> & { version: string }} Package */

/** @param {string} file */
const readJson = (file) => JSON.parse(readFileSync(file, "utf8"));

/**
 * What is wrong with one entry, if anything.
 * @param {string} name
 * @param {unknown} spec
 * @param {[string, Package][]} packages
 */
function verdict(name, spec, packages) {
  if (typeof spec !== "string") return "is nested, which this check doesn't read";
  const installed = packages.filter(([at]) => at.endsWith(`node_modules/${name}`)).map(([, { version }]) => version);
  const ranges = packages.flatMap(([at, pkg]) => {
    const range = { ...pkg.peerDependencies, ...pkg.optionalDependencies, ...pkg.dependencies }[name];
    return range ? [{ at, range }] : [];
  });
  const held = ranges.find(({ range }) => installed.some((version) => ltr(version, range)));
  if (held) return `holds ${held.at} on ${installed.join(", ")}, below the ${held.range} it asks for`;
  const lifts = ranges.some(({ range }) => installed.some((version) => gtr(version, range)));
  return lifts ? null : "lifts no dependent past the range it asks for: delete it";
}

const manifests = execFileSync("git", ["ls-files", "-z", "--", ":(glob)**/package.json"], { encoding: "utf8" });
for (const manifest of manifests.split("\0").filter(Boolean)) {
  const overrides = Object.entries(readJson(manifest).overrides ?? {});
  if (overrides.length === 0) continue;
  /** @type {[string, Package][]} */
  const packages = Object.entries(readJson(join(dirname(manifest), "package-lock.json")).packages);
  for (const [name, spec] of overrides) {
    const problem = verdict(name, spec, packages);
    if (!problem) continue;
    console.error(`${manifest}: the \`${name}\` override ${problem}`);
    process.exitCode = 1;
  }
}
