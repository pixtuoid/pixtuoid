#!/usr/bin/env bash
set -euo pipefail

fail() {
    echo "ci-observability behavior test: $*" >&2
    exit 1
}

# The script of the one step the jq filter `$2` selects in the workflow or action
# `$1`, behind the flags GitHub runs it under: `bash -e` with no `shell:`,
# `bash -eo pipefail` with `shell: bash`
# (https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idstepsshell).
step_script() {
    yq -o=json '.' "$1" | jq -e -r --arg name "${3:-}" "[$2]"'
        | if length == 1 then .[0] else error("\(length) steps match") end
        | ({"null": "set -e", "bash": "set -eo pipefail"}["\(.shell)"] // error("unknown shell: \(.shell)"))
          + "\n" + (.run // error("the step runs nothing"))'
}
workflow_step_script() {
    # shellcheck disable=SC2016  # jq variables, not shell ones
    step_script "$1" '.defaults.run.shell as $all | .jobs[] | (.defaults.run.shell // $all) as $job
        | .steps[]? | select(.name == $name) | .shell //= $job' "$2" ||
        fail "$1 has no single step named \"$2\" to run"
}

test_dir="$(mktemp -d)"
trap 'rm -rf "$test_dir"' EXIT

fake_bin="$test_dir/bin"
mkdir -p "$fake_bin"

ci_files=(.github/workflows/*.yml .github/actions/*/action.y*ml)

# A `tools:` word that is no mise.toml key is dropped by MISE_ENABLE_TOOLS and
# installs nothing, so the job runs whatever the runner has, or fails late. A computed value would escape that
# check, and setup-tools writes it to GITHUB_ENV, so only setup-cargo-just's
# own forwarding of its input may carry an expression.
mise_keys="$(yq -p toml -o=json '.tools | keys | .[]' mise.toml | jq -r '.')" || fail "mise.toml has no [tools]"
tools_words=""
for f in "${ci_files[@]}"; do
    values="$(yq -o=json '.' "$f" | jq -r '.. | objects | select((.uses // "") | test("/setup-(tools@|cargo-just$)")) | (.with.tools // empty)')" ||
        fail "cannot read the tools: values of $f"
    while IFS= read -r value; do
        [[ -n "$value" ]] || continue
        # shellcheck disable=SC2016  # the literal GitHub expression syntax
        if [[ "$value" == *'${{'* ]]; then
            [[ "$f" == .github/actions/setup-cargo-just/action.yml && "$value" == '${{ inputs.tools }}' ]] ||
                fail "$f passes a computed tools: $value"
            continue
        fi
        tools_words+="${value// /$'\n'}"$'\n'
    done <<<"$values"
done
[[ -n "$tools_words" ]] || fail "no setup-tools/setup-cargo-just caller passes tools"
unknown_tools="$(comm -23 <(sort -u <<<"$tools_words") <(sort <<<"$mise_keys"))"
[[ -z "$unknown_tools" ]] || fail "tools: words that are no mise.toml [tools] key: $unknown_tools"
# A package an apt-install caller names but mise.toml lacks leaves a clone short
# of it. A computed list is skipped: site.yml's is Chromium's, for its e2e.
ci_packages="$(
    for f in "${ci_files[@]}"; do
        yq -o=json '.' "$f" | jq -r '.. | objects | select((.uses // "") | endswith("/apt-install")) | .with.packages | select(contains("${{") | not) | splits(" +")' ||
            exit 1
    done
)" || fail "cannot read CI's apt packages"
[[ -n "$ci_packages" ]] || fail "no apt-install caller names a package"
clone_packages="$(yq -p toml -o=json '.bootstrap.packages | keys | .[]' mise.toml | jq -r 'ltrimstr("apt:")')" || fail "mise.toml has no [bootstrap.packages]"
unlisted_packages="$(comm -23 <(sort -u <<<"$ci_packages") <(sort <<<"$clone_packages"))"
[[ -z "$unlisted_packages" ]] || fail "apt packages CI installs that mise.toml's [bootstrap.packages] lacks: $unlisted_packages"
# mise.toml needs `mise trust`, and the justfile reads `mise env` on every run,
# so without its `--yes` just fails in each fresh checkout. A clean env, since CI,
# a caller's own mise state and the machine's config can each trust it too
# (https://github.com/jdx/mise/blob/v2026.10.11/docs/security.md#configuration-trust).
just_untrusted() {
    mkdir -p "$test_dir/$1/home" "$test_dir/$1/etc" && cp mise.toml "$2" "$test_dir/$1/"
    (cd "$test_dir/$1" && env -i PATH="$PATH" HOME="$test_dir/$1/home" MISE_SYSTEM_CONFIG_DIR="$test_dir/$1/etc" just --justfile "${2##*/}" --evaluate _mise_paths >/dev/null 2>&1)
}
just_untrusted trusting justfile ||
    fail "just fails in a fresh checkout, whose mise.toml nobody has trusted"
sed 's/mise env --yes /mise env /' justfile >"$test_dir/asking.just"
! just_untrusted asking "$test_dir/asking.just" ||
    fail "the fresh-checkout probe passes a justfile without \`--yes\`, so it cannot fire"

# A mistyped hook phase would leave each new clone's git hooks off, and a later
# place, in the phase or out, would let a failed install skip them.
yq -e -p toml '.bootstrap.hooks.pre-packages[0] == "git config core.hooksPath .githooks"' mise.toml >/dev/null 2>&1 ||
    fail "\`mise bootstrap\` does not activate the git hooks before its installs"

# ── wait-gate.yml: both release paths wait for a gate of their own commit ──
wait_workflow=.github/workflows/wait-gate.yml
wait_step="Wait for the gate on this commit"
wait_script="$(workflow_step_script "$wait_workflow" "$wait_step")"
wait_env() { STEP_NAME="$wait_step" yq -e -r ".jobs[].steps[] | select(.name == strenv(STEP_NAME)) | .env.$1" "$wait_workflow"; }
[[ "$(wait_env CHECK_NAME)" == "\${{ inputs.check }}" ]] || fail "\"$wait_step\" waits for another check than its caller names"
[[ "$(yq -e -r '.jobs.gate.name + " " + .jobs.full-gate.name' .github/workflows/ci.yml)" == "ci-gate full-gate" ]] ||
    fail "ci.yml names its gates otherwise than the release workflows wait for them"
[[ "$(wait_env SHA)" == "\${{ github.sha }}" ]] || fail "\"$wait_step\" waits on another commit than its caller's"

# Each call answers the next of FAKE_CHECK_PAGES, the last one repeating, and
# logs its endpoint.
cat >"$fake_bin/gh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == api ]]
echo "$2" >>"$CHECK_CALLS.endpoints"
jq_expr="."
while (($#)); do
    [[ "$1" == --jq ]] && jq_expr="$2"
    shift
done
calls=$(($(cat "$CHECK_CALLS" 2>/dev/null || echo 0) + 1))
echo "$calls" >"$CHECK_CALLS"
page="$(sed -n "${calls}p" <<<"$FAKE_CHECK_PAGES")"
[[ -n "$page" ]] || page="$(tail -n 1 <<<"$FAKE_CHECK_PAGES")"
[[ "$page" != error ]] || exit 1
jq -r "$jq_expr" <<<"$page"
STUB
# A wait that never ends is cut off by its job timeout; here, by the fifth sleep.
cat >"$fake_bin/sleep" <<'STUB'
#!/usr/bin/env bash
n=$(($(cat "$CHECK_CALLS.sleeps" 2>/dev/null || echo 0) + 1))
echo "$n" >"$CHECK_CALLS.sleeps"
((n < 5))
STUB
chmod +x "$fake_bin/gh" "$fake_bin/sleep"

check_page() {
    jq -cn --arg app "$1" --arg status "$2" --arg conclusion "$3" \
        '{check_runs: [{app: {slug: $app}, status: $status, conclusion: (if $conclusion == "" then null else $conclusion end), started_at: "2026-10-01T00:00:00Z"}]}'
}
no_runs='{"check_runs":[]}'
assert_wait() {
    local expect="$1" label="$2" pages="$3"
    rm -f "$test_dir/check-calls" "$test_dir/check-calls.sleeps"
    if PATH="$fake_bin:$PATH" CHECK_CALLS="$test_dir/check-calls" CHECK_NAME=full-gate \
        FAKE_CHECK_PAGES="$pages" GH_TOKEN=test-token POLL_SECONDS=0 REPOSITORY=owner/repo SHA=abc1234 \
        bash -c "$wait_script" >/dev/null 2>&1; then
        [[ "$expect" == pass ]] || fail "the release wait passed $label"
    else
        [[ "$expect" == fail ]] || fail "the release wait failed $label"
    fi
}
assert_wait pass "a gate that passes after running" \
    "$no_runs"$'\n'"$(check_page github-actions in_progress "")"$'\n'"$(check_page github-actions completed success)"
assert_wait fail "an API failure" error
assert_wait fail "a failed gate" "$(check_page github-actions completed failure)"
assert_wait fail "a cancelled gate" "$(check_page github-actions completed cancelled)"
assert_wait fail "a skipped gate" "$(check_page github-actions completed skipped)"
assert_wait fail "another app's passing check of that name" "$(check_page impostor completed success)"

# ── release-plz.yml: only a merged release PR waits for CI and publishes ──
release_workflow=.github/workflows/release-plz.yml
detect_step="Detect a merged release PR; refuse a stale one"
detect_script="$(workflow_step_script "$release_workflow" "$detect_step")"
release_prefix="$(yq -p toml -oy -e -r '.workspace.pr_branch_prefix' release-plz.toml)" ||
    fail "release-plz.toml has no pr_branch_prefix"
detect_prefix="$(STEP_NAME="$detect_step" yq -e -r '.jobs[].steps[] | select(.name == strenv(STEP_NAME)) | .env.PR_BRANCH_PREFIX' "$release_workflow")" ||
    fail "\"$detect_step\" has no PR_BRANCH_PREFIX"
[[ "$detect_prefix" == "$release_prefix" ]] ||
    fail "\"$detect_step\" looks for $detect_prefix*, not release-plz.toml's $release_prefix*"
assert_detect() {
    local expect="$1" label="$2" pages="$3" output_file="$test_dir/detect-output"
    : >"$output_file"
    rm -f "$test_dir/check-calls" "$test_dir/check-calls.endpoints"
    if ! PATH="$fake_bin:$PATH" CHECK_CALLS="$test_dir/check-calls" FAKE_CHECK_PAGES="$pages" GH_TOKEN=test-token \
        GITHUB_OUTPUT="$output_file" PR_BRANCH_PREFIX="$detect_prefix" REPOSITORY=owner/repo SHA=abc1234 \
        bash -c "$detect_script" >/dev/null 2>&1; then
        [[ "$expect" == error ]] || fail "the release detection exited non-zero on $label"
        grep -q '^release=true$' "$output_file" && fail "the release detection failed open on $label"
        return 0
    fi
    [[ "$expect" != error ]] || fail "the release detection exited zero on $label"
    grep -qx "release=$expect" "$output_file" ||
        fail "the release detection did not answer release=$expect for $label: $(<"$output_file")"
}
pr_heads() { jq -cn '[$ARGS.positional[] | {head: {ref: ., sha: "\(.)-head"}}]' --args "$@"; }
# After a release PR is found: the merge's parent, then the release commit as
# its comparison with the PR's head lists it first.
release_pages() {
    printf '%s\n' '{"parents":[{"sha":"main123"},{"sha":"side123"}]}' \
        "$(jq -cn --arg parent "$1" --arg committed "$2" '{commits: [
            {parents: [{sha: $parent}], commit: {author: {date: "2026-10-01T00:00:00Z"}, committer: {date: $committed}}},
            {parents: [{sha: "x"}, {sha: "y"}], commit: {author: {date: "z"}, committer: {date: "z"}}}]}')"
}
release_head="${detect_prefix}v1.2.3"
assert_endpoints() {
    local want
    want="$(printf 'repos/owner/repo/%s\n' commits/abc1234/pulls commits/abc1234 "compare/main123...$release_head-head")"
    [[ "$(<"$test_dir/check-calls.endpoints")" == "$want" ]] ||
        fail "the release detection on $1 asked $(<"$test_dir/check-calls.endpoints"), not $want"
}
written="2026-10-01T00:00:00Z"
assert_detect true "a merged release PR" "$(pr_heads "$release_head")"$'\n'"$(release_pages main123 "$written")"
assert_endpoints "a merged release PR"
assert_detect true "a release PR among others" "$(pr_heads feat/x "$release_head")"$'\n'"$(release_pages main123 "$written")"
assert_endpoints "a release PR among others"
assert_detect error "a release PR cut from an older main" "$(pr_heads "$release_head")"$'\n'"$(release_pages old123 "$written")"
assert_detect error "a release PR rebased onto main" \
    "$(pr_heads "$release_head")"$'\n'"$(release_pages main123 2026-10-01T00:05:00Z)"
assert_detect error "an API failure on the comparison" \
    "$(pr_heads "$release_head")"$'\n'"$(release_pages main123 "$written" | head -n 1)"$'\n'error
assert_detect false "an ordinary PR" "$(pr_heads feat/x)"
assert_detect false "a branch merely naming the prefix" "$(pr_heads "feat/${detect_prefix}x")"
assert_detect false "a direct push with no PR" "$(pr_heads)"
assert_detect error "an API failure" error

# ── release-plz.yml: homebrew-core's formula drifting from packaging-build's
# warns once with the diff, and never holds the release PR ──
brew_step="homebrew-core's formula is the one packaging-build tests"
brew_script="$(workflow_step_script "$release_workflow" "$brew_step")"
brew_committed="$(STEP_NAME="$brew_step" yq -e -r '.jobs[].steps[] | select(.name == strenv(STEP_NAME)) | .env.COMMITTED' "$release_workflow")" ||
    fail "the homebrew step names no COMMITTED formula"
brew_dir="$test_dir/brew"
mkdir -p "$brew_dir/bin"
cat >"$brew_dir/bin/curl" <<'STUB'
#!/usr/bin/env bash
[[ -n "${FAKE_FORMULA:-}" ]] || exit 22
while (($#)); do
    [[ $1 == -o ]] && out=$2
    shift
done
cp "$FAKE_FORMULA" "$out"
STUB
chmod +x "$brew_dir/bin/curl"
assert_brew() {
    local label="$1" live="$2" want="$3" out lines=0 warnings=0 summary="$brew_dir/summary"
    : >"$summary"
    printf '%s\n' "$live" >"$brew_dir/live.rb"
    out="$(PATH="$brew_dir/bin:$PATH" GITHUB_STEP_SUMMARY="$summary" COMMITTED="$brew_committed" \
        RUNNER_TEMP="$brew_dir" FAKE_FORMULA="${live:+$brew_dir/live.rb}" bash -c "$brew_script" 2>&1)" ||
        fail "the homebrew step held the release on $label: $out"
    if [[ -n "$out" ]]; then
        lines="$(wc -l <<<"$out" | tr -d ' ')"
        warnings="$(grep -c '^::warning::' <<<"$out" || true)"
    fi
    [[ "$lines" == "$want" && "$warnings" == "$want" ]] ||
        fail "the homebrew step on $label wanted $want one-line warnings, printed: $out"
    if ((want == 0)); then
        [[ ! -s "$summary" ]] || fail "the homebrew step on $label wrote a summary: $(<"$summary")"
    else
        [[ "$(grep -c '^### ' "$summary")" == 1 ]] ||
            fail "the homebrew step on $label wanted one heading: $(<"$summary")"
    fi
}
# The committed formula as the autobump leaves it in homebrew-core.
bumped="$(awk '{ print }
    /^  homepage / { print "  url \"https://example.invalid/v1.tar.gz\""; print "  sha256 \"00\"" }
    /^  head / { print ""; print "  bottle do"; print "    sha256 cellar: :any, arm64_tahoe: \"00\""; print "  end" }' "$brew_committed")"
assert_brew "a failed fetch" "" 1
grep -q "could not fetch" "$brew_dir/summary" || fail "the homebrew step's summary didn't say why: $(<"$brew_dir/summary")"
assert_brew "the committed formula, bumped" "$bumped" 0
assert_brew "a formula homebrew-core changed" "${bumped/delivered a test event/a reworded line}" 1
{ grep -q '^-.*a reworded line' "$brew_dir/summary" && grep -q '^+.*delivered a test event' "$brew_dir/summary"; } ||
    fail "the homebrew step's summary didn't carry the diff: $(<"$brew_dir/summary")"

# ── apt-install: a failed or stalled update or download retries under the
# action's own bound, and the install never runs under it or after a failed
# download.
apt_action=.github/actions/apt-install/action.yml
apt_script="$(step_script "$apt_action" '.runs.steps[0]')" || fail "apt-install has no run step"
apt_attempts="$(yq -e -r '.runs.steps[0].env.ATTEMPTS' "$apt_action")" || fail "apt-install sets no ATTEMPTS"
apt_bound="$(yq -e -r '.runs.steps[0].env.ATTEMPT_TIMEOUT' "$apt_action")" || fail "apt-install sets no ATTEMPT_TIMEOUT"
((apt_attempts > 1)) || fail "apt-install allows $apt_attempts attempt(s), so nothing retries"
apt_dir="$test_dir/apt"
mkdir -p "$apt_dir/bin"
# shellcheck disable=SC2016 # The stubs read their fixtures when they run.
printf '%s\n' '#!/usr/bin/env bash' 'printf "timeout %s\n" "$*" >>"$APT_LOG"; while [[ "$1" == -* ]]; do shift 2; done; shift; "$@"' >"$apt_dir/bin/timeout"
# shellcheck disable=SC2016
printf '%s\n' '#!/usr/bin/env bash' '"$@"' >"$apt_dir/bin/sudo"
# Fails the first APT_FAILS calls of the kind APT_FAIL_ON names, and logs the
# mirror each update leads with.
cat >"$apt_dir/bin/apt-get" <<'STUB'
#!/usr/bin/env bash
printf 'apt-get %s\n' "$*" >>"$APT_LOG"
case " $* " in *" update "*) kind=update ;; *" --download-only "*) kind=download ;; *) exit 0 ;; esac
[[ "$kind" == update ]] && awk -F '\t' '$2 == "priority:1" { print "lead " $1 }' "$APT_MIRRORS" >>"$APT_LOG"
[[ "$kind" == "$APT_FAIL_ON" ]] || exit 0
n=$(($(cat "$APT_LOG.n" 2>/dev/null || echo 0) + 1))
echo $n >"$APT_LOG.n"
((n > APT_FAILS))
STUB
chmod +x "$apt_dir/bin/"*
# The runner image's list
# (https://github.com/actions/runner-images/blob/ubuntu26/20261129.15/images/ubuntu/scripts/build/configure-apt-sources.sh#L18-L25).
printf 'http://azure.archive.ubuntu.com/ubuntu/\tpriority:1\nhttps://archive.ubuntu.com/ubuntu/\tpriority:2\nhttps://security.ubuntu.com/ubuntu/\tpriority:3\n' >"$apt_dir/mirrors.image"
run_apt() {
    rm -f "$apt_dir/log" "$apt_dir/log.n"
    cp "$apt_dir/mirrors.image" "$apt_dir/mirrors"
    PATH="$apt_dir/bin:$PATH" APT_LOG="$apt_dir/log" APT_FAIL_ON="$1" APT_FAILS="$2" PACKAGES=$'pkg-a pkg-b\npkg-c' \
        RECOMMENDS="${3:-true}" ATTEMPTS="$apt_attempts" ATTEMPT_TIMEOUT="$apt_bound" APT_MIRRORS="$apt_dir/mirrors" \
        bash -c "$apt_script" >"$apt_dir/out" 2>&1
}
apt_count() { grep -c -e "$1" "$apt_dir/log" || true; }
run_apt none 0 || fail "apt-install failed with a healthy mirror"
[[ "$(apt_count "^timeout -k 10 $apt_bound sudo apt-get .*install -y --download-only pkg-a pkg-b pkg-c$")" == 1 ]] ||
    fail "apt-install did not bound the package download by its ATTEMPT_TIMEOUT: $(<"$apt_dir/log")"
[[ "$(apt_count '^apt-get .*install -y --no-download pkg-a pkg-b pkg-c$')" == 1 ]] ||
    fail "apt-install did not install the downloaded packages: $(<"$apt_dir/log")"
if grep -q '^timeout .*--no-download' "$apt_dir/log"; then fail "apt-install bounded the install itself"; fi
for kind in update download; do
    run_apt "$kind" $((apt_attempts - 1)) || fail "apt-install did not recover from a failed $kind on its last attempt"
    pattern=" update\$"
    [[ "$kind" == download ]] && pattern=" --download-only pkg-a pkg-b pkg-c\$"
    [[ "$(apt_count "^timeout -k 10 $apt_bound sudo apt-get .*$pattern")" == "$apt_attempts" ]] ||
        fail "apt-install did not retry each failed $kind: $(<"$apt_dir/log")"
    run_apt "$kind" "$apt_attempts" && fail "apt-install passed after every $kind failed"
    [[ "$(apt_count '--no-download')" == 0 ]] || fail "apt-install installed after every $kind failed"
    grep -q '^::error .*::pkg-a pkg-b pkg-c after' "$apt_dir/out" ||
        fail "apt-install's error does not name each package on its one line: $(<"$apt_dir/out")"
done
# Each attempt leads with the next mirror, and the rest of the list keeps its
# place.
run_apt update $((apt_attempts - 1)) || fail "apt-install did not recover from failed updates"
want=""
for ((i = 0; i < apt_attempts; i++)); do
    if ((i % 2 == 0)); then want+="https://archive.ubuntu.com/ubuntu/ "; else want+="http://azure.archive.ubuntu.com/ubuntu/ "; fi
done
leads="$(grep '^lead ' "$apt_dir/log" | cut -d' ' -f2 | tr '\n' ' ')"
[[ "$leads" == "$want" ]] || fail "apt-install's attempts led with \"$leads\", not \"$want\""
if [[ "$(grep -c . "$apt_dir/mirrors")" != 3 ]] ||
    ! grep -q $'^https://security\.ubuntu\.com/ubuntu/\tpriority:3$' "$apt_dir/mirrors"; then
    fail "apt-install's rotation touched lines outside it: $(<"$apt_dir/mirrors")"
fi
run_apt none 0 false || fail "apt-install failed without recommends"
[[ "$(apt_count '^apt-get .*install -y --no-install-recommends')" == 2 ]] ||
    fail "apt-install did not drop recommends from both the download and the install: $(<"$apt_dir/log")"

# ── path-changed: a PR's merge commit against its base parent; anything it
# cannot diff counts as changed.
changed_script="$(step_script .github/actions/path-changed/action.yml '.runs.steps[0]')" ||
    fail "path-changed has no run step"
repo="$test_dir/changed-repo"
git init -q "$repo" && git -C "$repo" config user.email t@t && git -C "$repo" config user.name t
echo a >"$repo/lock" && echo a >"$repo/other" && echo a >"$repo/gone" && git -C "$repo" add . && git -C "$repo" commit -qm base
git -C "$repo" checkout -qb pr && echo b >"$repo/other" && git -C "$repo" rm -q gone && git -C "$repo" commit -qam pr
git -C "$repo" checkout -q - && git -C "$repo" merge -q --no-ff --no-edit pr
changed() {
    : >"$test_dir/changed-output"
    (cd "$1" && GITHUB_EVENT_NAME="$2" GITHUB_OUTPUT="$test_dir/changed-output" CHANGED_PATHS="$3" bash -c "$changed_script") ||
        fail "path-changed exited non-zero"
    sed -n 's/^changed=//p' "$test_dir/changed-output"
}
[[ "$(changed "$repo" pull_request $'lock\nother')" == true ]] || fail "path-changed read the first line of its paths alone"
[[ "$(changed "$repo" pull_request other)" == true ]] || fail "path-changed missed a path the PR changes"
[[ "$(changed "$repo" pull_request lock)" == false ]] || fail "path-changed reported a path the PR leaves alone"
[[ "$(changed "$repo" pull_request "lock other")" == true ]] || fail "path-changed missed one changed path among several"
for absent in gone no-such-file; do
    if (cd "$repo" && GITHUB_EVENT_NAME=pull_request GITHUB_OUTPUT=/dev/null CHANGED_PATHS="lock $absent" bash -c "$changed_script") >/dev/null 2>&1; then
        fail "path-changed judged $absent, which the PR deletes or never had"
    fi
done
[[ "$(changed "$repo" push other)" == false ]] || fail "path-changed judged a push as a PR"
git init -q "$test_dir/no-parent" && echo a >"$test_dir/no-parent/lock" && git -C "$test_dir/no-parent" add lock &&
    git -C "$test_dir/no-parent" -c user.email=t@t -c user.name=t commit -q -m only
[[ "$(changed "$test_dir/no-parent" pull_request lock 2>"$test_dir/no-parent.err")" == true ]] ||
    fail "path-changed passed a diff it could not run: $(<"$test_dir/no-parent.err")"
grep -q 'bad revision' "$test_dir/no-parent.err" ||
    fail "the parentless repo's diff did not fail on its missing parent: $(<"$test_dir/no-parent.err")"

# The tracked files stdin names.
tracked_files() { comm -12 <(grep -oE '[[:alnum:]_./-]+' | sort -u) <(git ls-files | sort); }

# ── ci-lint.yml: a PR that changes no path the `licenses` step compares skips the
# notices, so those paths cover each file the recipes name and each workspace
# manifest: Cargo.lock lists a dependency whether or not a feature turns it on
# (https://doc.rust-lang.org/1.100.0/cargo/reference/resolver.html#features).
license_paths="$(yq -e -r '.jobs.hygiene.steps[] | select(.id == "licenses") | .with.paths' .github/workflows/ci-lint.yml | tr ' ' '\n')" ||
    fail "ci-lint.yml has no \`licenses\` step with paths"
member_manifests="$(yq -e -p toml -o=json '.workspace.members' Cargo.toml | jq -r '.[] + "/Cargo.toml"')" ||
    fail "Cargo.toml lists no workspace members"
notice_recipes="$(just --show crate-licenses && just --show stage-notices)" || fail "a notices recipe is gone"
notice_files="$(tracked_files <<<"$notice_recipes")"
[[ -n "$notice_files" ]] || fail "the notices recipes name no tracked file"
unlisted_inputs="$(comm -23 <(sort -u <<<"$member_manifests"$'\n'"$notice_files") <(sort <<<"$license_paths"))"
[[ -z "$unlisted_inputs" ]] || fail "ci-lint.yml's \`licenses\` paths lack these inputs of the notices: $unlisted_inputs"

# ── setup-npm: a Node or npm bump must run what installs through it, so a
# path-changed list that gates a job calling setup-npm, or a step whose recipe
# needs `_npm`, names setup-npm and each file it reads those versions from.
npm_sources="$(yq -o=json '.' .github/actions/setup-npm/action.yml | jq -r '.runs.steps[] | (.with["node-version-file"], .run) // empty' | tracked_files)" ||
    fail "cannot read the files setup-npm reads Node's and npm's versions from"
[[ -n "$npm_sources" ]] || fail "setup-npm names no tracked file"
npm_sources+=$'\n'.github/actions/setup-npm
npm_recipes="$(just --dump --dump-format json | jq -c '[.recipes[] | select(any(.dependencies[]; .recipe == "_npm")) | .name]')" ||
    fail "cannot read the recipes that need _npm"
[[ "$npm_recipes" != '[]' ]] || fail "no recipe needs _npm"
npm_gates="$(
    for f in .github/workflows/*.yml; do
        yq -o=json '.' "$f" | jq -r --arg f "$f" --argjson recipes "$npm_recipes" '
            .jobs as $jobs | $jobs | to_entries[] | .key as $job | .value.steps[]?
            | select(.uses == "./.github/actions/path-changed") | . as $gate
            | select(any($jobs[]; ((.if // "") | contains("needs.\($job).outputs."))
                                  and any(.steps[]?; .uses == "./.github/actions/setup-npm"))
                     or any($jobs[$job].steps[]; ((.if // "") | contains("steps.\($gate.id).outputs."))
                                                 and any((.run // "") | scan("just ([a-z-]+)")[]; IN($recipes[]))))
            | "\($f) \(.id) \(.with.paths)"' || exit 1
    done
)" || fail "cannot read the lists that gate setup-npm"
[[ -n "$npm_gates" ]] || fail "no path-changed list gates setup-npm"
while read -r f id paths; do
    unlisted_sources="$(comm -23 <(sort <<<"$npm_sources") <(tr ' ' '\n' <<<"$paths" | sort))"
    [[ -z "$unlisted_sources" ]] || fail "$f's \`$id\` paths lack setup-npm or a file it reads Node's or npm's version from: $unlisted_sources"
done <<<"$npm_gates"

# ── nightly.yml: the file job carries out the plan `hermetic::issues` made ──
file_script="$(workflow_step_script .github/workflows/nightly.yml "File the planned issues")"
file_bin="$test_dir/file-bin"
mkdir -p "$file_bin"
cat >"$file_bin/gh" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$*" >>"$GH_LOG"
[[ "$*" != "${FAKE_FAIL:-}" ]] || exit 1
if [ "$1 $2" = "issue list" ]; then
    printf '%s' '[{"number":5,"body":"<!-- hermetic-source: hermes -->\nx"},{"number":7,"body":"y\n  <!-- hermetic-leg: macos-1 -->  "},{"number":8,"body":"<!-- nightly-job: Site / e2e -->"},{"number":1658,"body":"hermetic: a pin bump failed"}]'
fi
while [ $# -gt 1 ]; do
    if [ "$1" = --body-file ]; then cat "$2" >>"$GH_BODIES"; fi
    shift
done
STUB
chmod +x "$file_bin/gh"
plans="$test_dir/file-plans"
mkdir -p "$plans"
# The step in a dir holding $1 as its plan.json (none for an empty $1), $2 the
# one gh call that fails: its status.
file_plan() {
    : >"$test_dir/gh.log"
    : >"$test_dir/gh.bodies"
    rm -f "$plans/plan.json"
    [[ -z "$1" ]] || printf '%s' "$1" >"$plans/plan.json"
    (cd "$plans" && PATH="$file_bin:$PATH" GH_LOG="$test_dir/gh.log" GH_BODIES="$test_dir/gh.bodies" FAKE_FAIL="$2" \
        HERMETIC_LABEL=hermetic HERMETIC_LIMIT=1000 GH_TOKEN=t GH_REPO=o/r RUNNER_TEMP="$test_dir" \
        bash -c "$file_script") >"$test_dir/file.out" 2>&1
}
opened='<!-- hermetic-source: hermes -->\nopened'
plan='{"actions":[{"do":"open","title":"hermetic: hermes","body":"'"$opened"'"},{"do":"comment","number":7,"body":"commented"},{"do":"reopen","number":5,"body":"reopened"},{"do":"close","number":8,"body":"closed"}],"lost":[],"unacquired":[]}'
file_plan "$plan" '' || fail "the file step failed a plan it could carry out: $(<"$test_dir/file.out")"
listed="issue list --label hermetic --state all --limit 1000 --json number,body"
created="issue create --title hermetic: hermes --label hermetic --body-file $test_dir/body.md"
expected="$listed
$created
issue comment 7 --body-file $test_dir/body.md
issue reopen 5
issue comment 5 --body-file $test_dir/body.md
issue comment 8 --body-file $test_dir/body.md
issue close 8"
[[ "$(<"$test_dir/gh.log")" == "$expected" ]] || fail "the plan's actions became other gh calls: $(<"$test_dir/gh.log")"
[[ "$(<"$test_dir/gh.bodies")" == $'<!-- hermetic-source: hermes -->\nopened\ncommented\nreopened\nclosed' ]] ||
    fail "an action's body did not reach its call: $(<"$test_dir/gh.bodies")"
# One gh call that fails leaves the rest carried out, and the step red naming it.
if file_plan "$plan" 'issue comment 7 --body-file '"$test_dir/body.md"; then
    fail "the file step passed with an action it could not carry out"
fi
grep -qxF 'issue close 8' "$test_dir/gh.log" || fail "a failed call stopped the actions after it: $(<"$test_dir/gh.log")"
grep -qF '::error::could not comment issue 7' "$test_dir/file.out" || fail "the failed action is not named: $(<"$test_dir/file.out")"
# An issue the planner never marks, and an open led by no marker, are refused, red and named.
if file_plan '{"actions":[{"do":"close","number":1658,"body":"x"},{"do":"reopen","number":99,"body":"x"},{"do":"open","title":"t","body":"x\n<!-- hermetic-source: forged -->"},{"do":"comment","number":7,"body":"y"}],"lost":[],"unacquired":[]}' ''; then
    fail "the file step passed acting on an issue the planner would never mark"
fi
for refused in 'close issue 1658' 'reopen issue 99' 'open issue t'; do
    grep -qF "::error::refused to $refused" "$test_dir/file.out" || fail "the refused $refused is not named: $(<"$test_dir/file.out")"
done
[[ "$(<"$test_dir/gh.log")" == "$listed"$'\n'"issue comment 7 --body-file $test_dir/body.md" ]] ||
    fail "a refused action reached gh, or stopped the rest: $(<"$test_dir/gh.log")"
# With no list of the nightly's issues, every number is refused, and an open still files.
if file_plan "$plan" "$listed"; then
    fail "the file step passed without the nightly's issues listed"
fi
[[ "$(grep -c '^issue \(comment\|reopen\|close\)' "$test_dir/gh.log")" == 0 ]] ||
    fail "an unlisted number reached gh: $(<"$test_dir/gh.log")"
grep -qxF "$created" "$test_dir/gh.log" || fail "a failed list stopped the open: $(<"$test_dir/gh.log")"
# A leg that reported no verdicts turns the step red once its actions are done.
if file_plan '{"actions":[{"do":"comment","number":7,"body":"x"}],"lost":["macos, shard 1 reported no verdicts"],"unacquired":[]}' ''; then
    fail "the file step passed with a lost leg"
fi
grep -qF '::error::macos, shard 1 reported no verdicts' "$test_dir/file.out" || fail "the lost leg is not named: $(<"$test_dir/file.out")"
grep -qxF "issue comment 7 --body-file $test_dir/body.md" "$test_dir/gh.log" || fail "a lost leg stopped the actions: $(<"$test_dir/gh.log")"
# A leg no runner took is a warning, never red.
file_plan '{"actions":[],"lost":[],"unacquired":["macos, shard 2 got no runner, so it ran nothing"]}' '' ||
    fail "the file step failed a leg no runner took: $(<"$test_dir/file.out")"
grep -qxF '::warning::macos, shard 2 got no runner, so it ran nothing' "$test_dir/file.out" ||
    fail "the leg no runner took is not warned of: $(<"$test_dir/file.out")"
if grep -qF '::error::' "$test_dir/file.out"; then fail "a leg no runner took is an error: $(<"$test_dir/file.out")"; fi
# Nothing to do: no call but the list, and green.
file_plan '{"actions":[],"lost":[],"unacquired":[]}' '' || fail "the file step failed an empty plan: $(<"$test_dir/file.out")"
[[ "$(<"$test_dir/gh.log")" == "$listed" ]] || fail "an empty plan made a gh call: $(<"$test_dir/gh.log")"
# A plan the planner could not have written, or none, is red and named.
for malformed in '{"actions":1,"lost":[],"unacquired":[]}' '{"actions":[],"lost":"x","unacquired":[]}' 'not json' ''; do
    if file_plan "$malformed" ''; then fail "the file step passed the plan '$malformed'"; fi
    grep -qxF "::error::plan.json is not the planner's output" "$test_dir/file.out" ||
        fail "the plan '$malformed' is not named: $(<"$test_dir/file.out")"
done
# A rejected plan files nothing, its valid actions included.
if file_plan '{"actions":[{"do":"open","title":"hermetic: hermes","body":"'"$opened"'"}],"lost":"x","unacquired":[]}' ''; then
    fail "the file step passed a plan whose lost is no list"
fi
if grep -q '^issue create' "$test_dir/gh.log"; then fail "a rejected plan filed an issue: $(<"$test_dir/gh.log")"; fi

# ── cache-cleanup.yml: of each rust cache family's generations on main, all but
# the newest are deleted, and no other family's ──
prune_script="$(workflow_step_script .github/workflows/cache-cleanup.yml "Delete superseded main-ref rust caches")"
prune_bin="$test_dir/prune-bin"
mkdir -p "$prune_bin"
cat >"$prune_bin/gh" <<'STUB'
#!/usr/bin/env bash
if [[ "$1 $2" == "cache list" ]]; then
    [[ " $* " == *" --ref refs/heads/main --key v1-rust- "* ]] || exit 1
    printf '%s' "$FAKE_CACHES"
else
    echo "$*" >>"$GH_LOG"
    [[ "$3" != 12 ]]
fi
STUB
chmod +x "$prune_bin/gh"
prune() { # the listing gh answers with: the step's status
    : >"$test_dir/prune.log"
    PATH="$prune_bin:$PATH" GH_LOG="$test_dir/prune.log" FAKE_CACHES="$1" bash -eo pipefail -c "$prune_script" >"$test_dir/prune.out" 2>&1
}
# The newest is listed first in one family and last in another, so listing order
# isn't what keeps it. 20 and 21 differ from the 1x family in the env hash alone,
# and 40 and 41 end in no hash.
caches='[
{"id":10,"key":"v1-rust-test-Linux-x64-aaaa1111-00000001","createdAt":"2026-10-03T00:00:00Z"},
{"id":11,"key":"v1-rust-test-Linux-x64-aaaa1111-00000002","createdAt":"2026-10-01T00:00:00Z"},
{"id":12,"key":"v1-rust-test-Linux-x64-aaaa1111-00000003","createdAt":"2026-10-02T00:00:00Z"},
{"id":20,"key":"v1-rust-test-Linux-x64-bbbb2222-00000001","createdAt":"2026-09-01T00:00:00Z"},
{"id":21,"key":"v1-rust-test-Linux-x64-bbbb2222-00000002","createdAt":"2026-09-02T00:00:00Z"},
{"id":30,"key":"v1-rust-lint-Linux-x64-aaaa1111-00000001","createdAt":"2026-08-01T00:00:00Z"},
{"id":40,"key":"v1-rust-test-Linux-x64-main","createdAt":"2026-07-01T00:00:00Z"},
{"id":41,"key":"v1-rust-test-Linux-x64-next","createdAt":"2026-07-02T00:00:00Z"}]'
prune "$caches" || fail "the cache prune failed: $(<"$test_dir/prune.out")"
[[ "$(sort "$test_dir/prune.log")" == $'cache delete 11\ncache delete 12\ncache delete 20' ]] ||
    fail "the cache prune deleted other than each family's older generations: $(<"$test_dir/prune.log")"
grep -qxF '::warning::cache 12 not deleted' "$test_dir/prune.out" ||
    fail "the cache prune did not name the delete that failed: $(<"$test_dir/prune.out")"
if prune 'not json'; then fail "the cache prune passed on a listing it could not read"; fi

# ── justfile api-surface: the leak check names each reference to a stripped
# item, in a signature or a `pub use`, its own crate's or a published sibling's
# (by path, or by name for a trait only `index` holds), and nothing a crate
# keeps public, a non-local item names, or an auto trait's synthetic impl names.
item() { # id, crate, name (or null), line, inner
    printf '"%s":{"crate_id":%s,"name":%s,"span":{"filename":"src/lib.rs","begin":[%s,0]},"inner":%s}' "$1" "$2" "$3" "$4" "$5"
}
ret() { printf '{"function":{"sig":{"output":{"resolved_path":{"path":"%s","id":%s,"args":null}}}}}' "$1" "$2"; }
dep() { # its own index items after its root
    printf '{"root":1,"index":{"1":{"crate_id":0,"name":"dep","inner":{"module":{}}}%s},"paths":{"1":{"crate_id":0,"path":["dep"]},"10":{"crate_id":0,"path":["dep","Open"]}},"external_crates":{}}' "$1"
}
kept="$(item 5 0 '"fine"' 9 "$(ret dep::Open 93)"),$(item 8 0 '"trait_open"' 15 "$(ret dep::Open 96)"),$(item 9 0 '"local"' 17 "$(ret fine 5)")"
kept+=",$(item 95 7 '"Hidden"' 1 '{"trait":{}}'),$(item 96 7 '"Open"' 1 "$(ret gone 97)")"
kept+=',"6":{"crate_id":0,"name":null,"span":null,"inner":{"impl":{"is_synthetic":true,"for":{"resolved_path":{"path":"Private","id":94,"args":null}}}}}'
paths='"paths":{"92":{"crate_id":7,"path":["dep","secret","Thing"]},"93":{"crate_id":7,"path":["dep","Open"]}}'
crate() { printf '{"root":100,"index":{"100":{"crate_id":0,"name":"probe","inner":{"module":{}}},%s},%s,"external_crates":{"7":{"name":"dep"}}}' "$1" "$paths"; }
leaks_of() { # dep's JSON, the crate's
    printf '%s' "$1" >"$test_dir/dep.json"
    printf '%s' "$2" >"$test_dir/probe.json"
    jq -r -s -f policy/ci-observability/api-leaks.jq "$test_dir/dep.json" "$test_dir/probe.json"
}
leaky_dep="$(dep ",$(item 2 0 '"dep_leak"' 99 "$(ret crate::gone 98)")")"
leaky="$(crate "$(item 2 0 '"leaky"' 3 "$(ret crate::hidden::Gone 90)"),$(item 3 0 null 5 '{"use":{"source":"crate::hidden::Also","name":"Also","id":91,"is_glob":false}}'),$(item 4 0 '"cross"' 7 "$(ret dep::secret::Thing 92)"),$(item 7 0 '"trait_hidden"' 13 "$(ret dep::Hidden 95)"),$kept")"
# A substitution's failure would pass for no output, so each is checked.
found="$(leaks_of "$leaky_dep" "$leaky")" || fail "api-leaks.jq failed on the leaking fixture"
[[ "$found" == "src/lib.rs:99: dep_leak names crate::gone
src/lib.rs:13: trait_hidden names dep::Hidden
src/lib.rs:3: leaky names crate::hidden::Gone
src/lib.rs:5: Also names crate::hidden::Also
src/lib.rs:7: cross names dep::secret::Thing" ]] || fail "the leak check missed a stripped reference: $found"
found="$(leaks_of "$(dep '')" "$(crate "$kept")")" || fail "api-leaks.jq failed on the clean fixture"
[[ -z "$found" ]] || fail "the leak check flagged a kept reference: $found"

# ── site.yml: Playwright's dry run hands apt-install exactly its missing
# packages.
pw_script="$(workflow_step_script .github/workflows/site.yml "Find Chromium's missing system packages")"
pw_bin="$test_dir/pw-bin"
mkdir -p "$pw_bin"
cat >"$pw_bin/npx" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$FAKE_REPORT"
exit "${FAKE_STATUS:-0}"
STUB
chmod +x "$pw_bin/npx"
pw_run() {
    : >"$test_dir/pw.out"
    FAKE_REPORT="$1" FAKE_STATUS="$2" GITHUB_OUTPUT="$test_dir/pw.out" PATH="$pw_bin:$PATH" \
        bash -c "$pw_script" >/dev/null 2>&1
}
pw_run 'All system dependencies are installed.' 0 || fail "the Playwright step failed with nothing missing"
[[ "$(<"$test_dir/pw.out")" == "packages=" ]] || fail "nothing missing still asked apt-install for: $(<"$test_dir/pw.out")"
pw_run $'Missing system dependencies (2):\n  libasound2t64\n  libnss3' 1 ||
    fail "the Playwright step failed on a report naming missing packages"
[[ "$(<"$test_dir/pw.out")" == "packages=libasound2t64 libnss3 " ]] ||
    fail "the Playwright step handed apt-install: $(<"$test_dir/pw.out")"
