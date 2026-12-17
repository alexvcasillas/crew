#!/bin/sh
# Sends SIGTERM to PID and waits up to SECS (default 10) for it to go, then SIGKILLs it. A zombie
# counts as gone, so it works on a child of the caller too.
#
#   scripts/stop.sh PID [SECS]
set -u
pid=$1
secs=${2:-10}
running() { ps -o stat= -p "$pid" 2>/dev/null | grep -qv Z; }
kill -TERM "$pid" 2>/dev/null || exit 0
i=0
while running; do
  i=$((i + 1))
  if [ $i -gt $((secs * 10)) ]; then
    echo "$pid didn't stop in ${secs}s; killing it" >&2
    kill -KILL "$pid" 2>/dev/null
    break
  fi
  sleep 0.1
done
exit 0
