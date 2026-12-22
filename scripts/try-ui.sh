#!/bin/sh
# Starts a throwaway Crew to look at a change by eye: a fake agent, a
# project with one finished thread, and the app with window control on.
# The real ~/.crew is never touched. Ctrl-C stops it.
#
#   cargo build -p crewd -p crew-mcp -p crew-app
#   scripts/try-ui.sh [work folder]
#
# Then drive it, from another shell or an agent:
#
#   CREW_HOME=<work>/h target/debug/crew-mcp --control
#
# and call ui_snapshot, ui_click, ui_screenshot... An agent attaches what
# it saw to its reply with the attach_image tool.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/debug"
E="${1:-$(mktemp -d /tmp/crew-try.XXXXXX)}"
# Only a folder this script made before is cleared, never anything else.
if [ -e "$E" ] && [ ! -e "$E/.crew-try" ] && [ -n "$(ls -A "$E")" ]; then
  echo "$E isn't empty and wasn't made by this script. Pick another folder."; exit 2
fi
rm -rf "$E"
mkdir -p "$E/bin" "$E/h"
touch "$E/.crew-try"
E=$(cd "$E" && pwd -P)

for b in crewd crew-mcp crew-app; do
  [ -x "$BIN/$b" ] || { echo "Build $b first (see the top of this script)."; exit 2; }
done
# A fake agent that answers every message at once.
cat > "$E/bin/claude" <<'FAKE'
#!/bin/sh
cat > /dev/null &
printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-'$$'","model":"claude-sonnet-4-5","cwd":"'"$PWD"'"}'
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"Hello! Done."}],"usage":{"input_tokens":1200,"output_tokens":300}}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"Hello! Done.","duration_ms":1000,"num_turns":1,"total_cost_usd":0.12,"session_id":"s-'$$'"}'
FAKE
chmod +x "$E/bin/claude"
git init -q -b main "$E/demo"
git -C "$E/demo" -c user.name=crew -c user.email=crew@example.com commit -q --allow-empty -m start

# Started from an agent's run, it would pass that agent's Compact at to its own runs.
unset CLAUDE_CODE_AUTO_COMPACT_WINDOW
export CREW_HOME="$E/h" CREW_CLAUDE_BIN="$E/bin/claude"
# Your real Claude Code and Codex logs, Keychain and limits stay out unless you say so.
export CREW_USAGE_SCAN="${CREW_USAGE_SCAN:-off}" CREW_LIVE_LIMITS="${CREW_LIVE_LIMITS:-off}"
"$BIN/crewd" > "$E/crewd.log" 2>&1 &
CREWD=$!
APP=""
trap 'kill $APP $CREWD 2>/dev/null || true' EXIT INT TERM
i=0
until [ -S "$E/h/crewd.sock" ]; do
  i=$((i + 1)); [ $i -gt 100 ] && { echo "crewd didn't start: $E/crewd.log"; exit 1; }
  sleep 0.1
done

PROTO=$(sed -n 's/^pub const PROTO_VERSION: u32 = \([0-9]*\);/\1/p' "$ROOT/crates/crew-proto/src/lib.rs")
python3 -I - "$E/h" "$E/demo" "$PROTO" <<'PY'
import json, os, socket, struct, sys, time
home, demo, proto = sys.argv[1], sys.argv[2], int(sys.argv[3])
s = socket.socket(socket.AF_UNIX); s.connect(os.path.join(home, "crewd.sock")); n = 0
def read(k):
    out = b""
    while len(out) < k:
        out += s.recv(k - len(out))
    return out
def ask(req):
    global n; n += 1
    body = json.dumps({"type": "request", "id": n, "req": req}).encode()
    s.sendall(struct.pack(">I", len(body)) + body)
    while True:
        msg = json.loads(read(struct.unpack(">I", read(4))[0]))
        if msg.get("type") == "response" and msg.get("id") == n:
            r = msg["result"]
            if "Err" in r:
                sys.exit(f"crewd refused {req['type']}: {r['Err']}")
            return r.get("Ok")
ask({"type": "hello", "version": proto})
project = ask({"type": "create_project", "name": "demo", "root": demo, "main_branch": "main"})
channel = ask({"type": "create_channel", "project": project, "name": "general"})
for name in ["Forge", "Sentinel"]:
    ask({"type": "create_agent", "spec": {"name": name, "role": "", "runtime": "claude_code", "model": "claude-sonnet-4-5",
         "instructions": "", "permission_mode": "read_only", "allowed_tools": []}})
ask({"type": "set_control", "on": True})
thread = ask({"type": "create_thread", "channel": channel, "title": "First thread", "first_line": False})
ask({"type": "post_message", "thread": thread, "body": "@Forge say hello", "skill": None, "model_override": None})
PY

"$BIN/crew-app" > "$E/app.log" 2>&1 &
APP=$!
echo "Crew is up. Drive it with:"
echo "  CREW_HOME=$E/h $BIN/crew-mcp --control"
echo "Ctrl-C to stop."
wait "$APP"
