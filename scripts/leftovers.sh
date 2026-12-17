#!/bin/sh
# Fails, listing them, if any process still runs whose command line or working folder matches one
# of the patterns (extended regexes), and kills each one's process group.
#
#   scripts/leftovers.sh PATTERN...
set -u
[ $# -gt 0 ] || { echo "usage: $0 PATTERN..." >&2; exit 2; }
pattern=$(printf '%s|' "$@")
pattern=${pattern%|}

# This script and what started it may name the patterns themselves.
mine=" $$ "
p=$$
while [ "$p" -gt 1 ]; do
  p=$(ps -o ppid= -p "$p" | tr -d ' ')
  [ -n "$p" ] || break
  mine="$mine$p "
done

# Groups killed just before get a moment to go.
sleep 1
procs=$(ps -axo pid=,ppid=,command=)
by_args=$(printf '%s\n' "$procs" | awk -v re="$pattern" -v me="$$" '$2 != me && $0 ~ re { print $1 }')
cwds=$(lsof -w -a -d cwd -Fpn 2>/dev/null)
by_cwd=$(printf '%s\n' "$cwds" | awk -v re="$pattern" '/^p/ { pid = substr($0, 2) } /^n/ && substr($0, 2) ~ re { print pid }')

left=""
for pid in $by_args $by_cwd; do
  case "$mine" in *" $pid "*) continue ;; esac
  case "$left " in *" $pid "*) continue ;; esac
  kill -0 "$pid" 2>/dev/null || continue
  left="$left $pid"
done
[ -z "$left" ] && exit 0

echo "Still running after the tests:" >&2
ps -o pid=,ppid=,etime=,command= -p "$(echo $left | tr ' ' ',')" >&2
own=$(ps -o pgid= -p $$ | tr -d ' ')
for pid in $left; do
  group=$(ps -o pgid= -p "$pid" | tr -d ' ')
  if [ -n "$group" ] && [ "$group" != "$own" ]; then
    kill -KILL -- "-$group" 2>/dev/null
  else
    kill -KILL "$pid" 2>/dev/null
  fi
done
exit 1
