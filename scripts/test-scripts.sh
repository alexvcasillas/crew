#!/bin/sh
# Checks scripts/test.sh: it leaves fakes of other runs alone, and Ctrl-C still checks for
# leftovers and removes its temp folder.
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
W=$(mktemp -d)
W=$(cd "$W" && pwd -P)
fail() { echo "FAIL: $*" >&2; exit 1; }
detach() { perl -e 'use POSIX; fork and exit; POSIX::setsid(); exec @ARGV' "$@"; }
pid_of() {
  i=0
  until [ -s "$1" ]; do
    i=$((i + 1)); [ $i -gt 100 ] && fail "nothing wrote $1"
    sleep 0.1
  done
  cat "$1"
}

# A cargo stand-in that notes its TMPDIR and pid, then waits.
cat > "$W/cargo" <<EOF
#!/bin/sh
echo "\$TMPDIR" > '$W/tmpdir'
echo \$\$ > '$W/cargo.pid'
exec sleep "\${CARGO_SLEEP:-0}"
EOF
chmod +x "$W/cargo"

echo "== a fake of this checkout outside the run is left alone"
detach sh -c "echo \$\$ > '$W/outside.pid'; exec '$ROOT/crates/crewd/tests/fake/claude_sleeps.sh'"
outside=$(pid_of "$W/outside.pid")
CREW_TEST_CARGO="$W/cargo" "$ROOT/scripts/test.sh" > "$W/run1.log" 2>&1
alive=0
kill -0 "$outside" 2>/dev/null && alive=1
kill -KILL -- "-$outside" 2>/dev/null
[ $alive = 1 ] || fail "scripts/test.sh killed a fake it didn't start: $(cat "$W/run1.log")"

echo "== Ctrl-C still checks and cleans up"
rm -f "$W/tmpdir" "$W/cargo.pid"
detach sh -c "echo \$\$ > '$W/run.pid'; CARGO_SLEEP=60 CREW_TEST_CARGO='$W/cargo' exec '$ROOT/scripts/test.sh' > '$W/run2.log' 2>&1"
run=$(pid_of "$W/run.pid")
pid_of "$W/cargo.pid" > /dev/null
tmp=$(cat "$W/tmpdir")
# A terminal sends it to the whole group.
kill -INT -- "-$run"
i=0
while kill -0 "$run" 2>/dev/null; do
  i=$((i + 1)); [ $i -gt 100 ] && { kill -KILL -- "-$run"; fail "scripts/test.sh didn't stop on Ctrl-C"; }
  sleep 0.1
done
[ ! -e "$tmp" ] || fail "Ctrl-C left $tmp behind"
grep -q "leftovers checked" "$W/run2.log" || fail "Ctrl-C skipped the leftover check: $(cat "$W/run2.log")"

echo "== a process that ignores SIGTERM is killed after the time given"
sh -c 'trap "" TERM; while :; do sleep 1; done' &
stubborn=$!
started=$(date +%s)
"$ROOT/scripts/stop.sh" "$stubborn" 2 || fail "scripts/stop.sh failed"
took=$(($(date +%s) - started))
gone=1
ps -o stat= -p "$stubborn" | grep -qv Z && gone=0
kill -KILL "$stubborn" 2>/dev/null
[ $gone = 1 ] || fail "scripts/stop.sh left $stubborn running"
[ $took -le 5 ] || fail "scripts/stop.sh took ${took}s"

echo "== context-check --dry-run prints both commands and runs neither"
cat > "$W/crewd" <<'EOF'
#!/bin/sh
cat <<'VARS'
MODEL='opus'
CWD='/'
RUNTIME=claude_code
MCP_FILE=''
ENV_NAMES='CREW_RUN_ID TMPDIR'
CREW_CMD=('claude' '-p' '--strict-mcp-config' '--' 'Reply with just the word hi.')
VARS
EOF
chmod +x "$W/crewd"
out=$(CREWD_BIN="$W/crewd" PATH="/nonexistent:/usr/bin:/bin" "$ROOT/scripts/context-check.sh" --dry-run --db /dev/null Forge 2>&1) \
  || fail "context-check --dry-run failed: $out"
echo "$out" | grep -q "^bare: claude -p --output-format json --no-session-persistence --model opus" \
  || fail "no bare command: $out"
echo "$out" | grep -q "^crew: claude -p --strict-mcp-config --no-session-persistence -- " \
  || fail "no crew command: $out"

echo "== context-check --json keeps what it measured for the context meter"
mkdir -p "$W/bin"
cat > "$W/bin/claude" <<'EOF2'
#!/bin/sh
[ "$1" = --version ] && { echo "2.1.348 (Claude Code)"; exit 0; }
echo '{"type":"result","usage":{"input_tokens":100,"cache_read_input_tokens":900}}'
EOF2
chmod +x "$W/bin/claude"
echo '[{"runtime":"codex","cli_version":"0.1.0","model":"m","bare":1,"crew":1,"measured_at":"2026-01-01"}]' > "$W/ctx.json"
out=$(CREWD_BIN="$W/crewd" PATH="$W/bin:/usr/bin:/bin" "$ROOT/scripts/context-check.sh" --db /dev/null --runs 1 --json "$W/ctx.json" Forge 2>&1) \
  || fail "context-check --json failed: $out"
python3 -I - "$W/ctx.json" <<'EOF2' || fail "context-check --json wrote $(cat "$W/ctx.json")"
import datetime, json, sys
rows = {r["runtime"]: r for r in json.load(open(sys.argv[1]))}
assert rows["codex"]["bare"] == 1, rows
c = rows["claude_code"]
assert (c["cli_version"], c["model"], c["bare"], c["crew"]) == ("2.1.348", "opus", 1000, 1000), c
assert c["measured_at"] == datetime.date.today().isoformat(), c
EOF2
# A CLI that ignores --version and runs a turn: its cost is no version.
cat > "$W/bin/claude" <<'EOF2'
#!/bin/sh
echo '{"type":"result","total_cost_usd":0.12,"usage":{"input_tokens":100,"cache_read_input_tokens":900}}'
EOF2
out=$(CREWD_BIN="$W/crewd" PATH="$W/bin:/usr/bin:/bin" "$ROOT/scripts/context-check.sh" --db /dev/null --runs 1 --json "$W/ctx.json" Forge 2>&1) \
  || fail "context-check --json failed: $out"
python3 -I - "$W/ctx.json" <<'EOF2' || fail "context-check read a version from a turn: $(cat "$W/ctx.json")"
import json, sys
rows = {r["runtime"]: r for r in json.load(open(sys.argv[1]))}
assert rows["claude_code"]["cli_version"] == "unknown", rows["claude_code"]
EOF2

rm -rf "$W"
echo PASS
