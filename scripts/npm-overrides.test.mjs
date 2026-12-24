// An `overrides` entry earns its place by lifting a dependent past the range it
// asks for. npm installs the entry's version whatever its dependents ask for
// (https://docs.npmjs.com/cli/v12/configuring-npm/package-json#overrides), so
// one whose reason is gone goes on pinning.

import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import test from "node:test";
import { gtr, ltr } from "semver";

/** @typedef {Partial<Record<"dependencies" | "optionalDependencies" | "peerDependencies", Record<string, string>>> & { version: string }} Package */

/**
 * What is wrong with one entry, given its lockfile's `packages`.
 * @param {string} name
 * @param {unknown} spec
 * @param {[string, Package][]} packages
 */
function problem(name, spec, packages) {
  if (typeof spec !== "string" || name.lastIndexOf("@") > 0) return "is nested or keyed by a version, which this check doesn't read";
  const installed = packages.filter(([at]) => at.endsWith(`node_modules/${name}`)).map(([, { version }]) => version);
  const asks = packages.flatMap(([at, pkg]) => {
    const range = { ...pkg.peerDependencies, ...pkg.optionalDependencies, ...pkg.dependencies }[name];
    return range ? [{ at, range }] : [];
  });
  const held = asks.find(({ range }) => installed.some((version) => ltr(version, range)));
  if (held) return `holds ${held.at} on ${installed.join(", ")}, below the ${held.range} it asks for`;
  const lifts = asks.some(({ range }) => installed.some((version) => gtr(version, range)));
  return lifts ? null : "lifts no dependent past the range it asks for: delete it";
}

/**
 * A lockfile with `dep` at 8.1.0, and a dependent asking for it at each range.
 * @param {string[]} ranges
 * @returns {[string, Package][]}
 */
const lock = (...ranges) => [
  ["node_modules/dep", { version: "8.1.0" }],
  ...ranges.map((range, i) => /** @type {[string, Package]} */ ([`node_modules/user${i}`, { version: "1.0.0", dependencies: { dep: range } }])),
];

test("an entry that lifts one dependent, inside another's range, stays", () => {
  assert.equal(problem("dep", "^8.1.0", lock("^7.0.0", "^8.0.0")), null);
});

test("an entry that lifts one dependent and holds another fails", () => {
  assert.match(problem("dep", "^8.1.0", lock("^7.0.0", "^9.0.0")) ?? "", /^holds node_modules\/user1 on 8\.1\.0, below the \^9\.0\.0/);
});

test("an entry inside every dependent's range fails", () => {
  assert.match(problem("dep", "^8.1.0", lock("^8.0.0")) ?? "", /^lifts no dependent/);
});

test("an entry of a form this check doesn't read fails", () => {
  assert.match(problem("dep", { user0: "^8.1.0" }, lock("^7.0.0")) ?? "", /doesn't read/);
  assert.match(problem("dep@^7", "^8.1.0", lock("^7.0.0")) ?? "", /doesn't read/);
});

test("a scoped name's leading @ keys no version", () => {
  /** @type {[string, Package][]} */
  const packages = [
    ["node_modules/@s/dep", { version: "8.1.0" }],
    ["node_modules/user", { version: "1.0.0", dependencies: { "@s/dep": "^7.0.0" } }],
  ];
  assert.equal(problem("@s/dep", "^8.1.0", packages), null);
  assert.match(problem("@s/dep@^7", "^8.1.0", packages) ?? "", /doesn't read/);
});

for (const field of ["dependencies", "optionalDependencies", "peerDependencies"]) {
  test(`a dependent asking through ${field} counts`, () => {
    const packages = lock("^7.0.0");
    packages.push(["node_modules/last", { version: "1.0.0", [field]: { dep: "^9.0.0" } }]);
    assert.match(problem("dep", "^8.1.0", packages) ?? "", /^holds node_modules\/last/);
  });
}

/** @param {string} file */
const readJson = (file) => JSON.parse(readFileSync(file, "utf8"));

const manifests = execFileSync("git", ["ls-files", "-z", "--", ":(glob)**/package.json"], { encoding: "utf8" });
for (const manifest of manifests.split("\0").filter(Boolean)) {
  for (const [name, spec] of Object.entries(readJson(manifest).overrides ?? {})) {
    test(`${manifest}: ${name}`, () => {
      assert.equal(problem(name, spec, Object.entries(readJson(join(dirname(manifest), "package-lock.json")).packages)), null);
    });
  }
}
