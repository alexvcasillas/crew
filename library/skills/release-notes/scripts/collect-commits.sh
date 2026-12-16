#!/usr/bin/env bash
# Print merged PRs since the last tag, one line each.
set -euo pipefail

since="${1:-$(git describe --tags --abbrev=0)}"

git log "$since"..HEAD \
  --merges --first-parent \
  --pretty=format:'%h%x09%s%x09%an'
