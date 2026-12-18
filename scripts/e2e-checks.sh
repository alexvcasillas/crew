#!/bin/sh
# Checks Lean checks end to end in a throwaway Crew: a pnpm project whose jest
# test fails, a fake pnpm that prints real jest output, a fake claude, and the
# window driven through `crew-mcp --control`. HOME is a temp folder, so the
# real ~/.crew, ~/.claude and ~/.codex are never read or written.
#
#   cargo build -p crewd -p crew-mcp -p crew-app
#   scripts/e2e-checks.sh [work folder]
#
# Prints each step and PASS, or the step that failed. Screenshots of boards
# 1, 3, 5 and 8 go in the work folder.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/debug"
E="${1:-$(mktemp -d "${TMPDIR:-/tmp}/crew-checks.XXXXXX")}"
# Only a folder this script made before is cleared, never anything else.
if [ -e "$E" ] && [ ! -e "$E/.crew-e2e-checks" ] && [ -n "$(ls -A "$E")" ]; then
  echo "$E isn't empty and wasn't made by this script. Pick another folder."; exit 2
fi
rm -rf "$E"
mkdir -p "$E/bin" "$E/home"
touch "$E/.crew-e2e-checks"
E=$(cd "$E" && pwd -P)
for b in crewd crew-mcp crew-app; do
  [ -x "$BIN/$b" ] || { echo "Build $b first (see the top of this script)."; exit 2; }
done
LOGS="$ROOT/crates/crew-core/tests/fixtures/checks/logs"

cat > "$E/bin/claude" <<'FAKE'
#!/bin/sh
cat > /dev/null &
printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-'$$'","model":"claude-sonnet-4-5","cwd":"'"$PWD"'"}'
printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"The refresh call sent the old token. I fixed session.ts and ran the auth tests."}],"usage":{"input_tokens":1200,"output_tokens":300}}}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"The refresh call sent the old token. I fixed session.ts and ran the auth tests.","duration_ms":1000,"num_turns":1,"total_cost_usd":0.12,"session_id":"s-'$$'"}'
FAKE
# pnpm: `add` adds jest-junit; `run test` fails while session.ts has the bug.
cat > "$E/bin/pnpm" <<FAKE
#!/bin/sh
case "\$1" in
  add)
    sed -i '' 's/"jest": "30.0.0"/"jest": "30.0.0", "jest-junit": "16.0.0"/' package.json
    echo "+ jest-junit 16.0.0"; exit 0 ;;
  run)
    if grep -q oldToken src/auth/session.ts; then
      cat "$LOGS/jest-junit.log"
      [ -n "\${JEST_JUNIT_OUTPUT_FILE:-}" ] && cp "$LOGS/jest-junit.xml" "\$JEST_JUNIT_OUTPUT_FILE"
      exit 1
    fi
    echo "PASS src/auth/session.test.cjs"; echo "PASS src/auth/login.test.cjs"
    echo "Tests:       5 passed, 5 total"
    [ -n "\${JEST_JUNIT_OUTPUT_FILE:-}" ] && printf '<testsuites tests="5" failures="0"><testsuite tests="5" failures="0"><testcase classname="a" name="b"/></testsuite></testsuites>' > "\$JEST_JUNIT_OUTPUT_FILE"
    exit 0 ;;
esac
FAKE
chmod +x "$E/bin/claude" "$E/bin/pnpm"

D="$E/web"
mkdir -p "$D/src/auth"
printf '{\n  "scripts": {"test": "jest", "build": "tsc -p ."},\n  "devDependencies": {"jest": "30.0.0", "typescript": "5.0.0"}\n}\n' > "$D/package.json"
: > "$D/pnpm-lock.yaml"
echo 'export const refresh = (s) => send(s.oldToken);' > "$D/src/auth/session.ts"
git init -q -b main "$D"
git -C "$D" add .
git -C "$D" -c user.name=crew -c user.email=crew@example.com -c commit.gpgsign=false commit -q -m start

status=0
python3 -I - "$E" "$BIN" <<'PY' || status=$?
import json, os, socket, struct, subprocess, sys, time

work, bin_dir = sys.argv[1], sys.argv[2]
home, crew_home, demo = os.path.join(work, "home"), os.path.join(work, "h"), os.path.join(work, "web")
procs, mcp, step_name = [], None, "setup"

def fail(why):
    print(f"FAIL at {step_name}: {why}")
    if mcp is not None:
        try:
            open(os.path.join(work, "fail-snapshot.txt"), "w").write(mcp.ui("ui_snapshot", {}))
            mcp.shot("fail.png")
        except Exception:
            pass
    raise SystemExit(1)

def step(name):
    global step_name
    step_name = name
    print(name)

env = {k: v for k, v in os.environ.items() if not k.startswith(("CLAUDE_", "CODEX_", "CREW_"))}
env.update({"HOME": home, "CREW_HOME": crew_home, "CREW_CLAUDE_BIN": os.path.join(work, "bin/claude"),
            "PATH": os.path.join(work, "bin") + ":" + os.environ["PATH"],
            "CREW_LIVE_LIMITS": "off", "CREW_USAGE_SCAN": "off", "CREW_REDUCE_MOTION": "1"})

def start(name):
    p = subprocess.Popen([os.path.join(bin_dir, name)], env=env,
                         stdout=open(os.path.join(work, name + ".log"), "w"), stderr=subprocess.STDOUT)
    procs.append(p)
    return p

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

class Mcp:
    def __init__(self):
        self.p = subprocess.Popen([os.path.join(bin_dir, "crew-mcp"), "--control"], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, text=True, env={**os.environ, "CREW_HOME": crew_home})
        procs.append(self.p)
        self.n = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": "e2e", "version": "1"}})
    def rpc(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}) + "\n")
        self.p.stdin.flush()
        line = self.p.stdout.readline()
        if not line:
            fail("crew-mcp stopped")
        return json.loads(line)
    def call(self, tool, args=None, ok=True):
        r = self.rpc("tools/call", {"name": tool, "arguments": args or {}})["result"]
        text = r["content"][0].get("text", "")
        if ok and r.get("isError"):
            fail(f"{tool} {json.dumps(args)[:120]}: {text[:300]}")
        return text, bool(r.get("isError"))
    def ui(self, tool, args=None):
        return self.call(tool, args)[0]
    def elements(self, contains):
        out = []
        for line in self.ui("ui_snapshot", {"contains": contains, "hidden": True}).splitlines()[1:]:
            parts = line.split(" | ")
            if len(parts) >= 4:
                out.append({"id": parts[0], "label": " | ".join(parts[1:-2])})
        return out
    def labels(self, contains):
        return [e["label"] for e in self.elements(contains)]
    def has(self, id_):
        return any(e["id"] == id_ for e in self.elements(id_))
    def wait(self, id_, secs=20):
        until(f"{id_} to show", lambda: self.has(id_), secs)
    def click(self, id_):
        self.ui("ui_click", {"id": id_})
    def shot(self, name):
        said = self.ui("ui_screenshot")
        path = said.split("Saved at ", 1)[1].rsplit(" (", 1)[0]
        os.replace(path, os.path.join(work, name))
        print(f"   screenshot {os.path.join(work, name)}")
        return os.path.join(work, name)

def until(what, check, secs=20):
    end = time.time() + secs
    while time.time() < end:
        got = check()
        if got:
            return got
        time.sleep(0.2)
    fail(f"timed out waiting for {what}")

try:
    os.makedirs(crew_home, exist_ok=True)
    start("crewd")
    until("crewd", lambda: os.path.exists(os.path.join(crew_home, "crewd.sock")), 15)
    person = Crewd()
    project = person.ask({"type": "create_project", "name": "web", "root": demo, "main_branch": "main"})
    channel = person.ask({"type": "create_channel", "project": project, "name": "general"})
    person.ask({"type": "create_agent", "spec": {"name": "Engineer", "role": "", "runtime": "claude_code",
        "model": "claude-sonnet-5-5", "instructions": "", "permission_mode": "edit_files", "allowed_tools": []}})
    person.ask({"type": "set_control", "on": True})
    start("crew-app")
    mcp = Mcp()
    until("the window", lambda: not mcp.call("ui_snapshot", {"contains": "sidebar"}, ok=False)[1], 30)

    step("1. the first look offers the checks it found")
    mcp.ui("ui_press", {"keys": "cmd-,"})
    mcp.click("settings-nav-projects")
    mcp.click("project-tab-checks")
    mcp.wait("checks-first-look")
    mcp.click("checks-first-look-use")
    mcp.wait("checks-table")
    stored = person.ask({"type": "project_checks", "project": project})
    if not stored.get("checks"):
        fail(f"no checks kept: {json.dumps(stored)[:300]}")

    step("2. the agent's run_tests fails, passes, then comes from cache")
    thread = person.ask({"type": "create_thread", "channel": channel, "title": "Fix token refresh", "first_line": False})
    person.ask({"type": "post_message", "thread": thread, "body": "@Engineer Sessions log people out after an hour. Can you find out why?", "skill": None, "model_override": None})
    def done_run():
        runs = person.ask({"type": "list_runs", "status": None})
        return next((r for r in runs if r["thread"] == thread and r["status"] == "done"), None)
    run = until("the run", done_run, 30)["id"]
    first = person.ask({"type": "run_check", "run": run, "tool": "run_tests"})
    if not first.startswith("Tests failed") or "FAIL src/auth/session.test.cjs" not in first:
        fail(f"first run said {first!r}")
    # The agent works in the thread's own copy of the project.
    copies = []
    for top in (crew_home, home):
        for d, _, files in os.walk(top):
            if d.endswith(os.path.join("src", "auth")) and "session.ts" in files:
                copies.append(os.path.join(d, "session.ts"))
    if not copies:
        fail("the thread's copy of the project wasn't found")
    for c in copies:
        open(c, "w").write("export const refresh = (s) => send(s.token);\n")
    second = person.ask({"type": "run_check", "run": run, "tool": "run_tests"})
    if not second.startswith("Tests passed"):
        fail(f"second run said {second!r}")
    third = person.ask({"type": "run_check", "run": run, "tool": "run_tests"})
    if not third.startswith("Tests: same result as"):
        fail(f"third run said {third!r}")
    print(f"   agent got: {first.splitlines()[0]} / {second} / {third}")

    step("3. Activity shows failed, passed and cached, with chips under the reply")
    mcp.ui("ui_press", {"keys": "escape"})
    mcp.click(f"project-{project}")
    mcp.wait(f"overview-channel-{channel}")
    mcp.click(f"overview-channel-{channel}")
    mcp.wait(f"thread-{thread}")
    mcp.click(f"thread-{thread}")
    mcp.wait("inspector-tab-activity")
    mcp.click("inspector-tab-activity")
    until("three check rows", lambda: len(mcp.elements("check-title")) >= 3)
    titles = mcp.labels("check-title")
    want = ["Tests failed", "Tests passed", "Tests: same as a moment ago"]
    if titles[:3] != want:
        fail(f"rows {titles}")
    head = next(e["id"] for e in mcp.elements("check-title") if e["label"] == "Tests failed").replace("title", "head")
    mcp.click(head)
    mcp.wait(head.replace("head", "counts"))
    chips = mcp.labels("check-chip-")
    if chips != ["Tests: 2 failed", "Tests passed", "Tests · from cache"]:
        fail(f"chips {chips}")
    board5 = mcp.shot("board-5-thread.png")

    step("4. a screenshot read through view_image is made smaller")
    seen = person.ask({"type": "view_image", "run": run, "path": board5, "crop": None})
    print(f"   {seen['original_width']}×{seen['original_height']} became {seen['width']}×{seen['height']}")
    if max(seen["width"], seen["height"]) != 1280:
        fail(f"view_image gave {seen['width']}×{seen['height']}")

    step("5. Projects › Checks shows the runs and the suggestion")
    mcp.ui("ui_press", {"keys": "cmd-,"})
    mcp.click("settings-nav-projects")
    mcp.click("project-tab-checks")
    mcp.wait("check-row-tests")
    until("the last run", lambda: "Passed" in " ".join(mcp.labels("check-last-tests")) or "Failed" in " ".join(mcp.labels("check-last-tests")))
    mcp.shot("board-1-checks.png")

    step("6. installing jest-junit, then Undo")
    before = open(os.path.join(demo, "package.json")).read()
    mcp.click("check-install-tests:jest-junit")
    mcp.wait("check-install-dialog")
    mcp.click("dialog-confirm")
    mcp.wait("check-install-done", 30)
    if "jest-junit" not in open(os.path.join(demo, "package.json")).read():
        fail("package.json wasn't changed")
    mcp.shot("board-3-install.png")
    mcp.click("check-install-undo")
    until("the undo", lambda: open(os.path.join(demo, "package.json")).read() == before)

    step("7. Usage › Savings counts it all")
    mcp.ui("ui_press", {"keys": "escape"})
    mcp.ui("ui_press", {"keys": "cmd-2"})
    mcp.wait("running-tab-usage")
    mcp.click("running-tab-usage")
    mcp.wait("usage-tab-savings")
    mcp.click("usage-tab-savings")
    mcp.wait("savings-kept")
    kept = mcp.labels("savings-kept")[0]
    images = mcp.labels("savings-images")[0]
    print(f"   {kept} / {images}")
    if "~0 tokens" in kept or not images.startswith("Screenshots made smaller 1 "):
        fail(f"savings {kept!r} {images!r}")
    mcp.shot("board-8-savings.png")

    step("8. Block says what it refuses")
    agents = person.ask({"type": "list_agents", "include_deleted": False})
    engineer = next(a for a in agents if a["spec"]["name"] == "Engineer")["id"]
    mcp.ui("ui_press", {"keys": "cmd-,"})
    mcp.click("settings-nav-agents")
    mcp.click(f"settings-agent-{engineer}")
    mcp.wait("agent-checks-on")
    for _ in range(12):
        if not mcp.call("ui_click", {"id": "agent-shell-block"}, ok=False)[1]:
            break
        mcp.call("ui_scroll", {"id": "agent-form", "dy": -400}, ok=False)
    else:
        fail("Block never came on screen")
    mcp.call("ui_scroll", {"id": "agent-form", "dy": -200}, ok=False)
    words = mcp.labels("agent-shell-help")[0]
    print(f"   {words}")
    if "pnpm run test and pnpm test" not in words:
        fail(f"block help {words!r}")
    mcp.shot("block-help.png")
    print("PASS")
finally:
    for p in reversed(procs):
        p.terminate()
    for p in procs:
        try:
            p.wait(5)
        except Exception:
            p.kill()
PY
exit $status
