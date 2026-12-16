#!/bin/sh
# Runs `cargo test` with the arguments given, then fails if anything it started still runs: a fake
# CLI, a fake gh or a test crewd. Tests get a fresh TMPDIR, and only processes in it count, so
# another run in this checkout is left alone. Ctrl-C still checks and cleans up.
#
#   scripts/test.sh --workspace
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
T=$(mktemp -d /tmp/crewtest.XXXXXX)
T=$(cd "$T" && pwd -P)
status=0

finish() {
  "$ROOT/scripts/leftovers.sh" "${T#/private}/" || status=1
  echo "leftovers checked"
  rm -rf "$T"
}
trap 'status=130; finish; exit 130' INT TERM

TMPDIR="$T/" "${CREW_TEST_CARGO:-cargo}" test "$@" || status=$?
trap - INT TERM
finish
exit $status
