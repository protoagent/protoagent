#!/usr/bin/env bash
# Idempotent PR step for the feature-wave pipeline (runs unsandboxed after human approve).
set -euo pipefail

RUN_DIR="${PROTOAGENT_RUN_DIR:?PROTOAGENT_RUN_DIR is required}"
TASK_FILE="${PROTOAGENT_TASK:-$RUN_DIR/task.md}"
BASE_SHA="${PROTOAGENT_BASE:-unknown}"
TREE_SHA="${PROTOAGENT_TREE:-unknown}"

# Derive title from first non-empty line of task.md (stripping leading markdown `# `).
TITLE=""
if [ -f "$TASK_FILE" ]; then
    TITLE="$(awk 'NF { sub(/^#+[[:space:]]*/, ""); print; exit }' "$TASK_FILE")"
fi
if [ -z "$TITLE" ]; then
    TITLE="$(git rev-parse --abbrev-ref HEAD)"
fi

# Commit changes if the worktree is dirty (safe inside isolated pipeline run worktree).
if [ -n "$(git status --porcelain)" ]; then
    git add -A
    git commit -m "$TITLE"
fi

git push -u origin HEAD

# Idempotency: if a PR already exists for this branch, report it and exit 0.
if EXISTING_URL="$(gh pr view --json url -q .url 2>/dev/null)" && [ -n "$EXISTING_URL" ]; then
    echo "PR already exists: $EXISTING_URL"
    exit 0
fi

BODY_FILE="$RUN_DIR/pr-body.md"
{
    echo "## Summary"
    echo ""
    if [ -f "$RUN_DIR/handoff-implement.md" ]; then
        cat "$RUN_DIR/handoff-implement.md"
        echo ""
    else
        echo "_See commits and task in pipeline run._"
        echo ""
    fi
    if [ -f "$RUN_DIR/handoff-review.md" ]; then
        echo "## Review"
        echo ""
        cat "$RUN_DIR/handoff-review.md"
        echo ""
    fi
    echo "---"
    echo "Pipeline: \`feature-wave\` · Base: \`${BASE_SHA:0:12}\` · Tree: \`${TREE_SHA:0:12}\`"
} > "$BODY_FILE"

gh pr create --title "$TITLE" --body-file "$BODY_FILE"
