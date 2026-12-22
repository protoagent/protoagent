#!/usr/bin/env bash
# Fetches a PR head (number taken from PROTOAGENT_TASK) and merges origin/main onto it.
set -euo pipefail

RUN_DIR="${PROTOAGENT_RUN_DIR:?PROTOAGENT_RUN_DIR is required}"
TASK_FILE="${PROTOAGENT_TASK:-$RUN_DIR/task.md}"

if [ ! -f "$TASK_FILE" ]; then
    echo "Task file not found: $TASK_FILE" >&2
    exit 1
fi

PR_NUM="$(grep -oE '#?[0-9]+' "$TASK_FILE" | head -n 1 | tr -d '#' || true)"
if [ -z "$PR_NUM" ]; then
    echo "Could not extract PR number from $TASK_FILE" >&2
    exit 1
fi

HEAD_SHA="$(gh pr view "$PR_NUM" --json headRefOid -q .headRefOid)"
if [ -z "$HEAD_SHA" ]; then
    echo "Failed to resolve headRefOid for PR #$PR_NUM" >&2
    exit 1
fi

git fetch origin main "pull/$PR_NUM/head:pr-$PR_NUM"
git checkout "pr-$PR_NUM"
git merge --no-edit origin/main

{
    echo "PR_NUM=$PR_NUM"
    echo "HEAD_SHA=$HEAD_SHA"
} > "$RUN_DIR/pr-meta.env"

echo "Checked out PR #$PR_NUM at ${HEAD_SHA:0:12} merged onto origin/main"
