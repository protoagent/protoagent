#!/usr/bin/env bash
# Positions the pipeline worktree on top of the previous stacked wave branch (if any).
set -euo pipefail

RUN_DIR="${PROTOAGENT_RUN_DIR:?PROTOAGENT_RUN_DIR is required}"
TASK_FILE="${PROTOAGENT_TASK:-$RUN_DIR/task.md}"
COMMON_ROOT="$(cd "$(git rev-parse --path-format=absolute --git-common-dir)/.." && pwd)"

# Detect epic <slug> from task file path, contents (`.protoagent/changes/<slug>/`),
# or `run.json` ticket (`wave:<slug>/wave-<N>`).
SLUG=""
if [[ "$TASK_FILE" =~ \.protoagent/changes/([A-Za-z0-9._-]+)/ ]]; then
    SLUG="${BASH_REMATCH[1]}"
elif [ -f "$TASK_FILE" ]; then
    SLUG="$(grep -oE '\.protoagent/changes/[A-Za-z0-9._-]+/' "$TASK_FILE" | head -n 1 | sed -E 's|\.protoagent/changes/([^/]+)/|\1|' || true)"
fi
if [ -z "$SLUG" ] && [ -f "$RUN_DIR/run.json" ] && command -v python3 >/dev/null 2>&1; then
    SLUG="$(
        python3 -c '
import json, re, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
    ticket = json.load(f).get("ticket", "")
m = re.match(r"^wave:([A-Za-z0-9._-]+)/wave-[0-9]+$", ticket)
if m:
    print(m.group(1))
' "$RUN_DIR/run.json" 2>/dev/null || true
    )"
fi

BASE_BRANCH="main"
STACK_FILE=""
if [ -n "$SLUG" ]; then
    STACK_FILE="$COMMON_ROOT/.protoagent/changes/$SLUG/stack.env"
    if [ -f "$STACK_FILE" ]; then
        # shellcheck source=/dev/null
        source "$STACK_FILE"
        BASE_BRANCH="${BASE_BRANCH:-main}"
    fi
fi

git fetch origin "$BASE_BRANCH"
git reset --hard "origin/$BASE_BRANCH"
BASE_SHA="$(git rev-parse HEAD)"

{
    printf 'SLUG=%q\n' "$SLUG"
    printf 'BASE_BRANCH=%q\n' "$BASE_BRANCH"
    printf 'BASE_SHA=%q\n' "$BASE_SHA"
} > "$RUN_DIR/stack-run.env"

echo "stack-base: slug=${SLUG:-none} base=$BASE_BRANCH (${BASE_SHA:0:12})"
