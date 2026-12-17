#!/bin/sh
# A stand-in for Google's agy. State lives in the `state` folder beside it:
# `signed_out` (login --status fails and models errors), `mcp_list` (what
# `mcp list` prints), `upgrade_sleep` (seconds `update` takes) and `calls`.
S="$(dirname "$0")/state"
mkdir -p "$S"
printf '%s\n' "$*" >> "$S/calls"
case "$1" in
  --version) echo "1.5.32";;
  login) if [ -f "$S/signed_out" ]; then exit 1; fi;;
  models)
    if [ -f "$S/signed_out" ]; then echo "Error: not signed in" >&2; exit 1; fi
    echo "Fetching available models..."
    printf 'gemini-4-hydrogen-high\tGemini 4 Hydrogen (High)\n'
    printf 'gemini-4-hydrogen-xhigh\tGemini 4 Hydrogen (XHigh)\n'
    printf 'gemini-4-hydrogen-medium\tGemini 4 Hydrogen (Medium)\n'
    printf 'gemini-4-hydrogen-low\tGemini 4 Hydrogen (Low)\n';;
  update)
    [ -f "$S/upgrade_sleep" ] && sleep "$(cat "$S/upgrade_sleep")"
    echo "Updating agy to 1.5.40"; echo "Done";;
  mcp)
    case "$2" in
      list) if [ -f "$S/mcp_list" ]; then cat "$S/mcp_list"; else echo "No MCP servers configured."; fi;;
      add|remove) :;;
    esac;;
esac
