#!/bin/sh
# Checks the Usage tab end to end in a throwaway Crew: fixture Claude Code
# and Codex logs in a temp HOME, a fake claude, live limits off, and the
# window driven through `crew-mcp --control`. The real ~/.crew, ~/.claude,
# ~/.codex and Keychain are never touched.
#
#   cargo build -p crewd -p crew-mcp && cargo build -p crew-app --features ui-control
#   scripts/e2e-usage.sh [work folder]
#
# Prints each step and PASS, or the step that failed. Screenshots go in
# the work folder.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/debug"
E="${1:-$(mktemp -d /tmp/crew-usage.XXXXXX)}"
# Only a folder this script made before is cleared, never anything else.
if [ -e "$E" ] && [ ! -e "$E/.crew-e2e-usage" ] && [ -n "$(ls -A "$E")" ]; then
  echo "$E isn't empty and wasn't made by this script. Pick another folder."; exit 2
fi
rm -rf "$E"
mkdir -p "$E/bin"
touch "$E/.crew-e2e-usage"
E=$(cd "$E" && pwd -P)

for b in crewd crew-mcp crew-app; do
  [ -x "$BIN/$b" ] || { echo "Build $b first (see the top of this script)."; exit 2; }
done

status=0
python3 -I - "$ROOT" "$E" "$BIN" <<'PY' || status=$?
import json, os, shutil, signal, socket, struct, subprocess, sys, time

root, work, bin_dir = sys.argv[1], sys.argv[2], sys.argv[3]
prices = json.load(open(os.path.join(root, "crates/crew-core/src/usage/prices.json")))["models"]
step_name = "setup"
procs = []
mcp = None

failing = False

def fail(why):
    global failing
    print(f"FAIL at {step_name}: {why}")
    if mcp is not None and not failing:
        failing = True
        try:
            open(os.path.join(work, "fail-snapshot.txt"), "w").write(mcp.ui("ui_snapshot", {}))
            mcp.shot("fail.png")
            print(f"   the window then: {work}/fail-snapshot.txt and fail.png")
        except Exception as e:
            print(f"   (no snapshot: {e})")
    stop_all()
    sys.exit(1)

def step(name):
    global step_name
    step_name = name
    print(f"== {name}")

def stop_all():
    for p in procs:
        if p.poll() is None:
            p.send_signal(signal.SIGTERM)
            try:
                p.wait(10)
            except subprocess.TimeoutExpired:
                p.kill()

def iso(t):
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(t)) + ".000Z"

# --- Fixture logs ----------------------------------------------------------

DAY = 86400
now = time.time()
expected = {"cost": 0, "tokens": 0}

def cost_of(model, inp, cache_read, cache_write, out):
    p = prices.get(model)
    if p is None:
        return 0
    micros = lambda n, usd: n * usd
    return round(micros(inp, p["input"]) + micros(cache_read, p["cacheRead"])
                 + micros(cache_write, p["cacheWrite5m"]) + micros(out, p["output"]))

def claude_line(session, mid, model, t, inp, cache_read, cache_write, out):
    expected["cost"] += cost_of(model, inp, cache_read, cache_write, out)
    expected["tokens"] += inp + cache_read + cache_write + out
    return json.dumps({"type": "assistant", "sessionId": session, "timestamp": iso(t),
        "message": {"id": mid, "model": model, "usage": {
            "input_tokens": inp, "cache_read_input_tokens": cache_read,
            "cache_creation_input_tokens": cache_write,
            "cache_creation": {"ephemeral_5m_input_tokens": cache_write, "ephemeral_1h_input_tokens": 0},
            "output_tokens": out}}})

def setup_home(home, padded):
    projects = os.path.join(home, ".claude/projects/-work-demo")
    os.makedirs(projects, exist_ok=True)
    for i in range(10):
        session = f"term-{i:02d}"
        days_ago = i % 9
        t = now - days_ago * DAY - 3600 - i * 60
        model = ["claude-opus-5", "claude-sonnet-5-5"][i % 2]
        lines = [claude_line(session, f"m-{i}-{k}", model, t + k * 120,
                             40_000 + 9_000 * i, 300_000 + 50_000 * k, 20_000, 6_000 + 500 * i)
                 for k in range(3)]
        if i == 7:
            lines.append(claude_line(session, f"m-{i}-old", "claude-opus-4-1", t + 600,
                                     10_000, 0, 0, 2_000))
        open(os.path.join(projects, f"{session}.jsonl"), "w").write("\n".join(lines) + "\n")
    if padded:
        pad = json.dumps({"type": "user", "message": {"role": "user", "content": "x" * 1000}})
        with open(os.path.join(projects, "big-session.jsonl"), "w") as f:
            for _ in range(40_000):
                f.write(pad + "\n")
            f.write(claude_line("big-session", "m-big", "claude-sonnet-5-5", now - 7200,
                                120_000, 2_000_000, 50_000, 30_000) + "\n")
    day = time.strftime("%Y/%m/%d", time.localtime(now))
    codex = os.path.join(home, ".codex/sessions", day)
    os.makedirs(codex, exist_ok=True)
    rec = lambda rid, t, inp, cached, out: json.dumps({"timestamp": iso(t), "type": "token_usage_record",
        "payload": {"session_id": "cx-1", "response_id": rid, "usage": {
            "input_tokens": inp, "cached_input_tokens": cached, "output_tokens": out}}})
    lines = [json.dumps({"timestamp": iso(now - 5400), "type": "turn_context", "payload": {"model": "gpt-5.6-sol"}})]
    for k, (inp, cached, out) in enumerate([(400_000, 250_000, 12_000), (300_000, 200_000, 9_000)]):
        lines.append(rec(f"r{k}", now - 5400 + k * 300, inp, cached, out))
        expected["cost"] += cost_of("gpt-5.6-sol", inp - cached, cached, 0, out)
        expected["tokens"] += inp + out
    open(os.path.join(codex, "rollout-a.jsonl"), "w").write("\n".join(lines) + "\n")

home = os.path.join(work, "home")
setup_home(home, padded=True)
first_expected = dict(expected)

# A fake claude: says how much of the plan is used, and logs its own usage.
fake = os.path.join(work, "bin/claude")
reset5, reset7 = int(now + 3 * 3600), int(now + 3 * DAY)
crew_line = claude_line("SID", "msg-crew-PID", "claude-sonnet-5-5", now, 150_000, 400_000, 30_000, 12_000)
crew_cost = cost_of("claude-sonnet-5-5", 150_000, 400_000, 30_000, 12_000)
rate = json.dumps({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "unifiedWindows": {
    "five_hour": {"utilization": 0.37, "resetsAt": reset5},
    "seven_day": {"utilization": 0.61, "resetsAt": reset7}}}})
open(fake, "w").write(f"""#!/bin/sh
case "$1" in --version) echo '9.9.9 (Claude Code)'; exit 0;; esac
SID=s-$$
while [ $# -gt 0 ]; do [ "$1" = --session-id ] && SID="$2"; shift; done
cat > /dev/null &
LINE=$(printf '%s' '{crew_line}' | sed "s/\\"SID\\"/\\"$SID\\"/; s/msg-crew-PID/msg-crew-$$/")
printf '%s\\n' "$LINE" >> '{home}/.claude/projects/-work-demo/'"$SID".jsonl
printf '%s\\n' '{{"type":"system","subtype":"init","session_id":"'"$SID"'","model":"claude-sonnet-5-5","cwd":"'"$PWD"'"}}'
printf '%s\\n' '{rate}'
printf '%s\\n' '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"Hello! Done."}}],"usage":{{"input_tokens":150000,"output_tokens":12000}}}}}}'
printf '%s\\n' '{{"type":"result","subtype":"success","is_error":false,"result":"Hello! Done.","duration_ms":1000,"num_turns":1,"session_id":"'"$SID"'"}}'
""")
os.chmod(fake, 0o755)
subprocess.run(["git", "init", "-q", "-b", "main", os.path.join(work, "demo")], check=True)
subprocess.run(["git", "-C", os.path.join(work, "demo"), "-c", "user.name=crew", "-c", "user.email=crew@example.com",
                "commit", "-q", "--allow-empty", "-m", "start"], check=True)

def env_for(home, crew_home, **extra):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CLAUDE_", "CODEX_", "CREW_"))}
    env.update({"HOME": home, "CREW_HOME": crew_home, "CREW_CLAUDE_BIN": fake,
                "CREW_CLAUDE_HOME": os.path.join(home, ".claude"), "CODEX_HOME": os.path.join(home, ".codex"),
                "CREW_LIVE_LIMITS": "off", "CREW_USAGE_SCAN_PAUSE_MS": "1000", "CREW_REDUCE_MOTION": "0"})
    env.update(extra)
    return env

def start_crewd(home, crew_home, log, **extra):
    os.makedirs(crew_home, exist_ok=True)
    p = subprocess.Popen([os.path.join(bin_dir, "crewd")], env=env_for(home, crew_home, **extra),
                         stdout=open(os.path.join(work, log), "w"), stderr=subprocess.STDOUT)
    procs.append(p)
    end = time.time() + 15
    while not os.path.exists(os.path.join(crew_home, "crewd.sock")):
        if time.time() > end:
            fail(f"crewd didn't start: {log}")
        time.sleep(0.1)
    return p

def start_app(home, crew_home, log, **extra):
    p = subprocess.Popen([os.path.join(bin_dir, "crew-app")], env=env_for(home, crew_home, **extra),
                         stdout=open(os.path.join(work, log), "w"), stderr=subprocess.STDOUT)
    procs.append(p)
    return p

class Crewd:
    def __init__(self, crew_home):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(os.path.join(crew_home, "crewd.sock"))
        self.n = 0
        self.ask({"type": "hello", "version": 23})
    def ask(self, req):
        self.n += 1
        body = json.dumps({"type": "request", "id": self.n, "req": req}).encode()
        self.s.sendall(struct.pack(">I", len(body)) + body)
        while True:
            size = struct.unpack(">I", self._read(4))[0]
            msg = json.loads(self._read(size))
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

class Mcp:
    def __init__(self, crew_home):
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
                out.append({"id": parts[0], "label": " | ".join(parts[1:-2]), "details": parts[-2], "at": parts[-1]})
        return out
    def element(self, id_):
        return next((el for el in self.elements(id_) if el["id"] == id_), None)
    def label(self, id_):
        return (self.element(id_) or {}).get("label", "")
    def details(self, id_):
        return (self.element(id_) or {}).get("details", "")
    def has(self, id_):
        return self.element(id_) is not None
    def wait(self, id_, gone=False, secs=20):
        until(f"{id_} {'to go' if gone else 'to show'}", lambda: self.has(id_) != gone, secs)
    def click(self, id_):
        self.ui("ui_click", {"id": id_})
    def scroll(self, dy):
        self.ui("ui_scroll", {"id": "running-main", "dy": dy})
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

def money(text):
    head = text.split(" ", 1)[0]
    if not head.startswith("$"):
        fail(f"{text!r} is not money")
    return round(float(head[1:].replace(",", "")) * 1e6)

def open_usage(m):
    until("the window", lambda: not m.call("ui_snapshot", {"contains": "sidebar"}, ok=False)[1], 30)
    m.ui("ui_press", {"keys": "cmd-2"})
    m.wait("running-tab-usage")
    m.click("running-tab-usage")
    m.wait("usage-card-total")

try:
    crew_home = os.path.join(work, "h")
    start_crewd(home, crew_home, "crewd.log")
    person = Crewd(crew_home)
    project = person.ask({"type": "create_project", "name": "demo", "root": os.path.join(work, "demo"), "main_branch": "main"})
    channel = person.ask({"type": "create_channel", "project": project, "name": "general"})
    person.ask({"type": "create_agent", "spec": {"name": "Forge", "role": "", "runtime": "claude_code",
        "model": "claude-sonnet-5-5", "instructions": "", "permission_mode": "read_only", "allowed_tools": []}})
    person.ask({"type": "set_control", "on": True})
    start_app(home, crew_home, "app.log")
    mcp = Mcp(crew_home)

    step("1. the first scan shows its progress")
    open_usage(mcp)
    mcp.wait("usage-scan-claude")
    first = mcp.label("usage-scan-claude")
    if not (first.startswith("Reading your Claude Code history… ") and first.endswith("%")):
        fail(f"scan line {first!r}")
    mcp.shot("scan.png")
    w0 = mcp.element("usage-scan-claude-bar-fill")
    time.sleep(2.5)
    w1 = mcp.element("usage-scan-claude-bar-fill")
    if w0 and w1 and w0["at"] == w1["at"] and mcp.has("usage-scan-claude"):
        fail(f"the scan bar did not grow: {w0['at']} then {w1['at']}")

    step("2. the scan ends and the totals are in")
    mcp.wait("usage-scan-claude", gone=True, secs=60)
    until("the total", lambda: money(mcp.details("usage-card-total")) > 0)
    if money(mcp.details("usage-card-crew")) != 0:
        fail(f"Crew before any run: {mcp.details('usage-card-crew')}")

    step("3. a Crew run is tagged and every breakdown adds up")
    thread = person.ask({"type": "create_thread", "channel": channel, "title": "Say hello", "first_line": False})
    person.ask({"type": "post_message", "thread": thread, "body": "@Forge hello", "skill": None, "model_override": None})
    until("Crew's share", lambda: money(mcp.details("usage-card-crew")) > 0, 30)
    def local_midnights(days):
        t = time.localtime(time.time())
        midnight = time.mktime((t.tm_year, t.tm_mon, t.tm_mday, 0, 0, 0, 0, 0, -1))
        out = [midnight]
        while len(out) < days:
            p = time.localtime(out[0] - 3600)
            out.insert(0, time.mktime((p.tm_year, p.tm_mon, p.tm_mday, 0, 0, 0, 0, 0, -1)))
        return [int(x * 1000) for x in out]
    def summary(days=30):
        return person.ask({"type": "usage_summary", "day_starts_ms": local_midnights(days), "until_ms": int(time.time() * 1000)})
    s = summary()
    crew = s["crew"]["cost_micros"]
    if not (crew == sum(a["cost_micros"] for a in s["agents"]) == sum(p["cost_micros"] for p in s["projects"])):
        fail(f"Crew {crew} vs agents and projects: {s['agents']} {s['projects']}")
    if s["totals"]["cost_micros"] < crew:
        fail("Crew is more than the total")
    # Each time the fake claude runs (the Crew run, and the run that names the thread) it logs once.
    projects = os.path.join(home, ".claude/projects/-work-demo")
    runs = len([f for f in os.listdir(projects) if not f.startswith(("term-", "big-"))])
    want = first_expected["cost"] + crew_cost * runs
    if abs(s["totals"]["cost_micros"] - want) > 20:
        fail(f"total {s['totals']['cost_micros']} but the logs say {want}")
    if s["unpriced"] != ["claude-opus-4-1"]:
        fail(f"unpriced {s['unpriced']}")

    step("4. limits come from the last run while live limits are off")
    until("the session window", lambda: mcp.details("usage-limit-claude-session").startswith("37%"))
    src = mcp.label("usage-limit-source-claude")
    if not src.startswith("From the last run at "):
        fail(f"source line {src!r}")
    if mcp.has("usage-limit-codex-session"):
        fail("a Codex window with no Codex run")
    if mcp.label("usage-limit-source-codex") != "No limits yet. They show after a run.":
        fail(f"Codex source {mcp.label('usage-limit-source-codex')!r}")
    time.sleep(0.6)
    mcp.shot("limits.png")
    mcp.scroll(-700)
    time.sleep(0.6)
    mcp.shot("lower.png")
    mcp.scroll(-900)
    time.sleep(0.6)
    mcp.shot("bottom.png")
    mcp.scroll(3000)

    step("5. ranges and units ask again and stay in order")
    def pick(key, chart):
        mcp.click(f"usage-range-{key}")
        until(f"{key} selected", lambda: mcp.label(f"usage-range-{key}").endswith("(selected)"))
        until(f"the {chart} chart", lambda: mcp.label("usage-chart") == chart)
        time.sleep(1.5)
        return money(mcp.details("usage-card-total"))
    today = pick("today", "Cost per hour")
    month = pick("month", "Cost per day")
    everything = pick("all", "Cost per day")
    week = pick("week", "Cost per day")
    if not (today <= week <= month <= everything):
        fail(f"Today {today}, 7 days {week}, 30 days {month}, All {everything}")
    mcp.click("usage-unit-tokens")
    until("tokens", lambda: mcp.label("usage-chart") == "Tokens per day")
    if mcp.details("usage-card-total").startswith("$"):
        fail(f"tokens still in dollars: {mcp.details('usage-card-total')}")
    mcp.click("usage-unit-cost")
    until("cost", lambda: mcp.label("usage-chart") == "Cost per day")

    step("6. every breakdown opens on its own, and a thread row opens its thread")
    mcp.scroll(-3000)
    time.sleep(0.4)
    for key in ["models", "agents", "projects", "threads", "jobs"]:
        mcp.click(f"usage-breakdown-{key}")
        until(f"{key} open", lambda: mcp.label(f"usage-breakdown-{key}").endswith("(selected)"))
        open_ = [k for k in ["models", "agents", "projects", "threads", "jobs"]
                 if mcp.label(f"usage-breakdown-{k}").endswith("(selected)")]
        if open_ != [key]:
            fail(f"open breakdowns {open_}")
        note = "usage-everything" if key == "models" else "usage-crew-only"
        if not mcp.has(note):
            fail(f"{key} has no {note}")
    mcp.click("usage-breakdown-threads")
    row = f"usage-thread-{thread}"
    mcp.wait(row)
    mcp.scroll(-3000)
    time.sleep(0.6)
    mcp.shot("breakdown-threads.png")
    mcp.click(row)
    until("the thread", lambda: mcp.label("thread-title") == "Say hello")
    mcp.ui("ui_press", {"keys": "cmd-2"})
    mcp.wait("running-tab-usage")
    mcp.click("running-tab-usage")
    mcp.wait("usage-card-total")

    step("7. the live limits switch reaches crewd")
    mcp.click("title-settings")
    mcp.wait("settings-nav-general")
    mcp.click("settings-nav-general")
    mcp.wait("settings-live-limits")
    mcp.ui("ui_scroll", {"id": "settings", "dy": -2000})
    time.sleep(0.4)
    # CREW_LIVE_LIMITS=off leaves crewd without credentials or network; the setting itself starts on.
    if mcp.details("settings-live-limits") != "on":
        fail(f"the switch says {mcp.details('settings-live-limits')!r}")
    mcp.click("settings-live-limits")
    until("crewd to say off", lambda: not person.ask({"type": "usage_limits"})["live"])
    mcp.click("settings-live-limits")
    until("crewd to say on", lambda: person.ask({"type": "usage_limits"})["live"])
    mcp.ui("ui_press", {"keys": "cmd-2"})

    step("8. a scan stopped halfway carries on where it was")
    home2, crew_home2 = os.path.join(work, "home2"), os.path.join(work, "h2")
    shutil.copytree(home, home2)
    days = local_midnights(30)
    until_ms = int(time.time() * 1000)
    whole = person.ask({"type": "usage_summary", "day_starts_ms": days, "until_ms": until_ms})["totals"]
    first_run = start_crewd(home2, crew_home2, "crewd2.log")
    time.sleep(3)
    first_run.kill()
    first_run.wait()
    os.remove(os.path.join(crew_home2, "crewd.sock"))
    start_crewd(home2, crew_home2, "crewd2b.log")
    again = Crewd(crew_home2)
    last = {}
    def caught_up():
        s = again.ask({"type": "usage_summary", "day_starts_ms": days, "until_ms": until_ms})
        last["totals"] = s["totals"]
        same = (s["totals"]["cost_micros"], s["totals"]["tokens"]) == (whole["cost_micros"], whole["tokens"])
        return not s["scan"] and same
    end = time.time() + 90
    while not caught_up():
        if time.time() > end:
            fail(f"resumed {last['totals']} but whole {whole}")
        time.sleep(0.5)

    step("9. under Reduce Motion everything is at its end on the first frame")
    app = next(p for p in procs if p.args == [os.path.join(bin_dir, "crew-app")])
    app.terminate()
    app.wait(10)
    start_app(home, crew_home, "app2.log", CREW_REDUCE_MOTION="1")
    time.sleep(1)
    open_usage(mcp)
    mcp.wait("usage-limit-claude-session-fill")
    a = mcp.element("usage-limit-claude-session-fill")["at"]
    time.sleep(0.05)
    b = mcp.element("usage-limit-claude-session-fill")["at"]
    if a != b:
        fail(f"the bar moved under Reduce Motion: {a} then {b}")
    mcp.shot("reduce-motion.png")

    step("10. a Mac with no logs says so, with no NaN anywhere")
    for p in procs:
        if p.args == [os.path.join(bin_dir, "crew-app")] and p.poll() is None:
            p.terminate()
            p.wait(10)
    home3, crew_home3 = os.path.join(work, "home3"), os.path.join(work, "h3")
    os.makedirs(home3)
    start_crewd(home3, crew_home3, "crewd3.log")
    Crewd(crew_home3).ask({"type": "set_control", "on": True})
    start_app(home3, crew_home3, "app3.log")
    mcp = Mcp(crew_home3)
    open_usage(mcp)
    mcp.wait("usage-empty")
    if mcp.label("usage-empty") != "No usage yet":
        fail(f"empty state {mcp.label('usage-empty')!r}")
    if "NaN" in mcp.ui("ui_snapshot", {"hidden": True}):
        fail("NaN on an empty Mac")
    mcp.shot("empty.png")
    print("PASS")
finally:
    stop_all()
PY
"$ROOT/scripts/leftovers.sh" "$E/" || status=1
exit $status
