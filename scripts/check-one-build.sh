#!/usr/bin/env bash
# Checks that `cargo test --workspace` and the app build share one build of
# every dependency: each crate the app build compiles must have the same
# features as in the test build, or cargo builds it (and all above it) twice.
# A dev-dependency that turns on another feature of a shared crate breaks
# this. Runs `cargo tree` only.
set -euo pipefail
cd "$(dirname "$0")/.."

# One "name version [features]" line per crate, sorted and deduplicated:
# no colour, no tree prefix, no "(*)" repeat markers, no "(path)".
features() {
  CARGO_TERM_COLOR=never cargo tree --color never --locked "$@" \
    --format '{p} [{f}]' --prefix none |
    sed -E $'s/\x1b\\[[0-9;]*m//g; s/ \\([^)]*\\)//g; s/ +$//' |
    sort -u
}

test_build=$(features --workspace -e normal,build,dev)
status=0
for app in "-p crewd -p crew-mcp -p crew-app" "-p crewd -p crew-mcp -p crew-app -p crew"; do
  # shellcheck disable=SC2086
  app_build=$(features $app -e normal,build)
  # The test build's lines for the crates the app build compiles.
  shared=$(awk 'NR==FNR {want[$1" "$2]; next} ($1" "$2) in want' \
    <(echo "$app_build") <(echo "$test_build"))
  if ! diff=$(diff <(echo "$app_build") <(echo "$shared")); then
    echo "error: cargo build $app and cargo test --workspace resolve different features:" >&2
    echo "$diff" >&2
    status=1
  fi
done
exit $status
