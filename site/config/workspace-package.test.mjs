import { strict as assert } from 'node:assert';
import test from 'node:test';
import { tableField, workspacePackageField } from './workspace-package.mjs';

const TOML = `[workspace]
members = ["crates/*"]

[workspace.dependencies]
version = "0.0.0-dependency"

[workspace.package]
version      = "1.2.3"
homepage     = "https://example.dev"

[profile.release]
version = "9.9.9-profile"
`;

test("reads a key from [workspace.package], not another table's line-anchored copy", () => {
  assert.equal(workspacePackageField(TOML, 'version'), '1.2.3');
  assert.equal(workspacePackageField(TOML, 'homepage'), 'https://example.dev');
  assert.equal(tableField(TOML, 'profile.release', 'version'), '9.9.9-profile');
});

test('a key the table lacks fails, naming the key', () => {
  assert.throws(() => workspacePackageField(TOML, 'repository'), /repository/);
  assert.throws(() => tableField(TOML, 'package', 'version'), /\[package\].*version/);
});

test('an escaped quote or backslash in a value is read as the character it stands for', () => {
  const toml = '[workspace.package]\ndescription = "A \\"cozy\\" office, C:\\\\ and all"\n';
  assert.equal(workspacePackageField(toml, 'description'), 'A "cozy" office, C:\\ and all');
});
