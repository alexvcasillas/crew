#!/bin/sh
# A stand-in for xAI's grok. It keeps its state in the `state` folder beside
# it: `signed_out` (models says it isn't signed in), `offline` (the update
# check fails), `mcp.json` (what `mcp list --json` answers), `upgrade_sleep`
# (seconds `update` takes) and `calls` (what it was asked).
S="$(dirname "$0")/state"
mkdir -p "$S"
printf '%s\n' "$*" >> "$S/calls"
case "$1" in
  --version) echo "grok 1.0.104 (c886b8920efa) [stable]";;
  models)
    if [ -f "$S/signed_out" ]; then echo "You are not authenticated."; exit 1; fi
    printf 'You are logged in with grok.com.\n\nDefault model: grok-4.7\n\nAvailable models:\n  * grok-4.7 (default)\n  - grok-4.7-build-fast\n  - grok-4.6\n';;
  update)
    if [ "$2" = --check ]; then
      if [ -f "$S/offline" ]; then echo "error: network unreachable" >&2; exit 1; fi
      echo "A new version of Grok Build is available: 1.0.104 -> 1.0.112 [stable]"
    else
      [ -f "$S/upgrade_sleep" ] && sleep "$(cat "$S/upgrade_sleep")"
      echo "Downloading grok 1.0.112"; echo "Installed grok 1.0.112"
    fi;;
  mcp)
    case "$2" in
      list) if [ -f "$S/mcp.json" ]; then cat "$S/mcp.json"; else echo "[]"; fi;;
      add|remove) :;;
    esac;;
esac
