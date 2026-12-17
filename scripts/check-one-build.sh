#!/usr/bin/env bash
# Checks that `cargo test --workspace` and the app build share one build of
# every dependency: each package the app build compiles must have the same
# features as in the test build, or cargo builds it (and all above it) twice.
# A dev-dependency that turns on another feature of a shared crate breaks
# this; crew-app's `bstr` dependency is such a fix. Runs `cargo tree` only.
set -euo pipefail
cd "$(dirname "$0")/.."

features() {
  cargo tree --locked "$@" -f '{p} [{f}]' --prefix none | sed 's/ (\*)$//' | sort -u
}

test_build=$(features --workspace -e normal,build,dev)
status=0
for app in "-p crewd -p crew-mcp -p crew-app" "-p crewd -p crew-mcp -p crew-app -p crew"; do
  # shellcheck disable=SC2086
  app_build=$(features $app -e normal,build)
  # "name vX.Y.Z" of each package the app build compiles.
  pkgs=$(awk '{print $1" "$2}' <<<"$app_build" | sort -u)
  shared=$(awk 'NR==FNR {want[$0]; next} ($1" "$2) in want' <(echo "$pkgs") <(echo "$test_build"))
  if ! diff=$(diff <(echo "$app_build") <(echo "$shared")); then
    echo "error: cargo build $app and cargo test --workspace resolve different features:" >&2
    echo "$diff" >&2
    status=1
  fi
done
exit $status
