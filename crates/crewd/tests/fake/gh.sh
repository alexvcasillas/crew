#!/bin/sh
# A stand-in for GitHub's gh. It keeps its state in the `state` folder
# beside it: `auth` (the exit code of `auth status`), `delay` (seconds to
# sleep before a `pr` command), `fail` (what `pr create` says on stderr before it fails),
# `<repo folder>__<branch>.json` (what `pr list` answers),
# `<repo folder>__view_<number>.json` (what `pr view` answers), `refuse`
# (what an action on a pull request says on stderr before it fails), `calls` and
# `created` (what it was asked).
S="$(dirname "$0")/state"
mkdir -p "$S"
printf '%s\n' "$*" >> "$S/calls"
if [ "$1" = pr ] && [ -f "$S/delay" ]; then sleep "$(cat "$S/delay")"; fi
head=""; base=""; title=""; body=""; prev=""
for a in "$@"; do
  case "$prev" in
    --head) head="$a";;
    --base) base="$a";;
    --title) title="$a";;
    --body) body="$a";;
  esac
  prev="$a"
done
key="$(basename "$PWD")__$(printf '%s' "$head" | tr '/' '_')"
case "$1 $2" in
  "auth status")
    if [ -f "$S/auth" ]; then exit "$(cat "$S/auth")"; fi
    exit 0;;
  "repo view")
    # What this repo is called on GitHub.
    if [ -f "$S/$(basename "$PWD")__repo" ]; then cat "$S/$(basename "$PWD")__repo"
    else echo "demo/$(basename "$PWD")"; fi;;
  "issue view")
    # `issue view <number>`: an issue when `<repo folder>__issue_<number>` exists.
    if [ -f "$S/$(basename "$PWD")__issue_$3" ]; then echo "{\"number\":$3}"
    else echo "Could not resolve to an issue" >&2; exit 1; fi;;
  "pr view")
    # `pr view <number>`: what `<repo folder>__view_<number>.json` holds.
    if [ -f "$S/$(basename "$PWD")__view_$3.json" ]; then
      cat "$S/$(basename "$PWD")__view_$3.json"
    else
      echo "no pull requests found" >&2; exit 1
    fi;;
  "api user")
    if [ -f "$S/viewer_fails" ]; then echo "network down" >&2; exit 1; fi
    if [ -f "$S/viewer" ]; then cat "$S/viewer"; else echo "alex"; fi;;
  "api graphql")
    # The operation is the name after `query`/`mutation` in the query.
    # It answers `graphql_<op>.json`, or `graphql_<op>_<after>.json` for
    # a later page; `graphql_fail_<op>` is what it says before failing.
    # A body from a file (`--input <file>`) is logged too, and read for
    # the operation.
    said="$*"; prev=""
    for a in "$@"; do
      if [ "$prev" = --input ]; then said="$(cat "$a")"; printf '%s\n' "$said" | tr '\n' ' ' >> "$S/calls"; echo >> "$S/calls"; fi
      prev="$a"
    done
    op="$(printf '%s' "$said" | tr '\n' ' ' | sed -E -n 's/.*(query|mutation) ([A-Za-z]+)[ (].*/\2/p')"
    after=""
    for a in "$@"; do case "$a" in after=*) after="${a#after=}";; esac; done
    if [ -f "$S/graphql_fail_$op" ]; then cat "$S/graphql_fail_$op" >&2; exit 1; fi
    if [ -n "$after" ] && [ -f "$S/graphql_${op}_$after.json" ]; then cat "$S/graphql_${op}_$after.json"
    elif [ -f "$S/graphql_$op.json" ]; then cat "$S/graphql_$op.json"
    else
      case "$op" in
        pendingReviews) echo '{"data":{"repository":{"pullRequest":{"id":"PR1","reviews":{"nodes":[]}}}}}';;
        addPullRequestReview) echo '{"data":{"addPullRequestReview":{"pullRequestReview":{"id":"R1"}}}}';;
        *) echo '{"data":{}}';;
      esac
    fi;;
  "pr merge"|"pr review"|"pr comment"|"pr ready"|"pr update-branch"|"run rerun")
    # What GitHub does is not played: `refuse` is what it says instead.
    if [ -f "$S/refuse" ]; then cat "$S/refuse" >&2; exit 1; fi;;
  "pr list")
    if [ -f "$S/$key.json" ]; then cat "$S/$key.json"; else echo '[]'; fi;;
  "pr create")
    if [ -f "$S/fail" ]; then cat "$S/fail" >&2; exit 1; fi
    printf 'title=%s\nbase=%s\nhead=%s\nbody=%s\n' "$title" "$base" "$head" "$body" >> "$S/created"
    sha="$(git rev-parse "$head")"
    printf '[{"number":1,"url":"https://github.com/demo/demo/pull/1","state":"OPEN","baseRefName":"%s","title":"%s","headRefOid":"%s"}]' \
      "$base" "$title" "$sha" > "$S/$key.json"
    echo "https://github.com/demo/demo/pull/1";;
  *)
    echo "unexpected: $*" >&2; exit 2;;
esac
