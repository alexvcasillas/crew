#!/bin/sh
# A new thread's worktree arrives with the project's build folders cloned:
# a Swift package's `.build`, but never its Python `.venv`. Runs in a
# throwaway home with a fake `claude`; the real ~/.crew is never touched.
#
#   cargo build -p crewd -p crew-mcp && cargo build -p crew-app --features ui-control
#   scripts/e2e-build-folders.sh [work folder]
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/debug"
E="${1:-$(mktemp -d "${TMPDIR:-/tmp}/crew-e2e-bf.XXXXXX")}"
rm -rf "$E"
mkdir -p "$E/bin" "$E/h"
E=$(cd "$E" && pwd -P)
HOME_DIR="$E/h"

for b in crewd crew-mcp crew-app; do
  [ -x "$BIN/$b" ] || { echo "Build $b first (see the top of this script)."; exit 2; }
done
cat > "$E/bin/claude" <<EOF
#!/bin/sh
exec '$ROOT/crates/crewd/tests/fake/claude_ok.sh' '$ROOT/crates/crew-core/tests/fixtures/claude/read_file.jsonl'
EOF
chmod +x "$E/bin/claude"

echo "== a Swift package with a Python venv, both built"
q() { git -c user.name=crew -c user.email=crew@example.com "$@"; }
P="$E/demo"
mkdir -p "$P"
(cd "$P" && swift package init --type executable --name Demo >/dev/null)
printf '[project]\nname = "demo"\nversion = "0"\n' > "$P/pyproject.toml"
printf '.build/\n.venv/\n' > "$P/.gitignore"
q -C "$P" init -q -b main
q -C "$P" add -A
q -C "$P" commit -q -m start
(cd "$P" && nice -n 10 swift build -q && python3 -m venv .venv)

export CREW_HOME="$HOME_DIR" CREW_CLAUDE_BIN="$E/bin/claude" PATH="$E/bin:$PATH"
export CREW_USAGE_SCAN=off CREW_LIVE_LIMITS=off
nice -n 10 "$BIN/crewd" > "$E/crewd.log" 2>&1 &
CREWD=$!
trap 'kill $CREWD 2>/dev/null || true' EXIT INT TERM
i=0
until [ -S "$HOME_DIR/crewd.sock" ]; do
  i=$((i + 1)); [ $i -gt 100 ] && { echo "crewd didn't start: $E/crewd.log"; exit 1; }
  sleep 0.1
done

python3 -I - "$BIN" "$HOME_DIR" "$E" <<'PY'
import json, os, socket, struct, subprocess, sys, time

bin_dir, home, work = sys.argv[1], sys.argv[2], sys.argv[3]
demo = os.path.join(work, "demo")

def fail(why):
    print(f"FAIL: {why}")
    sys.exit(1)

class Crewd:
    def __init__(self):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(os.path.join(home, "crewd.sock"))
        self.n = 0
        self.ask({"type": "hello", "version": 25})
    def ask(self, req):
        self.n += 1
        body = json.dumps({"type": "request", "id": self.n, "req": req}).encode()
        self.s.sendall(struct.pack(">I", len(body)) + body)
        while True:
            msg = json.loads(self._read(struct.unpack(">I", self._read(4))[0]))
            if msg.get("type") == "response" and msg.get("id") == self.n:
                if "Err" in msg["result"]:
                    fail(f"crewd refused {req['type']}: {msg['result']['Err']}")
                return msg["result"].get("Ok")
    def _read(self, n):
        out = b""
        while len(out) < n:
            got = self.s.recv(n - len(out))
            if not got:
                fail("crewd closed the connection")
            out += got
        return out

def until(what, check, secs=30):
    end = time.time() + secs
    while time.time() < end:
        if check():
            return
        time.sleep(0.2)
    fail(f"timed out waiting for {what}")

c = Crewd()
project = c.ask({"type": "create_project", "name": "demo", "root": demo, "main_branch": "main"})
channel = c.ask({"type": "create_channel", "project": project, "name": "general"})
c.ask({"type": "create_agent", "spec": {"name": "Forge", "role": "Builds", "runtime": "claude_code",
       "model": "claude-haiku-4-5", "instructions": "", "permission_mode": "edit_files",
       "allowed_tools": [], "handoff_policy": None, "handoff_budget": None, "max_run_minutes": 5}})

print("== Crew detects .build, not .venv")
found = c.ask({"type": "build_folders", "project": project})
print(f"   detected {found['detected']}")
if found["detected"] != [".build"]:
    fail(f"detected {found['detected']}")

print("== a new thread's worktree")
thread = c.ask({"type": "create_thread", "channel": channel, "title": "Try it"})
c.ask({"type": "post_message", "thread": thread, "body": "@Forge look"})
wt = os.path.join(home, "worktrees/demo/try-it")
until("the worktree's .build", lambda: os.path.isdir(os.path.join(wt, ".build")))
if os.path.exists(os.path.join(wt, ".venv")):
    fail("the venv was cloned")
print("   .build cloned, .venv not")
status = subprocess.run(["git", "-C", wt, "status", "--porcelain"], capture_output=True, text=True).stdout
if status.strip():
    fail(f"the clone shows as a change: {status}")

print("== the cloned .build builds from the new path")
start = time.time()
out = subprocess.run(["nice", "-n", "10", "swift", "build", "-q"], cwd=wt, capture_output=True, text=True)
if out.returncode != 0:
    fail(out.stdout + out.stderr)
said = subprocess.run([os.path.join(wt, ".build/debug/Demo")], capture_output=True, text=True).stdout.strip()
print(f"   built in {time.time() - start:.1f}s, says {said!r}")

print("== the setting, in the app")
c.ask({"type": "set_control", "on": True})
app = subprocess.Popen([os.path.join(bin_dir, "crew-app")],
                       stdout=open(os.path.join(work, "app.log"), "w"), stderr=subprocess.STDOUT)
try:
    mcp = subprocess.Popen([os.path.join(bin_dir, "crew-mcp"), "--control"], stdin=subprocess.PIPE,
                           stdout=subprocess.PIPE, text=True, env={**os.environ, "CREW_HOME": home})
    n = [0]
    def rpc(method, params):
        n[0] += 1
        mcp.stdin.write(json.dumps({"jsonrpc": "2.0", "id": n[0], "method": method, "params": params}) + "\n")
        mcp.stdin.flush()
        return json.loads(mcp.stdout.readline())
    def ui(tool, args=None):
        r = rpc("tools/call", {"name": tool, "arguments": args or {}})["result"]
        return r["content"][0].get("text", ""), bool(r.get("isError"))
    rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                       "clientInfo": {"name": "e2e", "version": "1"}})
    until("the window", lambda: not ui("ui_snapshot", {"contains": "sidebar"})[1])
    ui("ui_press", {"keys": "cmd-,"})
    ui("ui_click", {"id": "settings-nav-projects"})
    ui("ui_wait", {"id": "project-build-folders", "timeout_ms": 15000})
    ui("ui_click", {"id": "project-build-folders"})
    said = ui("ui_screenshot")[0]
    os.replace(said.split("Saved at ", 1)[1].rsplit(" (", 1)[0], os.path.join(work, "setting.png"))
    print(f"   screenshot {os.path.join(work, 'setting.png')}")
    mcp.terminate()
finally:
    app.terminate()
    app.wait()
print("PASS")
PY
