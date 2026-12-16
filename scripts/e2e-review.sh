#!/bin/sh
# Reviews someone else's pull request end to end, the way an AI tool
# would: only through `crew-mcp --control`, its data tools and its window
# tools. Everything runs in a throwaway home with a fake `gh` and a fake
# `claude`; the real ~/.crew is never touched.
#
#   cargo build -p crewd -p crew-mcp && cargo build -p crew-app --features ui-control
#   scripts/e2e-review.sh [work folder]
#
# Prints each step and PASS, or the step that failed. Screenshots go in
# the work folder.
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="$ROOT/target/debug"
E="${1:-$(mktemp -d /tmp/crew-e2e.XXXXXX)}"
# Unix sockets want a short path.
rm -rf "$E"
mkdir -p "$E/bin/state" "$E/h"
E=$(cd "$E" && pwd -P)
HOME_DIR="$E/h"

for b in crewd crew-mcp crew-app; do
  [ -x "$BIN/$b" ] || { echo "Build $b first (see the top of this script)."; exit 2; }
done

# The fake GitHub and the fake agent.
cp "$ROOT/crates/crewd/tests/fake/gh.sh" "$E/bin/gh"
cp "$ROOT/crates/crewd/tests/fake/claude_ok.sh" "$E/bin/claude"
chmod +x "$E/bin/gh" "$E/bin/claude"
echo alex > "$E/bin/state/viewer"

# A project and Nick's pull request #7 on its origin.
q() { git -c user.name=crew -c user.email=crew@example.com "$@"; }
q init -q --bare -b main "$E/origin.git"
q clone -q "$E/origin.git" "$E/demo" 2>/dev/null
printf 'one\ntwo\n' > "$E/demo/sync.txt"
q -C "$E/demo" add -A
q -C "$E/demo" commit -q -m "start"
q -C "$E/demo" push -q origin HEAD:main
q clone -q "$E/origin.git" "$E/nick" 2>/dev/null
printf 'one, nick\ntwo\nthree\n' > "$E/nick/sync.txt"
q -C "$E/nick" commit -q -am "fix sync"
q -C "$E/nick" push -q origin HEAD:refs/pull/7/head
HEAD=$(git -C "$E/nick" rev-parse HEAD)
cat > "$E/bin/state/demo__view_7.json" <<EOF
{"number":7,"title":"Fix the sync","state":"OPEN","isDraft":false,
 "url":"https://github.com/demo/demo/pull/7","author":{"login":"nick"},
 "baseRefName":"main","headRefName":"nick/fix-sync","headRefOid":"$HEAD",
 "additions":2,"deletions":1,"changedFiles":1,"mergeable":"MERGEABLE","mergeStateStatus":"CLEAN"}
EOF
cat > "$E/bin/state/graphql_reviewThreads.json" <<'EOF'
{"data":{"repository":{"pullRequest":{"reviewThreads":{"pageInfo":{"hasNextPage":false,"endCursor":null},"nodes":[
{"id":"T1","isResolved":false,"isOutdated":false,"path":"sync.txt","line":3,"originalLine":3,"diffSide":"RIGHT",
 "comments":{"nodes":[{"id":"C1","author":{"login":"ana"},"body":"Why a third line?","createdAt":"2026-12-10T14:31:27Z","url":"u1"}]}}
]}}}}}
EOF

export CREW_HOME="$HOME_DIR" CREW_CLAUDE_BIN="$E/bin/claude" PATH="$E/bin:$PATH"
# Your real Claude Code and Codex logs, Keychain and limits stay out unless you say so.
export CREW_USAGE_SCAN="${CREW_USAGE_SCAN:-off}" CREW_LIVE_LIMITS="${CREW_LIVE_LIMITS:-off}"
"$BIN/crewd" > "$E/crewd.log" 2>&1 &
CREWD=$!
APP=""
cleanup() {
  status=$?
  [ -n "$APP" ] && kill "$APP" 2>/dev/null || true
  kill "$CREWD" 2>/dev/null || true
  # crewd stops its runs before it exits.
  wait "$CREWD" 2>/dev/null || true
  "$ROOT/scripts/leftovers.sh" "$E/" || status=1
  exit $status
}
trap cleanup EXIT INT TERM
i=0
until [ -S "$HOME_DIR/crewd.sock" ]; do
  i=$((i + 1)); [ $i -gt 100 ] && { echo "crewd didn't start: $E/crewd.log"; exit 1; }
  sleep 0.1
done

python3 -I - "$BIN/crew-mcp" "$HOME_DIR" "$E" <<'PY'
import json, os, socket, struct, subprocess, sys, time

mcp_bin, home, work = sys.argv[1], sys.argv[2], sys.argv[3]
step_name = "setup"

mcp = None

def fail(why):
    print(f"FAIL at {step_name}: {why}")
    # What the window showed then, to see why.
    if mcp is not None:
        try:
            r = mcp.rpc("tools/call", {"name": "ui_snapshot", "arguments": {}})["result"]
            open(os.path.join(work, "fail-snapshot.txt"), "w").write(r["content"][0].get("text", ""))
            r = mcp.rpc("tools/call", {"name": "ui_screenshot", "arguments": {}})["result"]
            text = r["content"][0].get("text", "")
            if "Saved at " in text:
                os.replace(text.split("Saved at ", 1)[1].rsplit(" (", 1)[0], os.path.join(work, "fail.png"))
            print(f"   the window then: {work}/fail-snapshot.txt and fail.png")
        except Exception as e:
            print(f"   (no snapshot: {e})")
    sys.exit(1)

def step(name):
    global step_name
    step_name = name
    print(f"== {name}")

# What only the person at the Mac does: talk to crewd as the app does.
class Crewd:
    def __init__(self):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.connect(os.path.join(home, "crewd.sock"))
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

# The AI tool: crew-mcp --control.
class Mcp:
    def __init__(self):
        self.p = subprocess.Popen([mcp_bin, "--control"], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, text=True,
                                  env={**os.environ, "CREW_HOME": home})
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
        """What the window shows: one dict a line, id | label | details | at."""
        out = []
        for line in self.ui("ui_snapshot", {"contains": contains}).splitlines()[1:]:
            parts = line.split(" | ")
            if len(parts) >= 4:
                out.append({"id": parts[0], "label": " | ".join(parts[1:-2]), "details": parts[-2]})
        return out
    def element(self, id_):
        return next((el for el in self.elements(id_) if el["id"] == id_), None)
    def wait(self, id_, gone=False):
        self.call("ui_wait", {"id": id_, "gone": gone, "timeout_ms": 15000})
    def shot(self, name):
        said = self.ui("ui_screenshot")
        path = said.split("Saved at ", 1)[1].rsplit(" (", 1)[0]
        os.replace(path, os.path.join(work, name))
        print(f"   screenshot {os.path.join(work, name)}")

def until(what, check, secs=15):
    end = time.time() + secs
    while time.time() < end:
        got = check()
        if got:
            return got
        time.sleep(0.2)
    fail(f"timed out waiting for {what}")

def calls():
    try:
        return open(os.path.join(work, "bin/state/calls")).read()
    except FileNotFoundError:
        return ""

person = Crewd()
step("the person sets up a project and turns AI control on")
project = person.ask({"type": "create_project", "name": "demo", "root": os.path.join(work, "demo"),
                      "main_branch": "main"})
channel = person.ask({"type": "create_channel", "project": project, "name": "general"})
person.ask({"type": "set_control", "on": True})

step("the app opens")
app = subprocess.Popen([os.path.join(os.path.dirname(mcp_bin), "crew-app")],
                       stdout=open(os.path.join(work, "app.log"), "w"), stderr=subprocess.STDOUT)
open(os.path.join(work, "app.pid"), "w").write(str(app.pid))
mcp = Mcp()
until("the window", lambda: not mcp.call("ui_snapshot", {"contains": "sidebar"}, ok=False)[1], 30)

try:
    step("1. start a review from the composer's Review PR switch")
    mcp.ui("ui_click", {"id": "sidebar-new-thread"})
    mcp.wait("new-thread-kind-review")
    mcp.ui("ui_click", {"id": "new-thread-kind-review"})
    mcp.wait("review-pr-field")
    mcp.ui("ui_click", {"id": "review-pr-field"})
    mcp.ui("ui_type", {"text": "#7"})
    mcp.wait("review-pr-card")
    until("the card names the PR", lambda: "Fix the sync" in (mcp.element("review-pr-card") or {}).get("label", ""))
    mcp.ui("ui_press", {"keys": "enter"})
    mcp.wait("thread-header-review")

    step("2. open the PR's changes and the review screen")
    mcp.ui("ui_click", {"id": "inspector-tab-changes"})
    mcp.wait("change-file#0")
    summary = (mcp.element("changes-summary") or {}).get("label", "")
    if "in #7" not in summary:
        fail(f"the Changes tab says {summary!r}")
    mcp.ui("ui_click", {"id": "changes-review"})
    mcp.wait("review-file#0")
    mcp.wait("pr-thread#0")
    thread_label = mcp.element("pr-thread#0")["label"]
    if not thread_label.startswith("ana · sync.txt:3"):
        fail(f"ana's thread reads {thread_label!r}")
    mcp.shot("2-review.png")

    step("3. comment on a line, and reply on ana's thread")
    rows = mcp.elements("diff-row")
    line1 = next((r for r in rows if r["label"].endswith("+ one, nick")), None)
    if not line1:
        fail("no diff row for new line 1: " + json.dumps([r["label"] for r in rows])[:400])
    ix = line1["id"].split("#")[1]
    mcp.ui("ui_hover", {"id": line1["id"]})
    mcp.ui("ui_click", {"id": f"review-line-add#{ix}"})
    mcp.wait("draft-editor")
    mcp.ui("ui_type", {"text": "Why the comma?"})
    mcp.ui("ui_click", {"id": "draft-editor-save"})
    mcp.wait("draft#0")
    mcp.ui("ui_click", {"id": "pr-thread-reply#0"})
    mcp.wait("draft-editor")
    mcp.ui("ui_type", {"text": "It closes the file."})
    mcp.ui("ui_click", {"id": "draft-editor-save"})
    mcp.wait("draft#1")
    mcp.shot("3-drafts.png")

    step("4. draft through the data tools, as an agent would")
    listing = mcp.call("threads", {"channel": channel})[0]
    review_thread = next((t["id"] for t in json.loads(listing) if t.get("title", "").startswith("Review #7")), None)
    if not review_thread:
        fail("no review thread in: " + listing[:400])
    said = mcp.call("draft_comment", {"thread": review_thread, "path": "sync.txt", "line": 3,
                                      "body": "A test for this?"})[0]
    agent_draft = said.strip().strip('"')
    mcp.wait("draft#2")

    step("5. AI control can't approve while AI approval is off")
    text, refused = mcp.call("approve_draft", {"draft": agent_draft}, ok=False)
    if not refused or "Only you can approve" not in text:
        fail(f"the data tool approved: {text!r}")
    mcp.ui("ui_click", {"id": "draft-approve#0"})
    until("the window refuses", lambda: (mcp.element("review-draft-error") or {}).get("label") == "Only you can approve, in Crew.")
    text, refused = mcp.call("request", {"request": {"type": "set_ai_approval", "on": True}}, ok=False)
    if not refused:
        fail("AI control let AI approve")

    step("6. the person lets AI approve, then AI control approves")
    print("   (the person turns AI approval on, as from Settings)")
    person.ask({"type": "set_ai_approval", "on": True})
    for d in range(3):
        mcp.ui("ui_click", {"id": f"draft-approve#{d}"})
    until("three approved", lambda: "Send review · 3 approved" == (mcp.element("review-send") or {}).get("label"))

    step("7. pick a verdict, approve the summary, send")
    mcp.ui("ui_click", {"id": "review-verdict#2"})
    mcp.ui("ui_click", {"id": "review-summary-approve"})
    until("four approved", lambda: "Send review · 4 approved" == (mcp.element("review-send") or {}).get("label"))
    mcp.ui("ui_click", {"id": "review-send"})
    mcp.wait("send-review-dialog")
    text = mcp.element("send-review-dialog")["label"]
    if "requests changes, with 3 comments" not in text:
        fail(f"the dialog says {text!r}")
    # The dialog slides in; a hand waits for it too.
    time.sleep(0.5)
    mcp.ui("ui_click", {"id": "dialog-confirm"})
    until("the review on GitHub", lambda: "submitPullRequestReview" in calls(), 20)
    log = calls()
    for op, want in [("mutation addPullRequestReview(", 1), ("mutation addPullRequestReviewThreadReply(", 1),
                     ("mutation submitPullRequestReview(", 1), ("mutation deletePullRequestReview(", 0)]:
        got = log.count(op)
        if got != want:
            fail(f"{got} × {op.split('(')[0]}, wanted {want}")
    for said in ["Why the comma?", "A test for this?", "It closes the file.", "REQUEST_CHANGES"]:
        if said not in log:
            fail(f"GitHub wasn't told {said!r}")
    until("the note in the thread", lambda: "You sent a review of #7 on GitHub" in mcp.call("read_thread", {"thread": review_thread})[0])
    mcp.shot("7-sent.png")
    print("PASS")
finally:
    app.terminate()
PY
