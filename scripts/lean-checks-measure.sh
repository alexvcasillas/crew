#!/bin/sh
# Measures what Lean checks save: one agent task run twice in a throwaway
# Crew, once with the agent's checks off and once on, printing context tokens
# per turn from the CLI's own usage. Each run is a real, paid CLI run.
#
#   cargo build -p crewd -p crew-mcp
#   scripts/lean-checks-measure.sh [model] [work folder]     (model: haiku)
#
# The project is a scratch pnpm project whose fake `pnpm test` prints a long
# jest log with one failure until src/sum.js is fixed. The real ~/.crew is
# never touched; the CLI signs in as it always does.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/debug"
MODEL="${1:-haiku}"
E="${2:-$(mktemp -d "${TMPDIR:-/tmp}/crew-measure.XXXXXX")}"
if [ -e "$E" ] && [ ! -e "$E/.crew-measure" ] && [ -n "$(ls -A "$E")" ]; then
  echo "$E isn't empty and wasn't made by this script. Pick another folder."; exit 2
fi
rm -rf "$E"
mkdir -p "$E/bin"
touch "$E/.crew-measure"
E=$(cd "$E" && pwd -P)
for b in crewd crew-mcp; do
  [ -x "$BIN/$b" ] || { echo "Build $b first (see the top of this script)."; exit 2; }
done

# 300 passing suites and one failure, as a mid-sized jest project prints.
cat > "$E/bin/pnpm" <<'FAKE'
#!/bin/sh
case "$1" in run|test|jest) ;; *) exit 0 ;; esac
i=1
while [ $i -le 300 ]; do
  echo "PASS src/feature$i/feature$i.test.js"
  echo "  ✓ renders feature $i (3 ms)"
  echo "  ✓ handles empty input for feature $i (1 ms)"
  i=$((i + 1))
done
if grep -q 'a - b' src/sum.js; then
  cat <<'LOG'
FAIL src/sum.test.js
  ● adds two numbers

    expect(received).toBe(expected) // Object.is equality

    Expected: 5
    Received: -1

      2 | test('adds two numbers', () => {
    > 3 |   expect(sum(2, 3)).toBe(5);
        |                     ^

      at Object.<anonymous> (src/sum.test.js:3:21)

Test Suites: 1 failed, 300 passed, 301 total
Tests:       1 failed, 600 passed, 601 total
Time:        14.2 s
LOG
  exit 1
fi
echo "PASS src/sum.test.js"
echo "Test Suites: 301 passed, 301 total"
echo "Tests:       601 passed, 601 total"
FAKE
chmod +x "$E/bin/pnpm"
# npm and npx stand in too, so nothing reaches the network.
cp "$E/bin/pnpm" "$E/bin/npm"
cp "$E/bin/pnpm" "$E/bin/npx"

for name in off on; do
  D="$E/$name"
  mkdir -p "$D/src"
  printf '{\n  "scripts": {"test": "jest"},\n  "devDependencies": {"jest": "30.0.0"}\n}\n' > "$D/package.json"
  : > "$D/pnpm-lock.yaml"
  echo 'module.exports = (a, b) => a - b;' > "$D/src/sum.js"
  printf "const sum = require('./sum');\ntest('adds two numbers', () => {\n  expect(sum(2, 3)).toBe(5);\n});\n" > "$D/src/sum.test.js"
  git init -q -b main "$D"
  git -C "$D" add .
  git -C "$D" -c user.name=crew -c user.email=crew@example.com -c commit.gpgsign=false commit -q -m start
done

python3 -I -u - "$E" "$BIN" "$MODEL" <<'PY'
import json, os, socket, sqlite3, struct, subprocess, sys, time

work, bin_dir, model = sys.argv[1:]
crew_home = os.path.join(work, "h")
os.makedirs(crew_home, exist_ok=True)
env = {k: v for k, v in os.environ.items() if not k.startswith("CREW_")}
env.update({"CREW_HOME": crew_home, "PATH": os.path.join(work, "bin") + ":" + os.environ["PATH"],
            "CREW_LIVE_LIMITS": "off", "CREW_USAGE_SCAN": "off"})
crewd = subprocess.Popen([os.path.join(bin_dir, "crewd")], env=env,
                         stdout=open(os.path.join(work, "crewd.log"), "w"), stderr=subprocess.STDOUT)
TASK = ("Dependencies are installed. Run the project's tests, fix the cause of the failing test in src/, "
        "then run the tests again to confirm. Reply in one sentence.")

class Crewd:
    def __init__(self):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(os.path.join(crew_home, "crewd.sock"))
        self.n = 0
        self.ask({"type": "hello", "version": 26})
    def ask(self, req):
        self.n += 1
        body = json.dumps({"type": "request", "id": self.n, "req": req}).encode()
        self.s.sendall(struct.pack(">I", len(body)) + body)
        while True:
            msg = json.loads(self._read(struct.unpack(">I", self._read(4))[0]))
            if msg.get("type") == "response" and msg.get("id") == self.n:
                if "Err" in msg["result"]:
                    raise SystemExit(f"crewd refused {req['type']}: {msg['result']['Err']}")
                return msg["result"].get("Ok")
    def _read(self, n):
        out = b""
        while len(out) < n:
            got = self.s.recv(n - len(out))
            if not got:
                raise SystemExit("crewd closed the connection")
            out += got
        return out

def turns(run):
    db = sqlite3.connect(os.path.join(crew_home, "crew.db"))
    out, shell, tools = [], 0, []
    for (body,) in db.execute("SELECT body FROM events WHERE run_id = ? ORDER BY seq", (run,)):
        e = json.loads(body)
        if e.get("type") == "usage":
            out.append(e["context_tokens"])
        elif e.get("type") == "tool_call":
            tools.append(e.get("name"))
    return out, tools

try:
    end = time.time() + 15
    while not os.path.exists(os.path.join(crew_home, "crewd.sock")):
        if time.time() > end:
            raise SystemExit("crewd didn't start")
        time.sleep(0.1)
    c = Crewd()
    agent = c.ask({"type": "create_agent", "spec": {"name": "Forge", "role": "", "runtime": "claude_code",
        "model": model, "instructions": "", "permission_mode": "edit_files",
        "allowed_tools": ["Bash"]}})
    results = {}
    for name in ("off", "on"):
        project = c.ask({"type": "create_project", "name": name, "root": os.path.join(work, name),
                         "main_branch": "main"})
        found = c.ask({"type": "project_checks", "project": project})
        c.ask({"type": "set_project_checks", "project": project, "checks": found["checks"]})
        settings = c.ask({"type": "agent_checks", "agent": agent})
        settings["on"] = name == "on"
        c.ask({"type": "set_agent_checks", "agent": agent, "checks": settings})
        channel = c.ask({"type": "create_channel", "project": project, "name": "general"})
        thread = c.ask({"type": "create_thread", "channel": channel, "title": "Fix the test", "first_line": False})
        c.ask({"type": "post_message", "thread": thread, "body": "@Forge " + TASK, "skill": None, "model_override": None})
        end = time.time() + 600
        run = None
        while time.time() < end:
            runs = c.ask({"type": "list_runs", "status": None})
            run = next((r for r in runs if r["thread"] == thread and r["status"] in ("done", "failed", "stopped")), None)
            if run:
                break
            time.sleep(1)
        if not run:
            raise SystemExit(f"the {name} run didn't finish")
        per_turn, tools = turns(run["id"])
        results[name] = per_turn
        print(f"checks {name}: {run['status']}, {len(per_turn)} turns, tools {tools}")
        print(f"   context per turn: {per_turn}")
        print(f"   total input: {sum(per_turn)}")
    off, on = results["off"], results["on"]
    if off and on:
        saved = sum(off) - sum(on)
        print(f"first turn: off {off[0]}, on {on[0]} ({on[0] - off[0]:+d})")
        print(f"total input: off {sum(off)}, on {sum(on)} ({-saved:+d}, {saved * 100 / max(sum(off), 1):.0f}% less)")
finally:
    crewd.terminate()
    crewd.wait(10)
PY
