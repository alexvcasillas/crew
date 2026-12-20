#!/bin/sh
# A new project's "Who's in #general?" and an empty channel's way to the
# library, end to end through `crew-mcp --control`. Everything runs in a throwaway home with a fake `claude`
# and a local copy of the library; no GitHub URL is reached and the real
# ~/.crew, ~/.claude*, ~/.codex, ~/.grok and ~/.gemini are never read or
# written.
#
#   cargo build -p crewd -p crew-mcp -p crew-app -p crew-library
#   scripts/e2e-onboarding.sh [work folder]
#
# Prints each step and PASS, or the step that failed. Screenshots go in
# the work folder.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/debug"
REAL_HOME=$HOME
E="${1:-$(mktemp -d "${TMPDIR:-/tmp}/crew-onboard.XXXXXX")}"
# Only a folder this script made before is cleared, never anything else.
if [ -e "$E" ] && [ ! -e "$E/.crew-e2e-onboarding" ] && [ -n "$(ls -A "$E")" ]; then
  echo "$E isn't empty and wasn't made by this script. Pick another folder."; exit 2
fi
rm -rf "$E"
mkdir -p "$E/bin" "$E/h" "$E/home/.claude" "$E/home/.codex" "$E/site/api"
touch "$E/.crew-e2e-onboarding"
E=$(cd "$E" && pwd -P)

for b in crewd crew-mcp crew-app library-check; do
  [ -x "$BIN/$b" ] || { echo "Build $b first (see the top of this script)."; exit 2; }
done

# What the real CLIs keep their settings and skills in, to prove nothing changed.
fingerprint() {
  for d in "$REAL_HOME"/.claude "$REAL_HOME"/.claude-* "$REAL_HOME"/.codex "$REAL_HOME"/.grok "$REAL_HOME"/.gemini; do
    [ -d "$d" ] || continue
    # remote-settings.* is Claude Code's own sync of managed settings, written while it runs.
    find "$d" -maxdepth 1 -type f \( -name '*settings*' -o -name 'config*' \) ! -name 'remote-settings*' -exec shasum {} + 2>/dev/null
    [ -d "$d/skills" ] && ls -lA "$d/skills"
  done
  # Claude Code rewrites ~/.claude.json all the time; its MCP servers are what Crew could touch.
  [ -f "$REAL_HOME/.claude.json" ] && /usr/bin/python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); print(json.dumps({k: v.get("mcpServers") for k, v in (d.get("projects") or {}).items()}, sort_keys=True)); print(json.dumps(d.get("mcpServers"), sort_keys=True))' "$REAL_HOME/.claude.json" | shasum
  return 0
}
fingerprint > "$E/fingerprint-before"

cat > "$E/bin/claude" <<'FAKE'
#!/bin/sh
cat > /dev/null &
printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-'$$'","model":"claude-sonnet-4-5","cwd":"'"$PWD"'"}'
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"Done.","duration_ms":10,"num_turns":1,"total_cost_usd":0,"session_id":"s-'$$'"}'
FAKE
chmod +x "$E/bin/claude"
for repo in demo api web; do
  git init -q -b main "$E/$repo"
  git -C "$E/$repo" -c user.name=crew -c user.email=crew@example.com commit -q --allow-empty -m start
done
# The native folder picker can't be driven, so the two folders are recent ones.
printf '{"recent":{"folders":[{"path":"%s/api","kind":{"kind":"repo"}},{"path":"%s/web","kind":{"kind":"repo"}}]}}' \
  "$E" "$E" > "$E/h/app-prefs.json"

SHA=$(printf 'crew-e2e-library' | shasum | cut -c1-40)
mkdir -p "$E/site/raw/$SHA"
cp -R "$ROOT/library" "$E/site/raw/$SHA/library"
echo "$SHA" > "$E/site/api/main"
PORT=$(python3 -I -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')

# Nothing from the caller's environment points at a real CLI or Crew home.
unset CLAUDE_CONFIG_DIR CREW_CODEX_BIN CREW_GROK_BIN CREW_AGY_BIN
export CREW_HOME="$E/h" HOME="$E/home" CREW_CLAUDE_HOME="$E/home/.claude" CODEX_HOME="$E/home/.codex"
export CREW_CLAUDE_BIN="$E/bin/claude" PATH="$E/bin:/usr/bin:/bin:/usr/sbin:/sbin"
export CREW_USAGE_SCAN=off CREW_LIVE_LIMITS=off
# Tall enough for the whole Add project dialog.
export CREW_APP_SIZE=1280x1400
export CREW_LIBRARY_COMMIT_URL="http://127.0.0.1:$PORT/api/main" CREW_LIBRARY_RAW_URL="http://127.0.0.1:$PORT/raw"

"$BIN/crewd" > "$E/crewd.log" 2>&1 &
CREWD=$!
cleanup() {
  status=$?
  trap - EXIT
  # What the driver below started and hasn't stopped itself.
  if [ -f "$E/pids" ]; then
    while read -r pid; do "$ROOT/scripts/stop.sh" "$pid" 10; done < "$E/pids"
  fi
  "$ROOT/scripts/stop.sh" "$CREWD" 15
  "$ROOT/scripts/leftovers.sh" "$E/" || status=1
  HOME=$REAL_HOME fingerprint > "$E/fingerprint-after"
  if cmp -s "$E/fingerprint-before" "$E/fingerprint-after"; then
    echo "PASS the real CLI settings and skills are unchanged"
  else
    echo "FAIL the real CLI settings or skills changed:"; diff "$E/fingerprint-before" "$E/fingerprint-after" || true
    status=1
  fi
  exit $status
}
trap cleanup EXIT
trap 'exit 130' INT TERM
i=0
until [ -S "$E/h/crewd.sock" ]; do
  i=$((i + 1)); [ $i -gt 100 ] && { echo "crewd didn't start: $E/crewd.log"; exit 1; }
  sleep 0.1
done

PROTO=$(sed -n 's/^pub const PROTO_VERSION: u32 = \([0-9]*\);/\1/p' "$ROOT/crates/crew-proto/src/lib.rs")
python3 -I - "$BIN" "$E" "$SHA" "$PORT" "$ROOT/library" "$PROTO" <<'PY'
import json, os, shutil, socket, struct, subprocess, sys, time

bin_dir, work, sha, port, library = sys.argv[1:6]
home = os.path.join(work, "h")
step_name = "setup"
mcp = None

live = []
def save_pids():
    with open(os.path.join(work, "pids"), "w") as f:
        f.writelines(f"{p.pid}\n" for p in live)

def started(p):
    live.append(p); save_pids()
    return p

def stop(p):
    """Stops and reaps p, then forgets its pid so cleanup never signals a reused one."""
    if p.stdin:
        p.stdin.close()
    if p.poll() is None:
        p.terminate()
    p.wait()
    live.remove(p); save_pids()

def fail(why):
    print(f"FAIL at {step_name}: {why}")
    if mcp is not None:
        try:
            r = mcp.rpc("tools/call", {"name": "ui_snapshot", "arguments": {}})["result"]
            open(os.path.join(work, "fail-snapshot.txt"), "w").write(r["content"][0].get("text", ""))
            mcp.shot("fail.png")
            print(f"   the window then: {work}/fail-snapshot.txt and fail.png")
        except Exception as e:
            print(f"   (no snapshot: {e})")
    sys.exit(1)

def step(name):
    global step_name
    step_name = name
    print(f"== {name}")

def ok(what):
    print(f"PASS {what}")

class Crewd:
    def __init__(self):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(os.path.join(home, "crewd.sock"))
        self.n = 0
        self.ask({"type": "hello", "version": int(sys.argv[6])})
    def send(self, req):
        self.n += 1
        body = json.dumps({"type": "request", "id": self.n, "req": req}).encode()
        self.s.sendall(struct.pack(">I", len(body)) + body)
    def next(self):
        size = struct.unpack(">I", self._read(4))[0]
        return json.loads(self._read(size))
    def ask(self, req):
        self.send(req)
        while True:
            msg = self.next()
            if msg.get("type") == "response" and msg.get("id") == self.n:
                result = msg["result"]
                if "Err" in result:
                    fail(f"crewd refused {req['type']}: {result['Err']}")
                return result.get("Ok")
    def _read(self, n):
        out = b""
        while len(out) < n:
            got = self.s.recv(n - len(out))
            if not got:
                fail("crewd closed the connection")
            out += got
        return out

def snapshot():
    c = Crewd()
    c.send({"type": "subscribe_all"})
    while True:
        msg = c.next()
        if msg.get("type") == "snapshot":
            c.s.close()
            return msg

def agents():
    return [a for a in snapshot()["agents"] if not a.get("deleted_at")]

class Mcp:
    def __init__(self):
        self.p = started(subprocess.Popen([os.path.join(bin_dir, "crew-mcp"), "--control"],
                                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True))
        self.n = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": "e2e", "version": "1"}})
    def rpc(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method,
                                       "params": params}) + "\n")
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
        for line in self.ui("ui_snapshot", {"contains": contains}).splitlines()[1:]:
            parts = line.split(" | ")
            if len(parts) >= 4:
                out.append({"id": parts[0], "label": " | ".join(parts[1:-2]), "details": parts[-2]})
        return out
    def element(self, id_):
        return next((el for el in self.elements(id_) if el["id"] == id_), None)
    def label(self, id_):
        el = self.element(id_)
        return el and el["label"]
    def wait(self, id_, gone=False):
        self.call("ui_wait", {"id": id_, "gone": gone, "timeout_ms": 20000})
    def click(self, id_):
        self.wait(id_)
        self.ui("ui_click", {"id": id_})
    def shot(self, name):
        said = self.ui("ui_screenshot")
        path = said.split("Saved at ", 1)[1].rsplit(" (", 1)[0]
        os.replace(path, os.path.join(work, name))
        print(f"   screenshot {os.path.join(work, name)}")

def until(what, check, secs=20):
    end = time.time() + secs
    while time.time() < end:
        got = check()
        if got:
            return got
        time.sleep(0.2)
    fail(f"timed out waiting for {what}")

app = None
def launch():
    global app, mcp
    app = started(subprocess.Popen([os.path.join(bin_dir, "crew-app")],
                                   stdout=open(os.path.join(work, "app.log"), "a"),
                                   stderr=subprocess.STDOUT))
    mcp = Mcp()
    until("the window", lambda: not mcp.call("ui_snapshot", {"contains": "zz-none"}, ok=False)[1], 30)

def site():
    return started(subprocess.Popen([sys.executable, "-I", "-m", "http.server", port, "--bind", "127.0.0.1",
                                     "--directory", os.path.join(work, "site")],
                                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))


server = site()
person = Crewd()
person.ask({"type": "set_control", "on": True})
assert os.environ["HOME"] == os.path.join(work, "home"), "HOME is the throwaway one"

def names_in(channel):
    by_id = {a["id"]: a["spec"]["name"] for a in agents()}
    return [by_id.get(m) for m in person.ask({"type": "channel_agents", "channel": channel})]

def general_of(root):
    def found():
        snap = snapshot()
        project = next((p["id"] for p in snap["projects"] if p["root"] == root), None)
        return project and next((c["id"] for c in snap["channels"]
                                 if c["project"] == project and c["name"] == "general"), None)
    return until(f"#general of {root}", found)

def add_recent(n):
    mcp.click("sidebar-projects-add")
    mcp.wait("add-project-drop")
    rows = [el["id"] for el in mcp.elements("add-project-recent")]
    if len(rows) <= n:
        fail(f"recent folders {rows}")
    mcp.click(rows[n])
    mcp.wait("general-team")

step("1. first launch, then a project")
launch()
mcp.wait("first-launch-card-scout")
until("Scout Added", lambda: mcp.label("first-launch-card-scout") == "Scout Added")
project = person.ask({"type": "create_project", "name": "demo", "root": os.path.join(work, "demo"),
                      "main_branch": "main"})
person.ask({"type": "create_channel", "project": project, "name": "general"})
mcp.click("first-launch-skip")
mcp.click("settings-back")
crew = sorted(a["spec"]["name"] for a in agents())
if crew != ["Forge", "Scout", "Sentinel"]:
    fail(f"agents {crew}")
ok("three starters")

step("2. Add project asks who's in #general")
add_recent(0)
mcp.wait("template-security-pass")
if mcp.label("add-project-heading") != "Add api":
    fail(f"heading {mcp.label('add-project-heading')}")
if mcp.label("general-everyone") != "Everyone you have (selected)":
    fail(f"default {mcp.label('general-everyone')}")
for id_ in ["general-team-hint", "general-empty", "general-more", "template-ship-a-feature"]:
    mcp.wait(id_)
mcp.shot("1-add-project.png")
mcp.click("template-security-pass")
until("Security pass picked", lambda: "(selected)" in (mcp.label("template-security-pass") or ""))
if mcp.label("template-status") != "Adds Security Engineer from the library":
    fail(f"status {mcp.label('template-status')}")
mcp.shot("2-add-project-team.png")
mcp.click("dialog-confirm")
api_general = general_of(os.path.join(work, "api"))
got = sorted(names_in(api_general))
if got != ["Security-Engineer", "Sentinel"]:
    fail(f"api #general {got}")
ok("api added with Security Engineer from the library and Sentinel in #general")

step("3. the empty #general names its team and offers more")
until("the team name", lambda: mcp.label("bring-in-label") == "In this channel · Security pass")
for id_ in ["bring-in-settings", "need-someone-title", "need-someone-browse", "add-team-ship-a-feature"]:
    mcp.wait(id_)
if mcp.element("add-team-security-pass"):
    fail("offers the team the channel has")
mcp.shot("3-empty-channel.png")
mcp.click("add-team-ship-a-feature")
until("Forge in the channel", lambda: "Forge" in names_in(api_general))
got = sorted(names_in(api_general))
if got != ["Forge", "Security-Engineer", "Sentinel"]:
    fail(f"after adding a team {got}")
mcp.wait("add-team-ship-a-feature", gone=True)
mcp.shot("4-empty-channel-added.png")
ok("Ship a feature added Forge; the chip went")

step("4. offline: only Everyone you have and Start empty")
stop(server)
shutil.rmtree(os.path.join(home, "library"), ignore_errors=True)
add_recent(1)
until("the library's answer", lambda: mcp.element("general-more") is None
      and mcp.element("template-ship-a-feature") is None, 30)
mcp.wait("general-everyone")
mcp.wait("general-empty")
mcp.shot("5-add-project-offline.png")
mcp.ui("ui_press", {"keys": "enter"})
web_general = general_of(os.path.join(work, "web"))
web = next(c for c in snapshot()["channels"] if c["id"] == web_general)
if web.get("own_agents") or names_in(web_general):
    fail(f"web #general isn't an everyone channel: {web}")
for agent in agents():
    mcp.wait(f"bring-in-{agent['id']}")
mcp.shot("6-everyone-general.png")
ok("Enter added web with everyone, offline, and Bring in lists them all")
stop(mcp.p)
stop(app)
PY
