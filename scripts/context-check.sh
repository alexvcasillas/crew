#!/bin/bash
# Compares the context of a lean Crew turn with a bare CLI turn, for each agent named.
#
#   scripts/context-check.sh [--dry-run] [--db <copy>] [--project <path>] [--runs <n>] [--bare <tokens>] [--json <file>] <agent>...
#
# Each agent runs "Reply with just the word hi." through its own CLI and model in its project
# folder: bare, then as Crew would start it (from `crewd debug-argv`), each --runs times (3).
# It compares the medians of input + cache read + cache write tokens and exits 1 when a Crew
# turn is over the bare one by more than 2%. Without --db it reads a backup of ~/.crew/crew.db.
# --dry-run prints the commands without running them. It costs real usage otherwise.
# --bare reuses a bare median measured earlier, so only the Crew turns run.
# A bare Codex turn runs in the agent's own sandbox mode (workspace-write unless it's read-only),
# as a plain `codex` has write access too. The table says which mode each bare turn used.
# --json keeps each runtime's numbers in that file (crates/crew-app/assets/context-check.json is
# what the agent editor's context meter shows), replacing that runtime's earlier ones.
set -u
ROOT=$(cd "$(dirname "$0")/.." && pwd -P)
CREWD=${CREWD_BIN:-$ROOT/target/debug/crewd}
PROMPT="Reply with just the word hi."
DRY=0
DB=
PROJECT=
RUNS=3
JSON=
BARE=
AGENTS=()
while [ $# -gt 0 ]; do
  case $1 in
    --dry-run) DRY=1 ;;
    --db) DB=$2; shift ;;
    --project) PROJECT=$2; shift ;;
    --runs) RUNS=$2; shift ;;
    --json) JSON=$2; shift ;;
    --bare) BARE=$2; shift ;;
    -*) echo "context-check: unknown option $1" >&2; exit 2 ;;
    *) AGENTS+=("$1") ;;
  esac
  shift
done
[ ${#AGENTS[@]} -gt 0 ] || { echo "usage: $0 [--dry-run] [--db <copy>] [--project <path>] <agent>..." >&2; exit 2; }
[ -x "$CREWD" ] || { echo "context-check: build crewd first (cargo build -p crewd -p crew-mcp)" >&2; exit 2; }

W=$(mktemp -d "${TMPDIR:-/tmp}/context-check.XXXXXX")
trap 'rm -rf "$W"' EXIT
trap 'exit 130' INT TERM
if [ -z "$DB" ]; then
  DB=$W/crew.db
  sqlite3 -readonly "${CREW_HOME:-$HOME/.crew}/crew.db" ".backup '$DB'" || exit 2
fi

show() { printf '%q ' "$@"; echo; }

# Prints input + cache read + cache write tokens of one turn, read from the CLI's JSON output.
tokens() {
  python3 -I -c '
import json, sys
total = None
for line in sys.stdin:
    try:
        e = json.loads(line)
    except ValueError:
        continue
    if e.get("type") == "result":
        u = e.get("usage", {})
        total = sum(u.get(k, 0) or 0 for k in ("input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"))
    elif e.get("type") == "turn.completed":
        total = e.get("usage", {}).get("input_tokens", 0)
    elif e.get("event") == "result":
        u = e.get("result", {}).get("usage", {})
        total = sum(u.get(k, 0) or 0 for k in ("input_tokens", "cache_read_tokens"))
print(total if total is not None else "")
'
}

median() { printf '%s\n' "$@" | sort -n | awk '{a[NR]=$1} END {print a[int((NR+1)/2)]}'; }

# Runs a command in $CWD $RUNS times, with $STDIN as its input, and prints the median.
measure() {
  local seen=() n i
  for i in $(seq "$RUNS"); do
    n=$(cd "$CWD" && printf '%s' "$STDIN" | "$@" 2> "$W/stderr" | tokens)
    [ -n "$n" ] || { echo "context-check: no usage from $1: $(tail -3 "$W/stderr")" >&2; return 1; }
    seen+=("$n")
  done
  median "${seen[@]}"
}

# Replaces the runtime's row in $JSON with this measurement.
keep() {
  local version
  version=$("$2" --version 2>/dev/null | head -5)
  python3 -I - "$JSON" "$1" "$version" "$MODEL" "$3" "$4" <<'PY'
import datetime, json, os, re, sys
path, runtime, version, model, bare, crew = sys.argv[1:]
rows = json.load(open(path)) if os.path.exists(path) else []
# A version is its own word (or a JSON line's "version"), never a number inside a turn's output.
WORD = re.compile(r"v?(\d+(?:\.\d+)+(?:[-+][\w.+-]*)?)")
def version_of(line):
    line = line.strip()
    if line.startswith("{"):
        try:
            v = json.loads(line).get("version")
        except (ValueError, AttributeError):
            return None
        m = WORD.fullmatch(v) if isinstance(v, str) else None
        return m and m.group(1)
    for w in line.split():
        m = WORD.fullmatch(w.strip("(),;"))
        if m:
            return m.group(1)
found = next(filter(None, map(version_of, version.splitlines())), None)
rows = [r for r in rows if r["runtime"] != runtime] + [{
    "runtime": runtime, "cli_version": found or "unknown", "model": model,
    "bare": int(bare), "crew": int(crew), "measured_at": datetime.date.today().isoformat()}]
open(path, "w").write(json.dumps(rows, indent=2) + "\n")
PY
}

status=0
rows=()
for agent in "${AGENTS[@]}"; do
  scratch=$W/$agent
  mkdir -p "$scratch"
  args=(debug-argv --db "$DB" --agent "$agent" --scratch "$scratch")
  [ -n "$PROJECT" ] && args+=(--project "$PROJECT")
  # A Crew home of its own, so crew-mcp can't reach the running Crew.
  vars=$(CREW_HOME=$W "$CREWD" "${args[@]}") || { status=1; continue; }
  RUNTIME= MODEL= CWD= DEV_INSTRUCTIONS= SANDBOX= CREW_STDIN= CREW_CMD=() CREW_ENV=()
  eval "$vars"
  case $RUNTIME in
    claude_code)
      bare=(claude -p --output-format json --no-session-persistence --model "$MODEL" -- "$PROMPT")
      crew=("${CREW_CMD[@]}")
      # Before `--`, so the prompt stays last.
      last=$((${#crew[@]} - 2))
      crew=("${crew[@]:0:$last}" --no-session-persistence "${crew[@]:$last}")
      ;;
    codex)
      bare=(codex exec --json --skip-git-repo-check -s "$SANDBOX" -m "$MODEL" "$PROMPT")
      dev=$(printf '%s' "$DEV_INSTRUCTIONS" | python3 -I -c 'import json,sys; print(json.dumps(sys.stdin.read()))')
      crew=("${CREW_CMD[0]}" exec --json --skip-git-repo-check -m "$MODEL" -c "developer_instructions=$dev" "${CREW_CMD[@]:2}" "$PROMPT")
      ;;
    grok)
      bare=(grok -p "$PROMPT" --output-format streaming-messages-json -m "$MODEL")
      # Without -s, so each run starts a new session.
      crew=(env "${CREW_ENV[@]}")
      skip=0
      for a in "${CREW_CMD[@]}"; do
        [ $skip = 1 ] && { skip=0; continue; }
        [ "$a" = -s ] && { skip=1; continue; }
        crew+=("$a")
      done
      ;;
    gemini)
      bare=(agy -p "$PROMPT" --output-format stream-json --model "$MODEL")
      crew=("${CREW_CMD[@]}")
      ;;
    *) echo "context-check: $agent has runtime '$RUNTIME'" >&2; status=1; continue ;;
  esac
  if [ $DRY = 1 ]; then
    echo "== $agent ($RUNTIME) in $CWD"
    echo "bare: $(show "${bare[@]}")"
    echo "crew: $(show "${crew[@]}")"
    [ -n "$CREW_STDIN" ] && echo "crew stdin: $CREW_STDIN"
    continue
  fi
  b=${BARE:-$(STDIN= measure "${bare[@]}")} || { status=1; continue; }
  c=$(STDIN=$CREW_STDIN measure "${crew[@]}") || { status=1; continue; }
  delta=$(awk -v b="$b" -v c="$c" 'BEGIN { printf "%+.1f%%", (c - b) * 100 / b }')
  verdict=ok
  awk -v b="$b" -v c="$c" 'BEGIN { exit !(c > b * 1.02) }' && { verdict=OVER; status=1; }
  rows+=("| $agent | $RUNTIME | ${SANDBOX:-default} | $b | $c | $delta | $verdict |")
  [ -n "$JSON" ] && keep "$RUNTIME" "${bare[0]}" "$b" "$c"
done
if [ ${#rows[@]} -gt 0 ]; then
  echo "| agent | runtime | bare sandbox | bare | crew | delta | |"
  echo "| --- | --- | --- | --- | --- | --- | --- |"
  printf '%s\n' "${rows[@]}"
fi
exit $status
