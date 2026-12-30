// A regex, not smol-toml: gen-readme runs on node builtins with no npm ci
// (`just gen-readme-check`).

/**
 * `key`'s string in `cargoToml`'s `table`. Scoped to that table so another's
 * line-anchored `version = "…"` can't be picked up.
 * @param {string} cargoToml
 * @param {string} table
 * @param {string} key a TOML bare key
 * @returns {string}
 */
export function tableField(cargoToml, table, key) {
  const header = RegExp.escape(`[${table}]`);
  const body = cargoToml.match(new RegExp(`${header}([\\s\\S]*?)(?:\\n\\[|$)`))?.[1] ?? '';
  const raw = body.match(new RegExp(`^${key}\\s*=\\s*"((?:[^"\\\\]|\\\\.)+)"`, 'm'))?.[1];
  if (!raw) throw new Error(`Cargo.toml: [${table}] has no ${key}`);
  return raw.replace(/\\(["\\])/g, '$1');
}

/**
 * @param {string} cargoToml the workspace's
 * @param {string} key a TOML bare key
 */
export function workspacePackageField(cargoToml, key) {
  return tableField(cargoToml, 'workspace.package', key);
}
