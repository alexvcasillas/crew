#!/bin/sh
# Runs `cargo test` with the arguments given, then fails if anything it started still runs: a fake
# CLI, a fake gh or a test crewd. Tests get a fresh TMPDIR, so only this run's processes count.
#
#   scripts/test.sh --workspace
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
T=$(mktemp -d /tmp/crewtest.XXXXXX)
T=$(cd "$T" && pwd -P)

TMPDIR="$T/" cargo test "$@"
status=$?
"$ROOT/scripts/leftovers.sh" "${T#/private}/" "$ROOT/crates/[^ ]+/tests/fake/" || status=1
rm -rf "$T"
exit $status
