# npm distribution

Ships pixtuoid's prebuilt binaries via `npm i -g pixtuoid`, using the
**`optionalDependencies` + per-platform-packages** pattern (esbuild / Biome /
git-cliff). No `postinstall`, no download-on-install, `--ignore-scripts`-safe.

## How it works

```
npm i -g pixtuoid
  └─ pixtuoid (launcher, pure JS — installs on each os/cpu a TARGETS entry ships)
       optionalDependencies, one per generate.mjs TARGETS entry (npm installs
       ONLY the one matching os/cpu):
         @pixtuoid/cli-<os>-<cpu>     named by process.platform / process.arch
```

Each platform package is a **pure payload** (both native binaries, no `bin`).
The launcher exposes the two commands; its shims resolve the installed platform
package via `require.resolve` and exec the native binary:

- **`bin/pixtuoid.js`** — the TUI launcher. May print an error + exit non-zero if no
  prebuilt binary matches the host.
- **`bin/pixtuoid-hook.js`** — the hook shim. **ALWAYS exits 0, never writes stderr,
  never throws** (invariant #5: never block the agent). `pixtuoid connect`
  writes the native binary's path into the hook, so this one runs only for a hook that a
  release through 0.24.0 wrote on macOS, or behind Volta's shim.
- **`bin/resolve.js`** — the platform→package naming generate.mjs also uses + the `PIXTUOID_BINARY`
  dev/CI override + `become`, which takes the launcher out from in front of the binary.

## Files (committed)

| File | Role |
|---|---|
| `pixtuoid/package.json` | launcher manifest (`0.0.0` version placeholder; the version, the description, the homepage, the repository, the license, the `os`/`cpu` lists and the platform deps are stamped at publish) |
| `pixtuoid/bin/{pixtuoid.js,pixtuoid-hook.js,resolve.js}` | the two shims + what they share |
| `generate.mjs` | emits a `@pixtuoid/cli-*` package per TARGETS entry from prebuilt binaries + stamps the launcher |

The per-platform packages are **generated, not committed** (see `.gitignore`).

## Release flow (the `npm` job in `.github/workflows/release.yml`)

On a stable `v*` tag: download the `artifact-<target>` tarballs the build matrix
already produced → extract each target's binaries and notices → `node
generate.mjs --version X.Y.Z --artifacts <dir>` → `npm publish` the platform
packages first, the launcher last. The version is sourced from the git tag
(single source of truth) — never a separate `package.json`.
