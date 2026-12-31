#!/usr/bin/env bash
# Copy the license of each embedded font into DIR. `just stage-notices` runs this,
# and so does packaging-build's pixtuoid.rb, homebrew-core's formula once a release
# ships it, from a tag's tree: its path and its one argument are a homebrew-core
# contract.
#
# Globbed, not listed, so a font embedded later ships its notice too: a font's
# notice is any .txt under the `fonts/` beside it.
set -euo pipefail

find crates/*/fonts -name '*.txt' | while IFS= read -r notice; do
    dest="$1/${notice#crates/}"
    mkdir -p "$(dirname "$dest")"
    cp "$notice" "$dest"
done
