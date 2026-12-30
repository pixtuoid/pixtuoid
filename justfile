# Project task runner. The git hooks, ci*.yml and release.yml call these recipes
# rather than restating their commands, so a command changes in one place;
# `workspace-version` names the one exception.
#
# Recipes are grouped by intent (see `just --list`):
#   rust     — build, test and lint the repo (Rust, shell, workflows, Python, JS), plus the
#              on-demand e2e / capture / fixture recipes
#   site     — the Astro landing page under site/ (npm + the wasm build)
#   gen      — regenerate + check committed artifacts
#   release  — what release.yml builds: the cross builds, the notices they
#              ship, the version read; plus the Node gates (npm-check)
#   meta     — tooling setup, the local gate (preflight), the fixture
#              gates, and the gates' selftests

# One dialect on every platform: bash, strict. Git Bash is preinstalled on GHA
# windows runners, so every recipe stays single-sourced cross-platform
# (ci-tests.yml's windows jobs call recipes, never inline commands).
set shell := ["bash", "-euo", "pipefail", "-c"]

# Recipe arguments reach the shell as "$1".."$@", never as `{{ param }}`: an
# interpolated value is re-parsed as shell code, so a quote or `$(...)` in it
# runs.
set positional-arguments

# A Homebrew cargo ahead of the rustup proxy ignores rust-toolchain.toml and
# RUSTUP_TOOLCHAIN and ships only the host std: `--target` and nightly
# recipes die on E0463 or `-Z` (a0d18c03e).
# An empty CARGO_HOME reads as unset, which `env`'s default alone does not.
_cargo_home := env('CARGO_HOME', '')

# mise.toml's tools, ahead of ~/.cargo/bin (cargo resolves subcommands in PATH
# order, and stale copies sit there). Directories, not shims: a shim errors
# outside the repo, and the hermetic sandbox runs CLIs in temp dirs.
_mise_paths := shell('command -v mise >/dev/null || exit 0; MISE_OFFLINE=1 mise env --paths')
export PATH := (if _mise_paths == '' { '' } else { replace_regex(_mise_paths, '\r?\n', PATH_VAR_SEP) + PATH_VAR_SEP }) + (if _cargo_home == '' { home_directory() / '.cargo' } else { _cargo_home }) / 'bin' + PATH_VAR_SEP + env('PATH')

# ── variables ─────────────────────────────────────────────────────
# just evaluates these globally regardless of position; kept at the top so the
# file's config lives in one place.

# The published API surface: the ONLY two crates whose public API is a contract
# (the binary lib target is not). Single-sourced here so both gates over it —
# api-surface / api-surface-check — can't drift; a newly-published crate is
# added in ONE place. release-plz semver-checks every crate with a library, so
# release-plz.toml switches the check off for the binary's lib target.
PUBLISHED_CRATES := "pixtuoid-core pixtuoid-scene"

# The wasm the site ships, one per crate: `gen-wasm` builds them, `gen-wasm-check`
# caps each, and `hawk` leaves their wasm exports alone.
WASM_CRATES := "pixtuoid-web pixtuoid-web-music"

# Standalone shell FILES share one authority so formatting and lint coverage
# cannot drift. Shell embedded in YAML is a second population this cannot cover:
# workflow and composite-action `run:` blocks go to the org's workflow-lint in
# CI. Both are shellcheck-only — shfmt cannot rewrite a
# scalar in place — so adding a file here is not enough for embedded shell.
SHELL_SOURCES := "scripts/lib/*.sh .githooks/* policy/ci-observability/*.sh .clusterfuzzlite/*.sh"

# The projects that run their own checkers (site/AGENTS.md,
# integrations/AGENTS.md), as git pathspecs.
SELF_GATED := "':!:site/' ':!:integrations/'"

# The nightly the api-surface goldens are pinned to (rustdoc JSON is
# nightly-only), which `fuzz` and .clusterfuzzlite/build.sh build on too.
# Provisioned by `_nightly`, which also fails while it
# can't build what rust-toolchain.toml's release admits (`_toolchain-covers`);
# build.sh installs it itself, unchecked.
API_NIGHTLY := "nightly-2026-10-22"

# The rustdoc JSON `format_version` API_NIGHTLY writes, whose shape the
# api-surface leak check reads: it moves with API_NIGHTLY.
API_JSON_FORMAT := "61"

# The cargo-hawk `hawk` runs, and the exact rustc it links (its
# rust-toolchain.toml): hawk refuses any other, so a bump moves both, and the
# installer's hash with them.
HAWK_VERSION := "0.1.18"
HAWK_RUST := "1.100.0"
HAWK_INSTALLER_SHA256 := "90a1876f18ded618e96210c9a3097019af37bf5c229ade6cae3f9b9fd1fb6cc3"

# The non-linux triples `doc-check` renders, one per OS release.yml ships.
# rustdoc links nothing, so a triple's std is all it needs while no dependency on
# it builds C (`cargo doc` still runs build scripts).
DOC_TARGETS := "x86_64-pc-windows-msvc aarch64-apple-darwin"

# Every Python recipe runs through uv, on an interpreter requires-python admits,
# here in the project env with uv.lock's packages hash-checked (CI runs the same
# recipes); `--locked` fails on a lock pyproject.toml has outgrown instead of
# re-resolving.
UV_DEV := "uv run --locked --"

# A fresh env with none of uv.lock's packages, for a script whose consumer has
# none of them either (a workflow's bare python3, hermes's own env): importing
# one fails here, not there.
UV_STDLIB := "uv run --locked --isolated --no-default-groups --"

# The zone a test run reads the clock in, so a test anchored to its writer's
# zone fails on their machine, not first in CI (#1377). Its offset is neither
# UTC nor a whole hour, so epoch and local hours never coincide.
# pixtuoid-scene's unit tests read `localclock`'s.
TEST_TZ := "Asia/Kathmandu"

# List available recipes.
default:
    @just --list

# ── rust ──────────────────────────────────────────────────────────

# just gives its formatter no cross-version guarantee, and `setup-tools` installs
# the newest just, so a release that reformats fails this until `just --fmt`'s
# output lands.
[doc('Format check of the Rust and this justfile — fast, gates pre-commit')]
[group('rust')]
fmt-check:
    cargo fmt --all --check
    just --fmt --check

# Apply formatting in place.
[group('rust')]
fmt:
    cargo fmt --all
    just --fmt

# Pairs with the shellcheck house rule: shellcheck lints, shfmt formats. `-i 4`
# (4-space) matches the prevailing style; no `-ci` so case bodies stay
# un-indented as written.
[doc('Shell-format check over repository shell sources')]
[group('rust')]
shfmt-check:
    shfmt -i 4 -d {{ SHELL_SOURCES }}

[doc('Apply shfmt formatting in place over repository shell sources')]
[group('rust')]
shfmt-fix:
    shfmt -i 4 -w {{ SHELL_SOURCES }}

[doc('Run shellcheck over repository shell sources')]
[group('rust')]
shellcheck:
    shellcheck -x {{ SHELL_SOURCES }}

# action_behavior_test.sh runs the workflows' own shell against stubs, which no
# static contract can do.
[doc('Check the CI contracts actionlint and zizmor cannot see')]
[group('rust')]
ci-observability:
    bash policy/ci-observability/check.sh
    bash policy/ci-observability/action_behavior_test.sh

# An App or CLI reads what a released build wrote, so a change edits no sample
# its base holds at the same `VERSION`. CI's base is HEAD^1: a PR merge commit's
# first parent (path-changed's rule), or the commit a push follows.
[doc("Fail when a change that keeps remote::VERSION edits or deletes a wire sample its base holds, or adds a sample of a hello, reply, ask or answer kind its base's samples lack")]
[group('rust')]
wire-frozen:
    #!/usr/bin/env bash
    set -euo pipefail
    if [[ -n "${GITHUB_ACTIONS:-}" ]]; then base=HEAD^1; else base="$(git merge-base HEAD origin/main)"; fi
    remote=crates/pixtuoid-core/src/remote.rs
    version() { sed -n 's/^pub const VERSION: u32 = \([0-9][0-9]*\);$/\1/p'; }
    was="$(git show "$base:$remote" | version)"
    now="$(version <"$remote")"
    [[ -n "$was" && -n "$now" ]] ||
        { echo "no \`pub const VERSION: u32 = N;\` line in $remote at $base or in the tree" >&2; exit 1; }
    # A bump is the sanctioned break, new kinds included: the version gate
    # answers every peer across it.
    [[ "$was" == "$now" ]] || exit 0
    git diff --exit-code --diff-filter=a "$base" -- crates/pixtuoid-core/src/remote.golden.json fuzz/seeds/remote ||
        { echo "a wire break: bump remote::VERSION, which lets the golden and every sample change" >&2; exit 1; }
    # `remote`'s `closed()` names the kinds a version closes; a sample of a new one
    # would hide the break `remote`'s sample test reports.
    export LC_ALL=C
    kind() { jq -rRs 'fromjson? | objects | first(("hello", "reply", "ask", "answer") as $tag | select(.[$tag]) | "\($tag) \(.[$tag])")'; }
    held="$(git ls-tree --name-only "$base" -- fuzz/seeds/remote/ |
        while IFS= read -r f; do git show "$base:$f" | kind; done | sort -u)"
    added="$(git diff --name-only --diff-filter=A "$base" -- fuzz/seeds/remote |
        while IFS= read -r f; do kind <"$f"; done | sort -u)"
    new="$(comm -23 <(printf '%s\n' "$added") <(printf '%s\n' "$held"))"
    [[ -z "$new" ]] || { echo "a new hello, reply, ask or answer kind bumps remote::VERSION: $new" >&2; exit 1; }

[doc('Prove wire-frozen reds on an edited sample or an added one of a hello, reply, ask or answer kind its base lacks, pretty-printed too, passes one of a kind it holds and both under a VERSION bump, and reds on a VERSION it cannot read')]
[group('meta')]
wire-frozen-selftest:
    #!/usr/bin/env bash
    set -euo pipefail
    d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
    # A developer's signing or hooks would fail its commits for reasons not the gate's.
    export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
    seeds=fuzz/seeds/remote
    remote=crates/pixtuoid-core/src/remote.rs
    bumped='pub const VERSION: u32 = 3;'
    mkdir -p "$d/$seeds" "$d/crates/pixtuoid-core/src"
    printf 'pub const VERSION: u32 = 2;\n' >"$d/$remote"
    printf '{"v":2,"hello":"pair","code":"C","name":"N"}' >"$d/$seeds/hello"
    printf '{"v":2,"reply":"resumed"}' >"$d/$seeds/reply-resumed"
    g() { git -C "$d" -c user.name=selftest -c user.email=selftest@example.invalid "$@"; }
    g init -q
    g add -- crates "$seeds"
    g commit -qm base
    g tag base
    fail=0
    # Each case commits its path and text pairs onto the base, as CI's HEAD^1 reads a PR.
    expect() {
        local want=$1 got=0 paths=()
        shift
        g reset -q --hard base
        while (($#)); do
            printf '%s' "$2" >"$d/$1"
            paths+=("$1")
            shift 2
        done
        g add -- "${paths[@]}"
        g commit -qm case
        (cd "$d" && GITHUB_ACTIONS=1 just -f "{{ justfile() }}" -d "$d" wire-frozen) >/dev/null 2>&1 || got=1
        if [[ "$got" != "$want" ]]; then
            echo "wire-frozen-selftest: FAIL — committing ${paths[*]} exited $got, want $want" >&2
            fail=1
        fi
    }
    expect 0 README 'no sample'
    expect 1 "$seeds/ping" '{"v":2,"hello":"ping"}'
    expect 1 "$seeds/ping" $'{\n  "v": 2,\n  "hello": "ping"\n}\n'
    expect 0 "$seeds/hello-field" '{"v":2,"hello":"pair","code":"C","name":"N","field":1}'
    expect 1 "$seeds/reply-busy" '{"v":2,"reply":"busy"}'
    expect 1 "$seeds/reply-pair" '{"v":2,"reply":"pair"}'
    expect 0 "$seeds/reply-resumed-again" $'{\n  "v": 2,\n  "reply": "resumed"\n}\n'
    expect 1 "$seeds/ask-ping" '{"ask":"ping"}'
    expect 1 "$seeds/answer-busy" '{"answer":"busy"}'
    expect 1 "$seeds/hello" '{"v":3,"hello":"pair","code":"C","name":"N"}'
    expect 0 "$seeds/hello" '{"v":3,"hello":"pair","code":"C","name":"N"}' "$remote" "$bumped"
    expect 0 "$seeds/ping" '{"v":3,"hello":"ping"}' "$remote" "$bumped"
    expect 1 "$seeds/hello" '{"v":3,"hello":"pair","code":"C","name":"N"}' "$remote" "$bumped // reshaped"
    [[ "$fail" -eq 0 ]] || exit 1
    echo "wire-frozen-selftest: OK (a new hello, reply, ask or answer kind reds, pretty-printed too, and so does a reply named like a held hello or an edited sample; a held kind passes; a VERSION bump passes an edit and a new kind; an unreadable VERSION reds)"

# Link + anchor check (lychee) over the tree's markdown, hidden dirs included
# (lychee skips them by default) and .gitignore respected: every relative link
# must resolve and every `#anchor` exist. `--offline`, so external-URL decay is
# not gated (it's flaky on the PR path).
[doc('Offline link + anchor check (lychee) over the repo markdown — no network, .gitignore-aware')]
[group('rust')]
links:
    # Source CSS uses Vite package specifiers; its module graph belongs to the
    # site build, while this gate owns documentation links and anchors. The
    # README links this repo absolutely (gen-readme.mjs's RAW says why), so
    # those links are remapped onto this tree to stay checked.
    lychee --offline --include-fragments --extensions md --hidden \
        --remap '^https://github\.com/pixtuoid/pixtuoid/blob/HEAD/ file://{{ replace(justfile_directory(), ' ', '%20') }}/' \
        --remap '^https://raw\.githubusercontent\.com/pixtuoid/pixtuoid/HEAD/ file://{{ replace(justfile_directory(), ' ', '%20') }}/' .

[doc('Lint and format-check the Python (ruff)')]
[group('rust')]
ruff:
    ruff check
    ruff format --check

# Every tracked Python file, so none escapes an `include`. UV_DEV's env
# resolves the scripts' imports.
[doc('Type-check the Python (pyright, as pyproject.toml configures it)')]
[group('rust')]
pyright: (_npm ".")
    git ls-files -z -- '*.py' '*.pyi' {{ SELF_GATED }} | xargs -0 {{ UV_DEV }} node_modules/.bin/pyright

[doc('Type-check the JavaScript (tsc --checkJs, as tsconfig.json configures it)')]
[group('rust')]
tsc: (_npm ".")
    node_modules/.bin/tsc -p tsconfig.json

# What each checker reads, by its own account: tsc's program, the files `pyright`
# is handed and SHELL_SOURCES as the shell expands it for shellcheck. tsc lists
# the plugins' project without its hosts' types installed, then exits 1.
[doc('Fail on a tracked JS/TS, Python or shell source no checker reads')]
[group('rust')]
lang-census: (_npm ".")
    #!/usr/bin/env bash
    set -euo pipefail
    export LC_ALL=C
    interpreter='^#!.*[/[:space:]](node|python[0-9.]*|sh|bash)$'
    read_by=$(
        {
            for project in tsconfig.json crates/pixtuoid/src/install; do
                { node_modules/.bin/tsc -p "$project" --listFilesOnly || true; } | grep "^$PWD/" | cut -c "$((${#PWD} + 2))-"
            done
            git ls-files -- '*.py' '*.pyi' {{ SELF_GATED }}
            printf '%s\n' {{ SHELL_SOURCES }}
        } | sort -u
    )
    unread=$(
        git ls-files -z -- {{ SELF_GATED }} | while IFS= read -r -d '' f; do
            case ${f##*/} in
                (*.py | *.pyi | *.js | *.mjs | *.cjs | *.ts | *.mts | *.cts | *.sh) ;;
                (*.*) continue ;;
                (*)
                    [[ -f $f && ! -L $f ]] || continue
                    shebang=$(head -n 1 "$f")
                    [[ $shebang =~ $interpreter ]] || continue
                    ;;
            esac
            printf '%s\n' "$f"
        done | sort | comm -23 - <(printf '%s\n' "$read_by")
    )
    if [[ -n $unread ]]; then
        echo "no checker reads these: give an extensionless script its extension, else name it in a tsconfig.json include or SHELL_SOURCES" >&2
        printf '%s\n' "$unread" >&2
        exit 1
    fi

# Each host's own published types at its `verified_version`, the one pin, on top
# of the committed runtime types: an install too heavy for `lint`, so CI's
# hygiene job runs it when an input changes.
[doc("Type-check each shipped plugin against its host's own published API")]
[group('rust')]
plugin-types: (_npm ".") (_npm "crates/pixtuoid/src/install")
    #!/usr/bin/env bash
    set -euo pipefail
    read -ra hosts <<<"$(cargo run -q -p pixtuoid-core --example bump -- plugin-types | tr '\n' ' ')"
    npm install --prefix crates/pixtuoid/src/install --no-save --no-audit --no-fund "${hosts[@]}"
    node_modules/.bin/tsc -p crates/pixtuoid/src/install

# An install older than its lockfile is redone; `dir`'s .npmrc fails it on any
# install script its `allowScripts` hasn't reviewed.
[private]
_npm dir:
    @[ "$1/node_modules/.package-lock.json" -nt "$1/package-lock.json" ] || npm ci --prefix "$1" --no-audit --no-fund

# Clippy across the workspace, warnings denied.
[group('rust')]
clippy:
    cargo clippy --workspace --all-targets -- -D warnings

# Unused-dependency check.
[group('rust')]
machete:
    cargo machete

# An overnight RustSec advisory must not block a push of unchanged code.
[doc('License + supply-chain gate: bans, licenses, sources (advisories are deny-advisories)')]
[group('rust')]
deny:
    cargo deny check bans licenses sources

# Advisories judge the whole graph, so they run where their policy changes
# (in ci-lint) and on audit.yml's schedule; a PR's new crates are ci-lint's
# dependency review's.
[doc('RustSec advisory gate over the whole dependency graph')]
[group('rust')]
deny-advisories:
    cargo deny check advisories

[doc('Architecture invariant #1: pixtuoid-core + pixtuoid-scene depend only on the crates deny-arch.toml lists')]
[group('rust')]
arch:
    #!/usr/bin/env bash
    set -euo pipefail
    # The crate boundary already makes this a COMPILER fact; the allowlist pins
    # it at the dep-tree level too (a transitive pull-in via a feature would slip
    # past the boundary), and a crate nobody listed fails instead of passing
    # unseen, as a denylist's omission does. deny-arch.toml says how it sees
    # every feature and target, the point a bare `cargo tree` misses.
    cargo deny --config deny-arch.toml check bans
    # An empty `allow` permits everything, and windows-sys, core's cfg(windows)
    # dependency, proves the graph spans targets: the same list minus it must fail.
    trimmed="$(mktemp)"
    trap 'rm -f "$trimmed"' EXIT
    grep -v '^    "windows-sys",$' deny-arch.toml >"$trimmed"
    if out="$(cargo deny --config "$trimmed" check bans 2>&1)" || ! grep -Fq "crate 'windows-sys = " <<<"$out"; then
        echo "ARCH SELFTEST: deny-arch.toml without windows-sys did not fail on windows-sys"; exit 1
    fi
    echo "arch: pixtuoid-core + pixtuoid-scene depend only on deny-arch.toml's crates"

# Fast, independent checks in parallel, for the pre-push hook and for ci-lint.
[group('rust')]
lint: (_npm ".")
    #!/usr/bin/env bash
    set -euo pipefail
    # Per-check logs; dump only the failures so a green run stays quiet.
    tmp="$(mktemp -d)"; trap 'rm -rf "$tmp"' EXIT
    run() { local n="$1"; shift; if "$@" >"$tmp/$n.log" 2>&1; then printf '  \033[32m✓ %s\033[0m\n' "$n"; else printf '  \033[31m✗ %s\033[0m\n' "$n"; cat "$tmp/$n.log"; return 1; fi; }
    pids=(); fail=0
    run fmt     just fmt-check          & pids+=($!)
    run genart  just gen-art-check       & pids+=($!)
    run genbanner just gen-banner-check  & pids+=($!)
    run machete just machete            & pids+=($!)
    run deny    just deny                & pids+=($!)
    run arch    just arch                & pids+=($!)
    run ceiling just toolchain-ceiling   & pids+=($!)
    run shfmt   just shfmt-check         & pids+=($!)
    run shell   just shellcheck           & pids+=($!)
    run ci-obs  just ci-observability     & pids+=($!)
    run wire    just wire-frozen          & pids+=($!)
    run wireself just wire-frozen-selftest & pids+=($!)
    run links   just links               & pids+=($!)
    run ruff    just ruff                & pids+=($!)
    run pyright just pyright             & pids+=($!)
    run tsc     just tsc                 & pids+=($!)
    run census  just lang-census         & pids+=($!)
    run hookscrub just hook-scrub-selftest  & pids+=($!)
    run starhist just star-history-selftest & pids+=($!)
    run bmcbtn  just bmc-button-selftest  & pids+=($!)
    run hmplugin just hermes-plugin-selftest & pids+=($!)
    run fixpii  just fixture-pii          & pids+=($!)
    run piiself just fixture-pii-selftest & pids+=($!)
    for p in "${pids[@]}"; do wait "$p" || fail=1; done
    [[ $fail -eq 0 ]]

# The regen recipes call it too. No plain `cargo test` fallback: its shared
# process and nextest's per-test processes pass different suites (#1104's omp
# hang showed under only one), so a fallback runs a suite CI never ran. The
# recipe adds no `--workspace`, which would override a caller's `-p`; a caller
# meaning every member passes it.
[doc('Run the tests under cargo-nextest; forwards args (e.g. -p <crate> <filter>)')]
[group('rust')]
test *args:
    @TZ={{ TEST_TZ }} cargo nextest run "$@"

# The filter forwards to every target, and one matching nothing in a target is
# not an error: `just bench 360` runs every 360x240 case.
[doc('Render-path and routing criterion benchmarks; forwards a filter')]
[group('rust')]
bench *args:
    cargo bench -p pixtuoid-scene --bench render_frame --bench routing -- "$@"
    cargo bench -p pixtuoid --no-default-features --bench render_tiles -- "$@"

[doc('Frame pacing through the real TUI painter per protocol: frame time, budget overruns, interval jitter, bytes per frame')]
[group('rust')]
bench-pacing:
    cargo run --release -p pixtuoid --example pacing -- target/pacing/report.json

# Local only, never CI: a shared runner's wall clock is too noisy for a frame
# budget. `--live` runs in this terminal, the only run a real parser sees.
[doc('The fluency gate: the release binary through a transition into a storm (or dusk); fail when frames shown past their interval pass HITCH_RATE_MS_PER_S in scripts/pace-check.py')]
[group('rust')]
pace-check *args:
    cargo build --release -p pixtuoid --bins --example pacing
    {{ UV_DEV }} python3 scripts/pace-check.py "$@"

# Catches code that silently only builds, or is only used, with `native` or
# `audio` on. `--no-dev-deps` builds no test, so scene's no-default tests
# lint and run on their own. This is also CI's only run of the layout sweeps
# that coverage skips.
[doc('Feature-powerset clippy — every feature subset compiles warning-free; scene no-default tests pass')]
[group('rust')]
hack:
    #!/usr/bin/env bash
    set -euo pipefail
    cargo hack --feature-powerset --no-dev-deps clippy --workspace -- -D warnings
    cargo clippy -p pixtuoid-scene --no-default-features --all-targets -- -D warnings
    just test -p pixtuoid-scene --no-default-features

# It catches cfg(windows)-only compile and lint errors locally; a string path
# assert still fails only in `windows-test`. `serve` stays out: ring's build
# script can't find the target's C headers.
[doc('Cross-lint the workspace for x86_64-pc-windows-msvc via clippy, from any host (no linking)')]
[group('rust')]
check-windows: (_targets "x86_64-pc-windows-msvc")
    cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc --no-default-features --features pixtuoid/audio -- -D warnings

# The other-unix arms compile on none of the OSes release.yml ships, so only this
# builds them. No default features: `audio`'s `alsa-sys` build script can't probe
# a cross target, and ring's, behind `serve`, can't find its C headers.
[doc('Cross-lint the workspace for x86_64-unknown-freebsd, the stand-in for every other unix (no linking)')]
[group('rust')]
check-other-unix: (_targets "x86_64-unknown-freebsd")
    cargo clippy --workspace --all-targets --target x86_64-unknown-freebsd --no-default-features -- -D warnings

# Reproduce release-plz's semver verdict LOCALLY. Not a gate and not in CI:
# release-plz runs cargo-semver-checks itself on the release PR and RAISES the
# bump when it finds a break, so this exists only so a human can see the same
# answer before dispatching. Needs network for the baseline crates, and
# cargo-semver-checks on PATH.
[doc("Reproduce release-plz's semver verdict for the published crates (local, not a gate)")]
[group('rust')]
semver:
    cargo semver-checks $(printf -- '--package %s ' {{ PUBLISHED_CRATES }})

# Public-API surface snapshot for the PUBLISHED libraries. COMPLEMENTS
# release-plz's own semver check: that answers "is the release bump enough?" on
# the release PR, this shows *what* changed as a reviewable golden diff at
# review time. Goldens live in `api/<crate>.txt` —
# `cargo public-api -s` output (`-s` omits blanket-impl noise like
# `Into`/`Receiver`; auto-derived `Clone`/`Serialize`/… STAY, since
# adding/removing a derive IS a public-API change). cargo-public-api takes one
# crate per call, so a golden file is regenerated per crate. rustdoc JSON is
# nightly-only, so it PINS `API_NIGHTLY`. `check` diffs instead of writing; CI
# runs it as `api-surface-check`. Either mode fails on a public item that names
# a type rustdoc stripped (`#[doc(hidden)]`, private): such an item is public
# while the type it names is not, so the golden never lists that type's
# change.
[doc('Regenerate the api/<crate>.txt public-API goldens (cargo-public-api + pinned nightly); `check` diffs them')]
[group('rust')]
api-surface mode="": _api-toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    mode="$1"
    case "$mode" in
    "") out=api ;;
    check) out=$(mktemp -d); trap 'rm -rf "$out"' EXIT ;;
    *) echo "usage: just api-surface [check]" >&2; exit 2 ;;
    esac
    fail=0
    docs="$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/doc"
    jsons=()
    for crate in {{ PUBLISHED_CRATES }}; do
        RUSTUP_TOOLCHAIN={{ API_NIGHTLY }} cargo public-api -p "$crate" -s > "$out/$crate.txt"
        if [ "$out" != api ] && ! diff -u "api/$crate.txt" "$out/$crate.txt"; then
            echo "error: public API of $crate drifted from api/$crate.txt — run 'just api-surface' and commit the update" >&2
            fail=1
        fi
        json="$docs/${crate//-/_}.json"
        if ! jq -e --argjson v {{ API_JSON_FORMAT }} '.format_version == $v' "$json" >/dev/null; then
            echo "error: $json is not rustdoc JSON format {{ API_JSON_FORMAT }}; move API_JSON_FORMAT with API_NIGHTLY" >&2
            exit 1
        fi
        jsons+=("$json")
    done
    leaks="$(jq -r -s -f policy/ci-observability/api-leaks.jq "${jsons[@]}")"
    if [ -n "$leaks" ]; then
        echo "error: a public item names an item outside the published API; make that item public or hide the one naming it:" >&2
        echo "$leaks" >&2
        fail=1
    fi
    exit "$fail"

[doc("Fail if a published crate's public API drifted from the api/ goldens (CI-only)")]
[group('rust')]
api-surface-check: (api-surface "check")

# Both halves of the goldens' reproducibility contract: the pinned nightly, and
# refuse a cargo-public-api other than mise.toml's: until `mise install` provides
# a new pin, PATH's next copy (a stale `$CARGO_HOME/bin` one) runs instead.
[private]
_api-toolchain: _nightly
    #!/usr/bin/env bash
    set -euo pipefail
    have="$(cargo public-api --version | awk '{print $NF}')"
    want="$(yq -e -p toml -oy '.tools["cargo:cargo-public-api"]' mise.toml)"
    if [ "$have" != "$want" ]; then
        echo "error: cargo-public-api $have on PATH, goldens need mise.toml's $want (mise install)" >&2
        exit 1
    fi

# Self-provision the pinned nightly if it isn't already installed, and refuse
# one older than rust-toolchain.toml's release. The minimal profile carries
# rustdoc (bundled with rustc), all cargo-public-api needs.
[private]
_nightly:
    #!/usr/bin/env bash
    set -euo pipefail
    rustup toolchain list | grep -q '{{ API_NIGHTLY }}' || {
        echo "installing {{ API_NIGHTLY }}…" >&2
        rustup toolchain install {{ API_NIGHTLY }} --profile minimal
    }
    just _toolchain-covers "$(rustup run {{ API_NIGHTLY }} rustc --version | cut -d' ' -f2)" API_NIGHTLY

# The web crates' `pub` surface is the wasm exports the site's JS calls,
# outside the workspace: hawk's `--exclude-crate` case.
[doc("Fail on a needless `pub` cargo-hawk can see (AGENTS.md's Visibility says which; the merge tier gates on it); forwards args, e.g. --fix")]
[group('rust')]
hawk *args: _hawk-toolchain
    #!/usr/bin/env bash
    set -euo pipefail
    bin="$PWD/target/cargo-hawk-{{ HAWK_VERSION }}"
    if [ ! -x "$bin/cargo-hawk" ]; then
        installer="$(mktemp)"
        trap 'rm -f "$installer"' EXIT
        curl --proto '=https' --tlsv1.2 -fsSL -o "$installer" \
            "https://github.com/astral-sh/hawk/releases/download/{{ HAWK_VERSION }}/cargo-hawk-installer.sh"
        # The installer pins each archive's hash; this pins the installer.
        echo "{{ HAWK_INSTALLER_SHA256 }}  $installer" | shasum -a 256 -c - >/dev/null
        CARGO_HAWK_UNMANAGED_INSTALL="$bin" sh "$installer" >&2
    fi
    # The `-A`: AGENTS.md's Visibility rule stops at `pub(crate)`, never private.
    PATH="$bin:$PATH" cargo +{{ HAWK_RUST }} hawk check --target-dir target/hawk \
        $(printf -- '--exclude-crate %s ' {{ replace(WASM_CRATES, "-", "_") }}) -D warnings -A hawk::unnecessary_restricted_visibility "$@"

[private]
_hawk-toolchain:
    #!/usr/bin/env bash
    set -euo pipefail
    rustup toolchain list | grep -q '^{{ HAWK_RUST }}-' \
        || rustup toolchain install {{ HAWK_RUST }} --profile minimal --no-self-update >&2

# Dependabot moves rust-toolchain.toml alone, while hawk builds on HAWK_RUST, so
# this fails that bump's PR instead of a later one leaning on the new release.
[doc("Fail when rust-toolchain.toml pins a newer Rust minor than HAWK_RUST's")]
[group('rust')]
toolchain-ceiling: (_toolchain-covers HAWK_RUST "HAWK_RUST")

# A dependency or API the pin admits must still build on `version`'s rustc.
# Minors, not patches: a point release carries only accepted stable backports
# (https://forge.rust-lang.org/release/backporting.html#stable-backporting-in-rust-langrust).
# A `1.N.0-nightly` is built before 1.N branches to beta, so it lacks 1.N's later
# stabilizations and covers only older minors
# (https://forge.rust-lang.org/release/process.html#bump-the-stable-version-number-friday-the-week-before).
[private]
_toolchain-covers version name:
    #!/usr/bin/env bash
    set -euo pipefail
    pin="$(sed -n 's/^channel *= *"\(.*\)"$/\1/p' rust-toolchain.toml)"
    [[ "$pin" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] \
        || { echo "error: rust-toolchain.toml's channel '$pin' is not an exact release" >&2; exit 1; }
    awk -v pin="$pin" -v have="{{ version }}" 'BEGIN { split(pin, p, "."); split(have, h, "."); n = have ~ /-nightly/; exit !(p[1] + 0 < h[1] + 0 || (p[1] + 0 == h[1] + 0 && (n ? p[2] + 0 < h[2] + 0 : p[2] + 0 <= h[2] + 0))) }' \
        || { echo "error: rust-toolchain.toml pins $pin, a newer Rust minor than {{ name }}'s rustc {{ version }} covers: move {{ name }} with it" >&2; exit 1; }

# Doc-rendering gate: (1) rustdoc's lints, which rustc doesn't run
# (https://doc.rust-lang.org/1.100.0/rustdoc/lints.html), each warning an error.
# A dead link still goes unseen on:
# - an item that itself carries `#[doc(hidden)]`, with all it holds, unless it is
#   a module, a field or a variant; and a `use` of an item that carries it
#   (https://github.com/rust-lang/rust/blob/1.100.1/src/librustdoc/passes/strip_hidden.rs#L88-L180)
# - an `impl` whose type, trait or trait argument is hidden, by itself or by its
#   module, as in pixtuoid-core's `harness`
#   (https://github.com/rust-lang/rust/blob/1.100.1/src/librustdoc/passes/stripper.rs#L238-L260)
# By default rustdoc documents only what is publicly reachable
# (https://doc.rust-lang.org/1.100.0/rustdoc/command-line-arguments.html#--document-private-items-show-items-that-are-not-public),
# so a private item's dead link would go unseen; a public doc's link to a
# private item still fails here
# (https://doc.rust-lang.org/1.100.0/rustdoc/lints.html#private_intra_doc_links).
# The passes span the `pixtuoid` bin, the examples, pixtuoid-core's `harness`,
# which no default feature turns on, and each `DOC_TARGETS` triple, whose `cfg`
# arms the host pass compiles out (`cfg(target_os = "linux")` arms render only in
# CI); (2) the doctests, which nextest doesn't run (https://nexte.st/docs/running/).
[doc('Doc gate: cargo doc (private items, bin, examples, core harness, DOC_TARGETS) with -D warnings + the doctests nextest skips (CI-only)')]
[group('rust')]
doc-check: (_targets DOC_TARGETS)
    #!/usr/bin/env bash
    set -euo pipefail
    doc() { RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items "$@"; }
    host="$(rustc -vV | sed -n 's/^host: //p')"
    for target in "" {{ DOC_TARGETS }}; do
        [ "$target" = "$host" ] && continue # the "" pass already rendered it
        # The `pixtuoid` bin shares its lib's name, so the workspace pass skips it
        # (https://doc.rust-lang.org/1.100.0/cargo/commands/cargo-doc.html#target-selection;
        # cargo still warns the two share one output path:
        # https://github.com/rust-lang/cargo/issues/6313).
        # Cross passes leave `serve` out, as the cross-lints do.
        doc -p pixtuoid --bin pixtuoid ${target:+--target "$target" --no-default-features --features audio}
        doc --workspace ${target:+--target "$target" --no-default-features --features pixtuoid/audio}
    done
    doc --workspace --examples
    doc -p pixtuoid-core --features harness
    cargo test --doc --workspace

[private]
_targets +targets:
    rustup target add {{ targets }}

[doc('Coverage — ci-tests.yml runs it on every tier and uploads it from the merge tier up (needs llvm-cov + nextest)')]
[group('rust')]
coverage *args:
    TZ={{ TEST_TZ }} cargo llvm-cov nextest --workspace --codecov --output-path codecov.json --profile ci "$@"

# Injects bugs into the CHANGED lines and checks the tests catch them — the
# "do your assertions have TEETH?" dimension that
# line/region coverage can't see (a covered-but-toothless assertion). DIFF-scoped
# (`--in-diff` vs `$MUTANTS_BASE`, default origin/main) so cost scales with the
# change, not the whole tree; reads `.cargo/mutants.toml` (nextest + the
# untestable/timing exclusions). ADVISORY — a surviving
# mutant is a hint to strengthen a test, not a merge gate. Run on a
# reducer/decoder/layout PR; forwards args (e.g. `just mutants --list`). Needs
# cargo-mutants + nextest.
[doc('Mutation-test the diff vs origin/main (cargo-mutants --in-diff) — advisory')]
[group('rust')]
mutants *args:
    #!/usr/bin/env bash
    set -euo pipefail
    base="${MUTANTS_BASE:-origin/main}"
    mkdir -p target
    git diff "$base...HEAD" > target/mutants.diff
    # Gate on the MUTANT COUNT, not on `.rs` changes. cargo-mutants has no
    # --error-on-zero and exits 0 having tested nothing when the diff yields no
    # mutants — a vacuous green reading as "teeth verified". A `.rs`-changes
    # check is NOT sufficient: a diff of test files plus `exclude_globs` entries
    # yields zero mutants and passes it. `--list` enumerates without running
    # (sub-second), so the pre-check is cheap.
    listed=$(cargo mutants --in-diff target/mutants.diff --list)
    if [ -z "$listed" ]; then
        echo "error: the diff vs $base yields ZERO mutants — nothing would be tested." >&2
        echo "  Either there are no .rs changes, or every changed .rs is test code" >&2
        echo "  or excluded by .cargo/mutants.toml (exclude_globs OR exclude_re —" >&2
        echo "  the latter can empty a file's mutants function by function)." >&2
        echo "  Run from a branch touching mutable production Rust, or set MUTANTS_BASE." >&2
        exit 1
    fi
    TZ={{ TEST_TZ }} cargo mutants --in-diff target/mutants.diff "$@"

[doc('Fuzz `target` (hook, transcript, remote), or replay a crash file — advisory')]
[group('rust')]
fuzz target *args: _nightly
    cp Cargo.lock fuzz/Cargo.lock
    cargo +{{ API_NIGHTLY }} fuzz run "$@"

[doc('Strip every committed fixture of what no decoder reads, in place (local, unbilled)')]
[group('rust')]
restrip-fixtures:
    cargo run --release -q -p pixtuoid-core --example capture_fixture -- --strip-corpus

# The corpus census, every transcript-bearing source in one pass — the drift half
# of the pair: fixtures catch a decode regression, real bytes catch the wire
# changing under us. Roster and roots both come from the registry.
[doc('Census every transcript-bearing source against its real local corpus')]
[group('rust')]
corpus-all:
    #!/usr/bin/env bash
    set -uo pipefail
    cc=target/release/examples/corpus_check
    cargo build --release -q --example corpus_check -p pixtuoid || exit 2
    # Read the roster BEFORE the loop: as a process substitution its exit status
    # is unobservable, so a roster that dies would feed an empty loop and the
    # census would report "everything clean" having censused nothing.
    roster="$("$cc" --roster)" || { echo "corpus_check --roster failed" >&2; exit 2; }
    [ -n "$roster" ] || { echo "roster listed no transcript sources" >&2; exit 2; }
    rc=0
    uncovered=()
    while read -r id; do
        echo "── $id"
        "$cc" "$id"
        # 3 is "no corpus on this host" — never ran that CLI here. It is NOT a
        # defect, and it must not read as covered either, so it is reported apart
        # from both.
        case $? in
        0) ;;
        3) uncovered+=("$id") ;;
        *) rc=1 ;;
        esac
    done <<<"$roster"
    if [ ${#uncovered[@]} -gt 0 ]; then
        echo "NOT COVERED (no local corpus): ${uncovered[*]}"
    fi
    exit "$rc"

# N REAL `openclaw gateway run` processes, each in its own throwaway
# OPENCLAW_HOME on its own port, feeding one headless pixtuoid: one
# `openclaw@<port>` row per gateway, instance-local death, and OpenClaw's OWN
# `plugins list` confirming our plugin loads. Zero model calls, zero account
# footprint, but it needs a real `openclaw` on PATH. Ports are forwarded
# (default: the script's `PORTS`).
[doc('Multi-gateway live-e2e against the REAL openclaw CLI (needs `just build --release`)')]
[group('rust')]
openclaw-multi-e2e *ports:
    scripts/lib/tier-openclaw-multi.sh "$@"

# Two builds: one would unify the examples' `harness` feature into the binary
# under test.
[doc('Build what `just hermetic` runs, and run no CLI')]
[group('rust')]
hermetic-build:
    cargo build --release -q -p pixtuoid -p pixtuoid-hook
    cargo build --release -q -p pixtuoid-core --example hermetic --example capture_fixture --example bump --example tui_drive

[doc('Run each profiled agent CLI against a scripted model (aimock) and judge what pixtuoid made of it')]
[group('rust')]
hermetic *args: hermetic-build
    cargo run --release -q -p pixtuoid-core --example hermetic -- "$@"

# The nightly's bump leg: snapshots rewritten for the re-recorded fixtures.
[doc('Re-record a source at a release, moving its pin, and write the bump as a patch')]
[group('rust')]
hermetic-bump source release out: (hermetic "--cli" release "--record" source)
    TZ={{ TEST_TZ }} INSTA_UPDATE=always INSTA_FORCE_PASS=1 cargo test -q -p pixtuoid-core --test sources
    cargo run --release -q -p pixtuoid-core --example bump -- patch "$1" "$3"

# Compile the workspace; extra args are forwarded:
#   just build                                # debug
#   just build --release                      # release
[doc('Compile the workspace; forwards args (e.g. --release --bins --examples)')]
[group('rust')]
build *args:
    cargo build --workspace "$@"

# ── site ──────────────────────────────────────────────────────────
# The Astro landing page — a Node project under site/, checked by
# .github/workflows/site.yml. See site/README.md.

[doc('Install the site npm deps + the e2e browser (run once per clone)')]
[group('site')]
site-setup:
    npm --prefix site ci
    npx --prefix site playwright install chromium chromium-headless-shell

# The site's config asserts each demo the manifests name exists, and they are
# gitignored; a look change re-renders with `just gen-media --only site`.
[doc('Render site/public/demos when absent or its manifests changed')]
[group('site')]
site-demos:
    #!/usr/bin/env bash
    set -eu
    stamp=target/site-demos.inputs
    want=$(cat scripts/media.json scripts/gen-media.py site/src/themes.json site/src/weather.json | shasum | cut -d' ' -f1)
    # The rendered listing rides in the stamp, so a lost or half-written demo
    # re-renders instead of passing on the inputs alone.
    have() { find site/public/demos -type f -exec cksum {} + 2>/dev/null | sort | shasum | cut -d' ' -f1; }
    [ "$(cat "$stamp" 2>/dev/null)" = "$want $(have)" ] && exit 0
    {{ UV_DEV }} python3 scripts/gen-media.py --only site
    mkdir -p target && echo "$want $(have)" > "$stamp"

[doc('Site dev server with HMR → http://localhost:4321/ (foreground; agents: site-dev-bg)')]
[group('site')]
site-dev: site-demos
    npm --prefix site run dev

# Agent-facing dev-server lifecycle (Astro's `--background`): the daemon has no
# stdin/TTY tie, so it survives the launching shell — the foreground `astro dev`
# quits on stdin EOF, which killed agent-driven servers between commands.
# Readiness = the DEV-ONLY /_astro/status health endpoint (preview 404s it);
# the astro bin is called directly like playwright.config.ts does (same cwd, no
# npm wrapper layer). NOTE: dev and preview share port 4321 — stop the daemon
# (site-dev-stop) before `just site-e2e`, or its webServer spawn fails loud.
[doc('Dev server as a background daemon (survives stdin EOF) — waits on /_astro/status; stop: just site-dev-stop')]
[group('site')]
site-dev-bg: site-demos
    #!/usr/bin/env bash
    set -eu
    cd site
    node node_modules/astro/bin/astro.mjs dev --background
    tries=60 step=0.5
    for _ in $(seq 1 "$tries"); do
        if curl -fsS -m 2 http://localhost:4321/_astro/status >/dev/null 2>&1; then
            echo "ready → http://localhost:4321/  (logs: cd site && npx astro dev logs --follow)"
            exit 0
        fi
        sleep "$step"
    done
    echo "site-dev-bg: daemon started but /_astro/status not ready after $tries polls, ${step}s apart" >&2
    exit 1

[doc('Stop the background dev server (astro dev stop; no-op if none is running)')]
[group('site')]
site-dev-stop:
    cd site && node node_modules/astro/bin/astro.mjs dev stop

[doc('Site static tier: `npm run verify` (site/package.json owns the steps; site CI adds e2e + lighthouse)')]
[group('site')]
site-check: site-demos
    npm --prefix site run verify

[doc('Auto-format the site')]
[group('site')]
site-fmt:
    npm --prefix site run format

[doc('E2E smoke suite vs the PRODUCTION build (astro preview) — the runtime-contract gate')]
[group('site')]
site-e2e: gen-wasm site-demos
    #!/usr/bin/env bash
    set -eu
    cd site
    export GH_STARS_E2E=1
    npm run build
    npx playwright test

# ── gen ───────────────────────────────────────────────────────────
# Regenerate the committed artifacts that derive from a single source of truth,
# and check the committed copies (each `*-check` header says against what).

# No gen-media: media renders from main in media-regen.yml, never in a PR.
[doc('Regenerate what a look-changing PR commits (sprites + banner + icons + README sections + cutaway golden)')]
[group('gen')]
gen: gen-art gen-banner gen-icons gen-readme gen-cutaway-golden

[doc("Regenerate the bundled pack's generated sprites (every @Nx variant + the 1x pieces it owns) from scripts/gen-art.py")]
[group('gen')]
gen-art:
    {{ UV_DEV }} python3 scripts/gen-art.py crates/pixtuoid-scene/sprites/default

[doc('Fail if a committed generated sprite differs from what scripts/gen-art.py draws')]
[group('gen')]
gen-art-check:
    {{ UV_DEV }} python3 scripts/gen-art.py --selftest
    {{ UV_DEV }} python3 scripts/gen-art.py --check crates/pixtuoid-scene/sprites/default

# After gen-art: the golden is the pack's art as the office draws it.
[doc("Regenerate the README's banner: its art golden from the pack, then docs/images/banner/ from scripts/gen-banner.py")]
[group('gen')]
gen-banner:
    SNAPSHOTS=overwrite just test -p pixtuoid-scene --lib the_readme_banner_art_is_the_office_s_own
    {{ UV_DEV }} python3 scripts/gen-banner.py docs/images/banner

# The golden's own drift is a test.
[doc('Fail if the committed README banner differs from what scripts/gen-banner.py draws')]
[group('gen')]
gen-banner-check:
    {{ UV_DEV }} python3 scripts/gen-banner.py --selftest
    {{ UV_DEV }} python3 scripts/gen-banner.py --check docs/images/banner

# Not in `gen`: it downloads its pinned fonts.
[doc("Regenerate Fusion Pixel 8px + its licenses for the scene (crates/pixtuoid-scene/fonts/) and the site (site/src/assets/fonts/) from scripts/gen-fonts.py")]
[group('gen')]
gen-fonts:
    {{ UV_DEV }} python3 scripts/gen-fonts.py

[doc("Sync README's generated blocks from site/src/*.json, its images from scripts/media.json + docs/images, its links from Cargo.toml homepage and its tagline from Cargo.toml description")]
[group('gen')]
gen-readme:
    node scripts/gen-readme.mjs

# Regenerate the --json contract chain after changing `SourceStatus` or
# `OutcomeRow`: re-emit their JSON Schemas from the Rust serde types, then
# regenerate the Raycast TS types from them. The freshness gates (the
# `*_schema_matches_the_committed_contract` golden tests in `just test`, and
# the raycast CI's `gen:contract` diff) FAIL until you run this — so the Rust
# producer and the TS consumer can't hand-drift. Needs raycast deps installed
# (`npm --prefix integrations/raycast ci`).
[doc('Regenerate the --json contract: the SourceStatus + OutcomeRow JSON Schemas (Rust) + the Raycast TS types')]
[group('gen')]
gen-contract:
    SNAPSHOTS=overwrite just test -p pixtuoid --lib schema_matches_the_committed_contract
    npm --prefix integrations/raycast run gen:contract

[doc("Regenerate the cutaway's pinned-frame digests (crates/pixtuoid-scene/src/cutaway/canvas.golden)")]
[group('gen')]
gen-cutaway-golden:
    SNAPSHOTS=overwrite just test -p pixtuoid-scene --lib the_canvas_paints_the_pinned_frames

# Pure node:builtins — no npm ci.
[doc('Fail if the committed README drifted from site data (features/sources/install.json), scripts/media.json or Cargo.toml homepage or description')]
[group('gen')]
gen-readme-check:
    node scripts/gen-readme.mjs --check

# Args are forwarded; scripts/gen-media.py's docstring owns the jobs, flags and
# toolchain.
[doc('Regenerate docs/images/ + site/public/demos/ from scripts/media.json')]
[group('gen')]
gen-media *args:
    {{ UV_DEV }} python3 scripts/gen-media.py "$@"

[doc("Regenerate the site's and the README's pix icons from the bundled sprite-pack palette")]
[group('gen')]
gen-icons:
    {{ UV_DEV }} python3 scripts/gen-pix-icons.py

# The output is gitignored; CI builds it through .github/actions/gen-wasm.
[doc("Build the site's wasm crates + JS glue into site/public/wasm/")]
[group('site')]
gen-wasm: (_targets "wasm32-unknown-unknown")
    #!/usr/bin/env bash
    set -eu
    cargo build $(printf -- '-p %s ' {{ WASM_CRATES }}) --target wasm32-unknown-unknown --profile wasm-release
    # The CLI must share the crate's schema version
    # (https://github.com/wasm-bindgen/wasm-bindgen/blob/0.2.129/crates/shared/src/lib.rs#L13-L16),
    # so mise runs the CLI release of Cargo.lock's version.
    bindgen=github:wasm-bindgen/wasm-bindgen
    version="$(yq -e -p toml -oy '.package[] | select(.name == "wasm-bindgen") | .version' Cargo.lock)"
    for lib in {{ replace(WASM_CRATES, "-", "_") }}; do
        # CI's setup-tools action (pixtuoid/.github) writes mise's tool
        # allowlist to the job's env, which drops even a tool named on the
        # command line
        # (https://github.com/jdx/mise/blob/v2026.12.6/src/toolset/tool_request_set.rs#L185-L207).
        MISE_ENABLE_TOOLS="$bindgen" mise exec "$bindgen@$version" -- \
            wasm-bindgen --target web --out-dir site/public/wasm \
            "target/wasm32-unknown-unknown/wasm-release/$lib.wasm"
        wasm-opt -Oz -o "site/public/wasm/${lib}_bg.wasm" "site/public/wasm/${lib}_bg.wasm"
    done

# Bloat gate for each wasm the site ships: a silent size regression (a dep
# pulling in formatting machinery, an accidental debug build) fails loudly. The
# cap is on the GZIPPED size, the wire cost; raw is REPORTED, never gated. The
# office's cap is growth budget for the scene the hero runs, not a margin over
# today's payload, so a regression shows as the printed gap shrinking, not as a
# red.
[doc('Fail if a built wasm is missing or over its gzipped size cap')]
[group('site')]
gen-wasm-check:
    #!/usr/bin/env bash
    set -euo pipefail
    for lib in {{ replace(WASM_CRATES, "-", "_") }}; do
        W="site/public/wasm/${lib}_bg.wasm"
        # Not tuned to the last KB: this measures gzip locally while the CDN does its
        # own.
        case "$lib" in
            # Fetched by the office's worker, whose requests Lighthouse's simulation drops (@paulirish/trace_engine
            # 0.0.67, models/trace/lantern/graph/PageDependencyGraph.js:56-58): this cap alone gates it.
            pixtuoid_web) CAP=655360 ;;
            # Fetched on the first ♩ click, which Lighthouse never makes: this cap alone gates it.
            pixtuoid_web_music) CAP=131072 ;;
            *) echo "no size cap for $lib"; exit 1 ;;
        esac
        WIRE=$(gzip -9 -c "$W" | wc -c | tr -d ' ')
        RAW=$(wc -c < "$W" | tr -d ' ')
        test "$WIRE" -le "$CAP" || { echo "$W gzips to $WIRE bytes (> $CAP cap) — investigate the bloat"; exit 1; }
        # Report the headroom, don't just pass silently. A ratchet you can only read
        # at the moment it breaks gives no warning that it is about to — and a prose
        # estimate of the size drifts unnoticed precisely because every run is green.
        # Raw rides along with its RATIO, not bare: a bare byte count has nothing to
        # be read against. The ratio does — it is gzipped-over-raw, so RISING means
        # new poorly-compressible code and falling means new sprite text.
        echo "$lib $WIRE / $CAP bytes gzipped ($((WIRE * 100 / CAP))% of cap, $(((CAP - WIRE) / 1024)) KB headroom; $RAW raw, compressing to $((WIRE * 100 / RAW))%)"
    done

[doc('Fail if anything `just gen` writes has drifted')]
[group('gen')]
gen-check: compare-selftest gen-readme-check gen-art-check gen-banner-check gen-icons-check

# The icons also land in the site's committed assets and change only with their
# source, so their drift stays a gate.
[doc('Fail if a committed pix icon differs from what gen-pix-icons draws')]
[group('gen')]
gen-icons-check:
    #!/usr/bin/env bash
    set -eu
    {{ UV_DEV }} python3 scripts/gen-pix-icons.py --selftest
    {{ UV_DEV }} python3 scripts/gen-pix-icons.py --check

# scripts/gen-media.py's docstring says what `--check` compares. The README's
# media only: the site's demos are rendered in CI and never committed. On a PR
# a drift here is evidence for REVIEW.md's Render and look, not a gate; main's
# land through media-regen.yml.
[doc("Diff the README's committed media against what gen-media renders")]
[group('gen')]
gen-media-check:
    #!/usr/bin/env bash
    set -eu
    {{ UV_DEV }} python3 scripts/gen-media.py --check --only docs

# ── release ───────────────────────────────────────────────────────

# packaging-build/action.yml keeps its own just-free parse of the same line —
# that composite deliberately never installs just (see ci-builds.yml).
[doc("Print the workspace version — release.yml's tag check and release-plz.yml's tag assertion read it")]
[group('release')]
workspace-version:
    @grep -m1 '^version' Cargo.toml | cut -d'"' -f2

[doc('Cross-compile a release for ONE target triple (release.yml build matrix)')]
[group('release')]
build-target target:
    cargo build --release -p pixtuoid -p pixtuoid-hook --target "$1"

# Globbed, not listed, so a font embedded later ships its notice too: a font's
# notice is any .txt under the `fonts/` beside it.
[doc("Copy LICENSE and the licenses of the fonts, crates (`crate-licenses`' file for the target) and Rust std inside the binary into a release archive's DIR")]
[group('release')]
stage-notices dir crates:
    #!/usr/bin/env bash
    set -euo pipefail
    cp LICENSE "$1/"
    find crates/*/fonts -name '*.txt' | while IFS= read -r notice; do
        dest="$1/licenses/${notice#crates/}"
        mkdir -p "$(dirname "$dest")"
        cp "$notice" "$dest"
    done
    cp "$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html" "$1/licenses/rust-std.html"
    cp "$2" "$1/licenses/crates.txt"

[doc("Write the licenses of the crates inside each release target's binary to DIR/<target>.txt; compiles nothing")]
[group('release')]
crate-licenses dir:
    #!/usr/bin/env bash
    set -euo pipefail
    # release.yml runs it, and a GitHub release that isn't immutable can change under
    # its version
    # (https://docs.github.com/en/code-security/concepts/supply-chain-security/immutable-releases).
    if [[ "$(uname -sm)" == "Linux x86_64" ]]; then
        echo "e902609296601f873c08ca912acea0c37b375128ea3940eb307a76080afb8211  $(command -v cargo-about)" | sha256sum -c -
    fi
    mkdir -p "$1"
    targets=$(yq -e '.jobs.build.strategy.matrix.include[].target' .github/workflows/release.yml)
    config=$(mktemp)
    trap 'rm -f "$config"' EXIT
    yq ea -p toml -o toml '
        (select(fi == 1) | .licenses | {"accepted": .allow})
        * select(fi == 0)
        * (select(fi == 1) | .licenses.exceptions
            | map({"key": .crate, "value": {"accepted": .allow}}) | from_entries)
    ' about.toml deny.toml >"$config"
    cargo fetch --locked
    for target in $targets; do
        crates="$1/$target.txt"
        # `--frozen`, so that no license text comes from the network
        # (https://github.com/EmbarkStudios/cargo-about/blob/0.9.3/docs/src/cli/generate/README.md#--offline).
        cargo-about generate --frozen --fail --manifest-path crates/pixtuoid/Cargo.toml \
            --config "$config" --target "$target" -o "$crates" about.hbs

        # Those are pixtuoid's crates, so one that only pixtuoid-hook uses would be
        # missing without a word.
        shipped=$(cargo tree --frozen -p pixtuoid -p pixtuoid-hook --target "$target" \
            -e normal,no-proc-macro --prefix none --no-dedupe -f '{p}' |
            awk 'NF == 2 { print $1, substr($2, 2) }' | sort -u)
        listed=$(sed -nE 's/^- ([^ ]+ [^ ]+).*/\1/p' "$crates" | sort -u)
        missing=$(comm -23 <(echo "$shipped") <(echo "$listed"))
        if [[ -n "$missing" ]]; then
            printf 'no license text for:\n%s\n' "$missing" >&2
            exit 1
        fi

        # `--fail` lets a file cargo-about doesn't recognize pass, and the license's
        # blank form then stands in for that file's copyright line
        # (https://github.com/EmbarkStudios/cargo-about/blob/0.9.3/src/generate.rs#L141-L146).
        awk '/^====/ { crates = "" } /^- / { crates = crates $2 "-" $3 "\n" }
            /<year>/ { printf "%s", crates }' "$crates" | while IFS= read -r crate; do
            if compgen -G "${CARGO_HOME:-$HOME/.cargo}/registry/src/*/$crate/LICEN*" >&2; then
                echo "$crate packs that file, but its text isn't used: add it to about.toml" >&2
                exit 1
            fi
        done
    done

# The npm packages' tests, their only run before a tag-push, the check on each
# manifest's `overrides`, and every JS plugin's selftest, which executes it
# against `plugin-contract.json`; a selftest is found by its name, the one the
# census pairs with its plugin.
[doc('Node tests: the npm generator and launcher, npm `overrides`, and every JS plugin selftest (CI)')]
[group('release')]
npm-check: (_npm ".")
    node --test 'npm/*.test.mjs' 'scripts/*.test.mjs'

# ── meta ──────────────────────────────────────────────────────────

# The local gate `.githooks/pre-push` runs: lint + clippy, fast over warm build
# caches. Tests are CI's: in the hook, every worktree's push re-ran the whole
# suite on one shared machine. `full` adds the feature powerset and the tests,
# built with linux-test's features; CI runs more recipes than these.
[doc('Local gate: lint → clippy; `full` = lint → clippy → hack → test')]
[group('meta')]
preflight mode="":
    #!/usr/bin/env bash
    set -euo pipefail
    mode="$1"
    case "$mode" in
    "") just lint && just clippy ;;
    full) just lint && just clippy && just hack && just test ;;
    *) echo "usage: just preflight [full]" >&2; exit 2 ;;
    esac

[doc('Install the dev tools the checks + recipes need (idempotent)')]
[group('meta')]
setup-tools:
    #!/usr/bin/env bash
    set -euo pipefail
    # Activate the local pre-push gate (dormant by default in a fresh clone, so CI
    # would otherwise be the only gate), first so a failed install below cannot
    # skip it. CI runs every gate itself, so a skipped local hook still meets
    # them at merge.
    git config core.hooksPath .githooks
    # The rust-analyzer component powers the editor / AI-agent LSP (go-to-def,
    # find-references — the tool the "change all N keying sites in lockstep"
    # invariants depend on). rust-toolchain.toml pins only rustfmt+clippy, so
    # without this the `~/.cargo/bin/rust-analyzer` rustup shim errors with
    # "Unknown binary" and the LSP silently degrades to grep. Idempotent, and
    # ahead of the install for the hook path's reason.
    rustup component add rust-analyzer
    mise install

# The pixel comparator is the primitive under `gen-check` and
# `gen-media-check`; an always-green comparator reports success for any render
# at all.
[doc('Self-test the pixel comparator that gen-check and gen-media-check ride on')]
[group('meta')]
compare-selftest:
    #!/usr/bin/env bash
    set -eu
    {{ UV_DEV }} python3 scripts/compare-screenshots.py --selftest

[doc("Self-test the git env scrub of the pre-push hook")]
[group('meta')]
hook-scrub-selftest:
    bash scripts/lib/hook-scrub-selftest.sh

# The chart's copied office colours are pinned from Rust: scene's `tests/readme_chart_palette.rs`.
[doc("Self-test the README star-chart renderer")]
[group('meta')]
star-history-selftest:
    {{ UV_STDLIB }} python3 scripts/star-history.py --selftest

# The README's Buy Me a Coffee button: count parsing, pack sprites, layout.
[doc("Self-test the README Buy Me a Coffee button renderer")]
[group('meta')]
bmc-button-selftest:
    {{ UV_STDLIB }} python3 scripts/bmc-button.py --selftest

# The bundled Hermes plugin, driven as hermes's loader drives it and held to
# `plugin-contract.json`, like the JS plugins' selftests in `npm-check`.
[doc("Self-test the Hermes plugin's runtime contract")]
[group('meta')]
hermes-plugin-selftest:
    {{ UV_STDLIB }} python3 scripts/hermes-plugin.test.py

# The recorder refuses a capture carrying its own identity, but that check runs
# ONCE, on the capturer's terminal. This re-scans what is actually COMMITTED, so
# a fixture added by hand, edited later, or captured before the check existed is
# covered too. gitleaks, not a hand-rolled scanner: `.gitleaks.toml` says why.
[doc("Scan the committed fixture tree for secrets and the recorder's identity")]
[group('meta')]
fixture-pii:
    #!/usr/bin/env bash
    set -euo pipefail
    # TWO passes, and the split is load-bearing: the credential sweep wants
    # gitleaks' default allowlist (which waives filesystem-shaped strings), and
    # the identity rules are destroyed by it — a global allowlist outranks a
    # rule-scoped one. `.gitleaks-identity.toml` carries the proof.
    tree=crates/pixtuoid-core/tests/sources
    gitleaks dir "$tree" -c .gitleaks.toml          --no-banner --redact
    gitleaks dir "$tree" -c .gitleaks-identity.toml --no-banner --redact

# Prove both configs can FAIL, and that neither fires on the paths a fixture or a
# CI-path assertion legitimately carries. The direction that matters is "must
# fire": an identity rule moved into `.gitleaks.toml` is silently waived there by
# the default global allowlist, and `fixture-pii` would still exit 0 — the exact
# half-dead state this pair was split to prevent. Credential probes are assembled
# at RUNTIME so no token-shaped literal is ever committed.
[doc('Prove the fixture-pii configs red on a leak and green on a legitimate path')]
[group('meta')]
fixture-pii-selftest:
    #!/usr/bin/env bash
    set -euo pipefail
    d=$(mktemp -d); trap 'rm -rf "$d"' EXIT
    mkdir -p "$d/probe" "$d/quiet"
    # ONE probe per file, and the assertion is the exact SET of files each config
    # reports — not "did it find something". A config whose rules are half dead
    # still fires on its surviving rule, so an aggregate check greens on the very
    # state this exists to catch.
    printf '/home/alice\n'          > "$d/probe/identity-home.txt"
    printf '/Users/bob/notes.txt\n' > "$d/probe/identity-users.txt"
    # A username that STARTS with a placeholder token, and the Windows separator:
    # the two shapes a looser rule admits.
    printf '/Users/dev-ops\n'  > "$d/probe/identity-prefix.txt"
    printf 'C:\\Users\\bob\n'  > "$d/probe/identity-win.txt"
    printf -- '--Users-carol-Desktop-proj--\n' > "$d/probe/identity-dashed.txt"
    printf 'mcp__internal_tracker\n' > "$d/probe/identity-mcp.txt"
    printf '/private/var/folders/zz/zyxvpxvq6csfxvn_n0000000000000/T/.tmpAbC123\n' \
        > "$d/probe/identity-usertemp.txt"
    printf '{"user_email":"a.person@gmail.com"}\n' > "$d/probe/identity-email.txt"
    # The one identity class with no shape of its own — reachable only under the
    # label a CLI renders it beneath.
    printf 'Git user: Ada Lovelace\n' > "$d/probe/identity-gituser.txt"
    printf '{"authorization":"Bearer %s"}\n' "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9x" \
        > "$d/probe/identity-bearer.txt"
    # Assembled, and deliberately NOT `AKIAIOSFODNN7EXAMPLE` — gitleaks' default
    # allowlist waives AWS's own documentation key, so that one proves nothing.
    printf 'aws_key = "AKIA%s"\n' "QYZ3K7RFVD2NMXWB" > "$d/probe/cred-aws.txt"
    # A real secret wearing a wire identifier's PREFIX: an unanchored wire-id
    # allowlist waives it by substring.
    printf '{"api_key":"msg_%s"}\n' "Xq7RvN2bK9wLpT4mZs8cHf1jY6dQ3aGe0uVi5nBr" > "$d/probe/cred-disguised.txt"
    # The RESIDUAL, pinned so it is visible rather than assumed closed: a secret
    # that lands INSIDE the wire-id allowlist's own length window (`.gitleaks.toml`) still rides the
    # allowlist. Any shape-based waiver admits a secret wearing that shape; what
    # stops this class is `no_identity_key_holds_a_value`, which reads the
    # committed bytes.
    printf '{"api_key":"msg_%s"}\n' "Kd8sQm2zXv6bTn4wRj9c" > "$d/quiet/cred-residual.txt"
    printf '/Users/dev/x\n/home/runner/work\n/home/ubuntu\n/home/linuxbrew\n/Users/Shared\nmcp__exampleThing\nC:\\Users\\Me\n/Users/dev.\n' \
        > "$d/quiet/identity.txt"
    printf -- '--private-tmp-pixtuoid-capture-proj--\n--Users-dev-proj--\n-home-runner-work\n' \
        > "$d/quiet/identity-dashed.txt"
    printf 'dev@example.com\nbot@users.noreply.github.com\nx@localhost\n' > "$d/quiet/email.txt"
    printf 'Git user: dev\nGit user: runner\nGit user: ubuntu\n' > "$d/quiet/identity-gituser.txt"
    printf 'Bearer short\n' > "$d/quiet/bearer.txt"
    printf 'msg_%s\n%s\n' "0123456789abcdefghij" "20260815_120000_a1b2c3" > "$d/quiet/cred.txt"
    fired() {
        gitleaks dir "$2" -c "$1" --no-banner --redact --exit-code 0 --log-level error \
            --report-format json --report-path "$d/out.json" >/dev/null
        jq -r '[.[].File | split("/") | last] | unique | join(",")' "$d/out.json"
    }
    fail=0
    for spec in ".gitleaks.toml=cred-aws.txt,cred-disguised.txt" \
                ".gitleaks-identity.toml=identity-bearer.txt,identity-dashed.txt,identity-email.txt,identity-gituser.txt,identity-home.txt,identity-mcp.txt,identity-prefix.txt,identity-users.txt,identity-usertemp.txt,identity-win.txt"; do
        cfg=${spec%%=*}; want=${spec#*=}
        got=$(fired "$cfg" "$d/probe")
        if [ "$got" != "$want" ]; then
            echo "fixture-pii-selftest: FAIL — $cfg reported [$got], want [$want]" >&2
            fail=1
        fi
        got=$(fired "$cfg" "$d/quiet")
        if [ -n "$got" ]; then
            echo "fixture-pii-selftest: FAIL — $cfg fired on legitimate paths [$got]" >&2
            fail=1
        fi
    done
    [ "$fail" -eq 0 ] || exit 1
    echo "fixture-pii-selftest: OK (each rule reds on its own probe, green on legitimate paths)"
