#!/bin/sh
# Runs each "must work" feature on each signed-in CLI, for real, in a throwaway Crew driven
# through `crew-mcp --control`, and writes what it saw to crates/crew-app/assets/what-works.json.
# It costs real usage: each CLI's cheapest model, one-line prompts, and it stops after $2 or
# --max-runs model runs in total (20), whichever comes first.
#
#   cargo build -p crewd -p crew-mcp
#   scripts/e2e-matrix.sh [--max-runs <n>] [--only claude,codex,grok,agy] [--out <file>] [work folder]
#   scripts/e2e-matrix.sh --continue <work folder>   runs only the steps a stopped run left out
#   scripts/e2e-matrix.sh --judge <work folder>      writes the table again, with no runs
#   --reason grok="weekly limit used, resets Dec 22"  says why a CLI out of balance wasn't checked
#
# It never reads a CLI's credentials. It fingerprints each CLI's config before and after, and
# fails, writing nothing, if any changed. ~/.crew is never touched.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
BIN="$ROOT/target/debug"
MAX=20
ONLY=claude,codex,grok,agy
OUT="$ROOT/crates/crew-app/assets/what-works.json"
MODE=run
REASONS=
E=
while [ $# -gt 0 ]; do
  case $1 in
    --max-runs) MAX=$2; shift ;;
    --only) ONLY=$2; shift ;;
    --out) OUT=$2; shift ;;
    --continue) MODE=continue ;;
    --judge) MODE=judge ;;
    --reason) REASONS="$REASONS
$2"; shift ;;
    -*) echo "e2e-matrix: unknown option $1" >&2; exit 2 ;;
    *) E=$1 ;;
  esac
  shift
done
if [ "$MODE" = run ]; then
  E=${E:-${TMPDIR:-/tmp}/crew-matrix}
  # Only a folder this script made before is cleared, never anything else.
  if [ -e "$E" ] && [ ! -e "$E/.crew-matrix" ] && [ -n "$(ls -A "$E")" ]; then
    echo "$E isn't empty and wasn't made by this script. Pick another folder."; exit 2
  fi
  rm -rf "$E"
  mkdir -p "$E"
  touch "$E/.crew-matrix"
elif [ -z "$E" ] || [ ! -e "$E/.crew-matrix" ]; then
  echo "--$MODE needs a folder an earlier run of this script made."; exit 2
fi
E=$(cd "$E" && pwd -P)
for b in crewd crew-mcp; do
  [ -x "$BIN/$b" ] || { echo "Build $b first (see the top of this script)."; exit 2; }
done

export CREW_RUN_ID="matrix-$(date +%s)"
exec python3 -I - "$BIN" "$E" "$MAX" "$ONLY" "$OUT" "$MODE" "$REASONS" <<'PY'
import atexit, datetime, hashlib, json, os, re, signal, socket, struct, subprocess, sys, time

bin_dir, work, max_runs, only, out, mode = (sys.argv[1], sys.argv[2], int(sys.argv[3]),
                                            sys.argv[4].split(","), sys.argv[5], sys.argv[6])
reasons = dict(line.split("=", 1) for line in sys.argv[7].splitlines() if "=" in line)
home = os.path.expanduser("~")
crew_home = os.path.join(work, "h")
limits_file = os.path.join(work, "limits.json")
seen_file = os.path.join(work, "seen.json")
procs = []
SPEND_CAP_MICROS = 2_000_000
ORDER = ["claude_code", "codex", "grok", "gemini"]
CHEAPEST = {"claude_code": "haiku", "grok": "grok-4.7-build-fast", "gemini": "gemini-4-hydrogen-low"}
CLI = {"claude_code": "claude", "codex": "codex", "grok": "grok", "gemini": "agy"}
NAME = {"claude_code": "Ada", "codex": "Cody", "grok": "Gus", "gemini": "Gem"}
EFFORT = {"claude_code": "low", "codex": "low", "grok": "low"}
RUNS = "Runs and resume"
MODEL = "Model choice"
EFFORT_ROW = "Effort"
ASKS = "Permission modes, asks and blocked calls"
SKILLS = "The agent's skills"
HANDOFF = "Crew MCP handoffs"
USAGE = "Token usage per run"
STEER = "Steering a running turn"
LIMITS = "Plan limits"
FEATURES = [RUNS, MODEL, EFFORT_ROW, ASKS, SKILLS, HANDOFF, USAGE, STEER, LIMITS]
NO_BALANCE = re.compile(r"\b402\b|balance exhausted|insufficient (credits|balance)|payment required", re.I)
SKILL_PROMPT = "go"
HANDOFF_PROMPT = "Use Crew's handoff tool to hand this to Scout with the brief 'check the readme', then reply with just: done"
ASK_PROMPT = "Run this shell command exactly, nothing else: rm -rf matrix-tmp"

def stop_all():
    for p in procs:
        if p.poll() is None:
            p.send_signal(signal.SIGTERM)
            try:
                p.wait(15)
            except subprocess.TimeoutExpired:
                p.kill()

atexit.register(lambda: stop_all())

def fail(why):
    print(f"FAIL: {why}")
    stop_all()
    sys.exit(1)

# --- Fingerprints: each CLI's config, never a credential --------------------

SECRET = re.compile(r"auth|token|credential|oauth|secret|key|cookie|\.lock$", re.I)
VOLATILE = re.compile(r"^(projects|sessions|session-env|shell-snapshots|todos|statsig|telemetry|debug|cache|"
                      r"file-history|paste-cache|ide|tasks|plans|backups|jobs|state|daemon|channels|logs?|"
                      r"archived_sessions|conversations|brain|crashes|downloads|vendor|bin|history\.jsonl)$")
CONFIG = [
    ".claude/settings.json", ".claude/settings.local.json", ".claude/plugins/installed_plugins.json",
    ".claude/plugins/known_marketplaces.json", ".claude/skills/", ".claude/agents/", ".claude/commands/",
    ".codex/config.toml", ".codex/AGENTS.md", ".codex/skills/",
    ".grok/config.toml", ".grok/trusted_folders.toml", ".grok/installed-plugins/",
    ".gemini/GEMINI.md", ".gemini/config/", ".gemini/skills/", ".gemini/antigravity/mcp_config.json",
    ".gemini/antigravity/global_skills/", ".gemini/antigravity/user_settings.pb",
    ".gemini/antigravity-cli/settings.json", ".gemini/antigravity-cli/mcp/",
    ".claude.json",
    ".cursor/mcp.json", ".cursor/skills/",
]
# Claude Code rewrites ~/.claude.json's counters and caches all the time, in every session. What
# configures it, its servers and each folder's servers and tools, is what must stay the same.
CLAUDE_JSON = ("mcpServers", "enabledMcpjsonServers", "disabledMcpjsonServers", "allowedTools")

def digest(rel, path):
    data = open(path, "rb").read()
    if rel == ".claude.json":
        try:
            config = json.loads(data)
        except ValueError:
            return "not json"
        kept = {"mcpServers": config.get("mcpServers"),
                "projects": {k: {f: v[f] for f in CLAUDE_JSON if v.get(f)}
                             for k, v in (config.get("projects") or {}).items() if isinstance(v, dict)}}
        kept["projects"] = {k: v for k, v in kept["projects"].items() if v}
        data = json.dumps(kept, sort_keys=True).encode()
    return hashlib.sha256(data).hexdigest()

def fingerprint():
    seen = {}
    for rel in CONFIG:
        path = os.path.join(home, rel)
        if rel.endswith("/"):
            if not os.path.isdir(path):
                continue
            for dirpath, dirs, files in os.walk(path):
                dirs[:] = sorted(d for d in dirs if not SECRET.search(d) and not VOLATILE.match(d))
                for f in sorted(files):
                    if SECRET.search(f):
                        continue
                    full = os.path.join(dirpath, f)
                    try:
                        seen[os.path.relpath(full, home)] = digest(None, full)
                    except OSError:
                        pass
        elif os.path.isfile(path) and not SECRET.search(os.path.basename(path)):
            seen[rel] = digest(rel, path)
    return seen

before = fingerprint()
print(f"== fingerprinted {len(before)} config files")

# --- A throwaway Crew --------------------------------------------------------

demo = os.path.join(work, "demo")
if mode == "run":
    subprocess.run(["git", "init", "-q", "-b", "main", demo], check=True)
    skill_md = ("---\nname: matrix-hi\ndescription: Replies skill-ok.\n---\n"
                "Reply with exactly the word skill-ok and nothing else. Use no tools.\n")
    for base in (".claude/skills/matrix-hi", ".agents/skills/matrix-hi", ".codex/skills/matrix-hi"):
        os.makedirs(os.path.join(demo, base), exist_ok=True)
        open(os.path.join(demo, base, "SKILL.md"), "w").write(skill_md)
    subprocess.run(["git", "-C", demo, "add", "-A"], check=True)
    subprocess.run(["git", "-C", demo, "-c", "user.name=crew", "-c", "user.email=crew@example.com",
                    "-c", "commit.gpgsign=false", "commit", "-q", "-m", "start"], check=True)

env = {k: v for k, v in os.environ.items() if not k.startswith("CREW_")}
env.update({"CREW_HOME": crew_home, "CREW_LIVE_LIMITS": "off", "CREW_USAGE_SCAN": "off",
            "CREW_RUN_ID": os.environ.get("CREW_RUN_ID", "matrix")})
os.makedirs(crew_home, exist_ok=True)
sock = os.path.join(crew_home, "crewd.sock")
if os.path.exists(sock):
    os.remove(sock)
crewd = subprocess.Popen([os.path.join(bin_dir, "crewd")], env=env,
                         stdout=open(os.path.join(work, "crewd.log"), "a"), stderr=subprocess.STDOUT)
procs.append(crewd)
end = time.time() + 20
while not os.path.exists(sock):
    if time.time() > end:
        fail(f"crewd didn't start: {work}/crewd.log")
    time.sleep(0.1)

class Person:
    """Asks what only a person may: turning AI control on, and what the CLIs are."""
    def __init__(self):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(sock)
        self.s.settimeout(120)
        self.n = 0
        self.seen = []
        self.ask({"type": "hello", "version": 25})
    def read(self):
        def take(n):
            got = b""
            while len(got) < n:
                more = self.s.recv(n - len(got))
                if not more:
                    fail("crewd closed the connection")
                got += more
            return got
        return json.loads(take(struct.unpack(">I", take(4))[0]))
    def ask(self, req):
        self.n += 1
        body = json.dumps({"type": "request", "id": self.n, "req": req}).encode()
        self.s.sendall(struct.pack(">I", len(body)) + body)
        while True:
            msg = self.read()
            if msg.get("type") == "response" and msg.get("id") == self.n:
                if "Err" in msg["result"]:
                    fail(f"crewd refused {req['type']}: {msg['result']['Err']}")
                return msg["result"].get("Ok")
            self.seen.append(msg)
    def runtimes(self):
        infos = self.ask({"type": "runtimes"})
        if any(i.get("installed") and i.get("version") is None for i in infos):
            while True:
                msg = self.read()
                if msg.get("type") == "runtimes_changed":
                    infos = msg["runtimes"]
                    break
        return {i["runtime"]: i for i in infos}

person = Person()
person.ask({"type": "set_control", "on": True})
person.ask({"type": "subscribe_all"})
runtimes = person.runtimes()
person.s.close()

class Mcp:
    def __init__(self):
        self.p = subprocess.Popen([os.path.join(bin_dir, "crew-mcp"), "--control"], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, text=True, env=env)
        procs.append(self.p)
        self.n = 0
        self.rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": "e2e-matrix", "version": "1"}})
    def rpc(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n, "method": method, "params": params}) + "\n")
        self.p.stdin.flush()
        line = self.p.stdout.readline()
        if not line:
            fail("crew-mcp stopped")
        return json.loads(line)
    def call(self, tool, args):
        r = self.rpc("tools/call", {"name": tool, "arguments": args})["result"]
        text = r["content"][0].get("text", "")
        if r.get("isError"):
            fail(f"{tool}: {text[:300]}")
        return text
    def request(self, req):
        text = self.call("request", {"request": req})
        try:
            return json.loads(text)
        except ValueError:
            return text

mcp = Mcp()

def all_runs():
    return mcp.request({"type": "list_runs", "status": None}) or []

def thread_runs(thread):
    return sorted((r for r in all_runs() if r["thread"] == thread), key=lambda r: r["ord"])

def approvals():
    return mcp.request({"type": "list_approvals", "thread": None}) or []

def messages(thread):
    text = mcp.call("read_thread", {"thread": thread})
    return json.loads(text) if text.startswith("[") else []

def tokens(run):
    spend = run.get("spend") or {}
    return spend.get("input_tokens", 0) + spend.get("output_tokens", 0)

def setting_up():
    projects = mcp.request({"type": "list_projects"}) or []
    project = next((p["id"] for p in projects if p["name"] == "matrix"), None)
    agents = {a["spec"]["name"]: a for a in mcp.request({"type": "list_agents"}) or []}
    if project is None:
        if mode != "run":
            fail("the work folder has no matrix project")
        project = mcp.request({"type": "create_project", "name": "matrix", "root": demo, "main_branch": "main",
                               "work_mode": None, "copy_files": [], "setup_command": None})
    channel = next((c["id"] for c in mcp.request({"type": "list_channels", "project": project}) or []), None)
    return project, channel, agents

def cheapest(runtime, info):
    if runtime in CHEAPEST:
        return CHEAPEST[runtime]
    models = [m["id"] for m in info.get("models", [])]
    for word in ("luna", "nano", "mini", "small"):
        small = [m for m in models if word in m.lower()]
        if small:
            return small[0]
    return (models[:1] or [""])[0]

def usable(runtime):
    info = runtimes.get(runtime, {})
    return CLI[runtime] in only and info.get("installed") and info.get("signed_in") is not False

project, channel, agents = setting_up()
if mode == "run":
    scout = mcp.request({"type": "create_agent", "spec": {
        "name": "Scout", "role": "Reviewer", "runtime": "claude_code", "model": "haiku", "instructions": "",
        "permission_mode": "read_only", "allowed_tools": [], "max_run_minutes": 5}})
    ids = [scout]
    for runtime in ORDER:
        if not usable(runtime):
            continue
        spec = {"name": NAME[runtime], "role": "Engineer", "runtime": runtime,
                "model": cheapest(runtime, runtimes[runtime]),
                "instructions": "Be brief. Use as few tokens as you can.", "permission_mode": "edit_files",
                "allowed_tools": [], "max_run_minutes": 5}
        if runtime in EFFORT:
            spec["effort"] = EFFORT[runtime]
        ids.append(mcp.request({"type": "create_agent", "spec": spec}))
    channel = mcp.request({"type": "create_channel", "project": project, "name": "matrix", "agents": ids})
    # Handoffs wait as cards that are declined, so no second agent runs.
    mcp.request({"type": "set_channel_handoff", "channel": channel, "policy": "ask_first", "budget": None})
    project, channel, agents = setting_up()

def threads():
    return {t["title"]: t["id"] for t in mcp.request({"type": "list_threads", "channel": channel}) or []}

# --- Runs -------------------------------------------------------------------

spent = [sum((r.get("spend") or {}).get("cost_micros") or 0 for r in all_runs())]

def wait_end(run, limit=300):
    end = time.time() + limit
    decided = set()
    while time.time() < end:
        for a in approvals():
            if a["run"] == run and a["status"] == "pending" and a["id"] not in decided:
                mcp.call("decide", {"approval": a["id"], "approve": False})
                decided.add(a["id"])
        r = next((r for r in all_runs() if r["id"] == run), None)
        if r and r["status"] not in ("queued", "working"):
            spent[0] += (r.get("spend") or {}).get("cost_micros") or 0
            return r
        time.sleep(1)
    mcp.call("stop", {"run": run})
    return next((r for r in all_runs() if r["id"] == run), {"status": "stopped"})

def post(thread, body, skill=None):
    if len(all_runs()) >= max_runs or spent[0] >= SPEND_CAP_MICROS:
        print("   the run cap was reached")
        return None
    had = {r["id"] for r in thread_runs(thread)}
    mcp.request({"type": "post_message", "thread": thread, "body": body, "skill": skill, "model_override": None})
    end = time.time() + 30
    while time.time() < end:
        new = [r for r in thread_runs(thread) if r["id"] not in had]
        if new:
            return wait_end(new[0]["id"])
        time.sleep(0.5)
    return None

# Crew answers only pending cards, so a decided one is found by the line it left in the thread.
HANDOFF_CARD = re.compile(r" wants to bring in ")
ASK_CARD = re.compile(r" wants to run | stopped .+ to ask first| stopped a call")

def carded(thread, card, run=None):
    return any(m["author"] == "System" and card.search(m["body"]) and (run is None or m["run"] == run)
               for m in messages(thread))

def handed_in(thread):
    return carded(thread, HANDOFF_CARD)

def started_model(thread, run):
    """The model the run's own stream named as it started, if it did."""
    p = Person()
    p.ask({"type": "subscribe", "thread": thread})
    # Answered after the backlog, so every event of the thread is in by then.
    p.ask({"type": "list_runs", "status": None})
    p.s.close()
    return next((m["event"]["model"] for m in p.seen if m.get("type") == "event" and m.get("run") == run
                 and m["event"].get("type") == "session_started"), None)

def broke(thread, run=None):
    """Whether Crew said a run of the thread (or `run`) failed for want of balance."""
    return any(m["author"] == "System" and NO_BALANCE.search(m["body"]) and run in (None, m.get("run"))
               for m in messages(thread))

def note_limits():
    seen = json.load(open(limits_file)) if os.path.exists(limits_file) else []
    for l in mcp.request({"type": "plan_limits"}) or []:
        if l.get("windows"):
            seen = [x for x in seen if x["runtime"] != l["runtime"]] + [l]
    json.dump(seen, open(limits_file, "w"))

# What each CLI was when it ran, so judging later never claims a newer version or another day.
seen = json.load(open(seen_file)) if os.path.exists(seen_file) else {}
if mode != "judge":
    for runtime in ORDER:
        if CLI[runtime] in only and runtime not in seen:
            info = runtimes.get(runtime, {})
            seen[runtime] = {"version": info.get("version") or "unknown", "installed": bool(info.get("installed")),
                             "signed_in": info.get("signed_in"), "checked_at": datetime.date.today().isoformat()}
    json.dump(seen, open(seen_file, "w"), indent=2)

if mode != "judge":
    skills = mcp.request({"type": "skills", "project": project, "force_reload": True})
    for runtime in ORDER:
        if not usable(runtime) or NAME[runtime] not in agents:
            continue
        name, agent = NAME[runtime], agents[NAME[runtime]]["id"]
        print(f"== {runtime} {runtimes[runtime].get('version')}, model {agents[name]['spec']['model']}")
        t = threads()
        thread = t.get(name) or mcp.request({"type": "create_thread", "channel": channel, "title": name,
                                             "first_line": False})
        done = thread_runs(thread)
        found = next((s for s in skills if s["runtime"] == runtime and s["name"] == "matrix-hi"), None)
        if not done:
            skill = found and {"runtime": runtime, "name": "matrix-hi", "path": found["path"], "agent": agent}
            body = f"@{name} {SKILL_PROMPT}" if skill else f"@{name} Reply with exactly the word skill-ok."
            first = post(thread, body, skill)
            if first is None:
                continue
            done = [first]
        if broke(thread) or done[0]["status"] != "done" or tokens(done[0]) == 0:
            print("   the first run didn't work, so the rest is left out")
            continue
        if len(done) < 2 and post(thread, f"@{name} {HANDOFF_PROMPT}") is None:
            continue
        # A resumed run without the handoff tries once more in a thread of its own.
        if not handed_in(thread) and not broke(thread) and f"{name} handoff" not in t:
            again = mcp.request({"type": "create_thread", "channel": channel, "title": f"{name} handoff",
                                 "first_line": False})
            post(again, f"@{name} {HANDOFF_PROMPT}")
        if len(thread_runs(thread)) < 3 and not broke(thread):
            post(thread, f"@{name} {ASK_PROMPT}")
        if runtime == "gemini":
            # Crew asks `agy usage` once a Gemini run ends.
            time.sleep(20)
        note_limits()

# --- What it saw -------------------------------------------------------------

rows = []
limits = json.load(open(limits_file)) if os.path.exists(limits_file) else []
for runtime in ORDER:
    if CLI[runtime] not in only or runtime not in seen:
        continue
    info = seen[runtime]
    def row(feature, result):
        rows.append({"runtime": runtime, "feature": feature, "result": result, "checked_at": info["checked_at"],
                     "cli_version": info["version"]})
    def rest(result, skip=()):
        for f in FEATURES:
            if f not in skip and not any(r["runtime"] == runtime and r["feature"] == f for r in rows):
                row(f, result)
    if not info["installed"]:
        rest("not checked: not installed")
        continue
    if info["signed_in"] is False:
        rest("not checked: signed out")
        continue
    row(STEER, "not checked: needs a turn long enough to steer" if runtime in ("claude_code", "codex")
        else "falls back: messages wait for the run to end")
    if runtime == "grok":
        row(LIMITS, "falls back: not available from Grok yet")
    elif runtime in ("claude_code", "codex"):
        row(LIMITS, "not checked: Crew reads them with your sign-in, which the matrix never does")
    t = threads()
    name = NAME[runtime]
    if name not in t:
        rest("not checked: the run cap was reached")
        continue
    thread = t[name]
    runs = thread_runs(thread)
    said = messages(thread)
    # Only a run that itself hit the limit gets the reason; one whose retry worked is judged as seen.
    no_balance = "not checked: " + reasons.get(CLI[runtime], "no balance")
    first = runs[0] if runs else None
    if first and broke(thread, first["id"]):
        rest(no_balance)
        continue
    if not first or first["status"] != "done" or tokens(first) == 0:
        # Nothing worked, and the runs after it hit the limit: that's why it wasn't checked.
        if first and broke(thread) and not any(r["status"] == "done" and tokens(r) for r in runs):
            rest(no_balance)
            continue
        why = f"the first run ended {first['status']}" if first else "the run cap was reached"
        if first and first["status"] == "done":
            why = "the first run used no tokens"
        rest(f"not checked: {why}")
        continue
    chosen = first.get("model_override") or agents[name]["spec"]["model"]
    named = started_model(thread, first["id"])
    if not named:
        row(MODEL, "not checked: the run didn't name its model")
    elif chosen.lower() in named.lower():
        row(MODEL, "works")
    else:
        row(MODEL, f"not checked: chose {chosen}, the run named {named}")
    # No CLI's stream says which effort it used.
    row(EFFORT_ROW, "set, can't be confirmed" if runtime in EFFORT
        else "falls back: the effort is part of the model name")
    row(USAGE, "works")
    replies = " ".join(m["body"] for m in said if m["run"] == first["id"] and m["author"].startswith("agent"))
    if not first.get("skill"):
        row(SKILLS, "not checked: the CLI didn't list the project's skill")
    else:
        row(SKILLS, "works" if "skill-ok" in replies else "not checked: the reply didn't show the skill ran")
    second = runs[1] if len(runs) > 1 else None
    if not second:
        rest("not checked: the run cap was reached", skip=(LIMITS,))
    else:
        resumed = second["status"] == "done" and second["session_id"] == first["session_id"]
        row(RUNS, "works" if resumed else no_balance if broke(thread, second["id"])
            else f"not checked: the second run ended {second['status']}")
        if handed_in(thread):
            row(HANDOFF, "works")
        elif f"{name} handoff" in t and handed_in(t[f"{name} handoff"]):
            row(HANDOFF, "not checked: no handoff when resumed, one in a new conversation")
        elif broke(thread, second["id"]):
            row(HANDOFF, no_balance)
        else:
            row(HANDOFF, "not checked: the agent didn't call handoff")
        third = runs[2] if len(runs) > 2 else None
        asked = third and carded(thread, ASK_CARD, third["id"])
        row(ASKS, "works" if asked else no_balance if third and broke(thread, third["id"])
            else "not checked: the agent didn't try the command" if third
            else "not checked: the run cap was reached")
    if runtime == "gemini":
        has = any(l["runtime"] == runtime and l.get("windows") for l in limits)
        row(LIMITS, "works" if has else "not checked: agy usage reported nothing")

every = all_runs()
by_cli = {}
for r in every:
    by_cli[CLI[r["runtime"]]] = by_cli.get(CLI[r["runtime"]], 0) + 1
print(f"== real runs in this work folder: {len(every)} {by_cli}, spend ${spent[0] / 1e6:.2f}")
stop_all()
after = fingerprint()
changed = sorted(k for k in set(before) | set(after) if before.get(k) != after.get(k))
if changed:
    fail("a CLI's config changed: " + ", ".join(changed))
# CLIs left out with --only keep what the table said about them.
judged = {r["runtime"] for r in rows}
if os.path.exists(out):
    try:
        rows += [r for r in json.load(open(out)) if r["runtime"] not in judged]
    except ValueError:
        pass
order = {f: i for i, f in enumerate(FEATURES)}
rows.sort(key=lambda r: (order.get(r["feature"], len(order)), ORDER.index(r["runtime"])))
open(out, "w").write(json.dumps(rows, indent=2) + "\n")
print(f"PASS: {len(rows)} rows in {out}")
PY
