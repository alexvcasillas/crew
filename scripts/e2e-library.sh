#!/bin/sh
# The library end to end, only through `crew-mcp --control`: first launch,
# the list, adding an agent, a skill, a team template, an update, offline
# and a relaunch. Everything runs in a throwaway home with a fake `claude`
# and a local copy of the library; no GitHub URL is reached and the real
# ~/.crew, ~/.claude*, ~/.codex, ~/.grok and ~/.gemini are never read or
# written.
#
#   cargo build -p crewd -p crew-mcp -p crew-app -p crew-library
#   scripts/e2e-library.sh [work folder]
#
# Prints each step and PASS, or the step that failed. Screenshots go in
# the work folder.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/debug"
REAL_HOME=$HOME
E="${1:-$(mktemp -d "${TMPDIR:-/tmp}/crew-lib.XXXXXX")}"
# Only a folder this script made before is cleared, never anything else.
if [ -e "$E" ] && [ ! -e "$E/.crew-e2e-library" ] && [ -n "$(ls -A "$E")" ]; then
  echo "$E isn't empty and wasn't made by this script. Pick another folder."; exit 2
fi
rm -rf "$E"
mkdir -p "$E/bin" "$E/h" "$E/home/.claude" "$E/home/.codex" "$E/site/api"
touch "$E/.crew-e2e-library"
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
git init -q -b main "$E/demo"
git -C "$E/demo" -c user.name=crew -c user.email=crew@example.com commit -q --allow-empty -m start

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

python3 -I - "$BIN" "$E" "$SHA" "$PORT" "$ROOT/library" <<'PY'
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
        self.ask({"type": "hello", "version": 26})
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

def first_line(slug):
    text = open(os.path.join(library, "agents", f"{slug}.md")).read()
    body = text.split("\n---\n", 1)[1] if text.startswith("---\n") else text
    return next(l for l in body.splitlines() if l.strip())

def settings_agents():
    mcp.ui("ui_press", {"keys": "cmd-,"})
    mcp.click("settings-nav-agents")

server = site()
person = Crewd()
person.ask({"type": "set_control", "on": True})
assert os.environ["HOME"] == os.path.join(work, "home"), "HOME is the throwaway one"

step("1. first launch adds the three starters")
launch()
mcp.wait("first-launch-card-scout")
until("Scout Added", lambda: mcp.label("first-launch-card-scout") == "Scout Added")
mcp.shot("1-first-launch.png")
names = {a["spec"]["name"]: a for a in agents()}
if sorted(names) != ["Forge", "Scout", "Sentinel"]:
    fail(f"agents {sorted(names)}")
for slug, name in [("forge", "Forge"), ("sentinel", "Sentinel"), ("scout", "Scout")]:
    if not names[name]["spec"]["instructions"].startswith(first_line(slug)):
        fail(f"{name}'s instructions")
ok("Forge, Sentinel and Scout, with the library's instructions")

step("2. a project, then #general")
project = person.ask({"type": "create_project", "name": "demo", "root": os.path.join(work, "demo"),
                      "main_branch": "main"})
general = person.ask({"type": "create_channel", "project": project, "name": "general"})
mcp.click("first-launch-skip")
mcp.click("settings-back")
mcp.click(f"project-{project}")
mcp.click(f"overview-channel-{general}")
ok("in #general")

step("3. the library list, a preview and an added agent")
settings_agents()
mcp.click("library-open")
mcp.wait("library-row-forge-added")
mcp.shot("2-library-list.png")
mcp.click("library-search")
mcp.ui("ui_type", {"text": "security"})
mcp.click("library-row-security-engineer")
mcp.wait("library-instructions")
mcp.shot("3-library-preview.png")
mcp.click("library-add")
mcp.wait("library-row-security-engineer-added")
added = next((a for a in agents() if a["spec"]["name"] == "Security-Engineer"), None)
if not added or not added["spec"]["instructions"].startswith(first_line("security-engineer")):
    fail("Security Engineer wasn't added")
ok("Security Engineer added, with the Added badge")

step("4. a skill with scripts, installed for Gemini")
mcp.click("library-search")
mcp.ui("ui_press", {"keys": "cmd-a backspace"})
mcp.click("library-tab-skills")
mcp.click("library-row-release-notes")
for id_ in ["library-viewer-scripts/collect-commits.sh", "library-viewer-scripts/format-notes.py",
            "library-warning"]:
    mcp.wait(id_)
mcp.shot("4-skill.png")
mcp.click("library-install-gemini")
mcp.click("library-skill-install")
mcp.wait("library-skill-installed")
gemini = os.path.join(work, "home", ".gemini")
marker = os.path.join(gemini, "config", "skills", "release-notes", ".crew-library")
if not os.path.exists(marker):
    fail(f"no {marker}")
if sorted(os.listdir(gemini)) != ["config"] or os.listdir(os.path.join(gemini, "config")) != ["skills"]:
    fail("something besides the skill was written under .gemini")
if os.path.exists(os.path.join(work, "home", ".claude", "skills", "release-notes")):
    fail("Claude's folder got the Gemini install")
ok("release-notes in Gemini's throwaway skills folder, nothing else under .gemini")

step("5. a channel from the Security pass template")
mcp.click("library-back")
mcp.click("settings-back")
mcp.click(f"project-{project}")
mcp.click("overview-new-channel")
mcp.click("template-security-pass")
until("Security pass picked", lambda: "(selected)" in (mcp.label("template-security-pass") or ""))
mcp.shot("5-templates.png")
# The name field has the focus from the start.
mcp.ui("ui_type", {"text": "security"})
mcp.click("dialog-confirm")
def made():
    return next((c["id"] for c in snapshot()["channels"] if c["name"] == "security"), None)
channel = until("the channel", made)
members = person.ask({"type": "channel_agents", "channel": channel})
by_id = {a["id"]: a["spec"]["name"] for a in agents()}
if sorted(by_id.get(m) for m in members) != ["Security-Engineer", "Sentinel"]:
    fail(f"the channel's agents {members}")
ok("#security with Security Engineer and Sentinel")

step("6. an update, then an edited agent, then Keep mine")
copy = os.path.join(work, "site", "raw", sha, "library")
with open(os.path.join(copy, "agents", "security-engineer.md"), "a") as f:
    f.write("- Also check the lockfile.\n")
subprocess.run([os.path.join(bin_dir, "library-check"), "--root", copy, "--write"], check=True)
settings_agents()
mcp.click("library-open")
mcp.click("library-refresh")
agent = added["id"]
until("the update", lambda: any(u["agent"] == agent for u in person.ask({"type": "library_updates"})))
mcp.click("library-back")
mcp.click(f"settings-agent-{agent}")
mcp.wait("update-notice")
mcp.shot("6-update.png")
spec = next(a for a in agents() if a["id"] == agent)["spec"]
spec["instructions"] += "\n- Also check our Terraform files.\n"
person.ask({"type": "update_agent", "agent": agent, "spec": spec})
forge = names["Forge"]["id"]
mcp.click(f"settings-agent-{forge}")
mcp.click(f"settings-agent-{agent}")
mcp.wait("update-apply-replace")
mcp.shot("7-update-edited.png")
mcp.click("update-keep")
mcp.wait("update-notice", gone=True)
ok("the notice, the edited state, and Keep mine hides it")

step("7. offline: the saved copy, then nothing")
stop(server)
mcp.click("library-open")
mcp.click("library-refresh")
until("the saved copy", lambda: "from the saved copy" in (mcp.label("library-footer") or ""))
shutil.rmtree(os.path.join(home, "library"))
# An open library keeps the list it has; opened again, it has nothing to show.
mcp.click("library-back")
mcp.click("library-open")
mcp.wait("library-offline")
mcp.shot("8-offline.png")
ok("from the saved copy, then Can't reach the library")

step("8. a relaunch adds nothing twice")
stop(mcp.p)
stop(app)
launch()
mcp.wait(f"project-{project}")
got = sorted(a["spec"]["name"] for a in agents())
if got != ["Forge", "Scout", "Security-Engineer", "Sentinel"]:
    fail(f"agents after a relaunch {got}")
ok("four agents, no duplicates")
stop(mcp.p)
stop(app)
PY
