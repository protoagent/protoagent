#!/usr/bin/env bash
# Idempotent PR step for the feature-wave pipeline (runs unsandboxed after human approve).
set -euo pipefail

RUN_DIR="${PROTOAGENT_RUN_DIR:?PROTOAGENT_RUN_DIR is required}"
TASK_FILE="${PROTOAGENT_TASK:-$RUN_DIR/task.md}"
BASE_SHA="${PROTOAGENT_BASE:-unknown}"
TREE_SHA="${PROTOAGENT_TREE:-unknown}"

PR_FILE="$RUN_DIR/pr.md"
HANDOFF_FILE="$RUN_DIR/handoff-implement.md"

# First non-empty line of a file, without a Markdown heading mark or a "Handoff:" label.
first_line() {
    [ -f "$1" ] || return 0
    awk 'NF { sub(/^#+[[:space:]]*/, ""); sub(/^[Hh]andoff:[[:space:]]*/, ""); print; exit }' "$1"
}

# Title: line 1 of pr.md (written by the implement step), else line 1 of the task when it is a
# conventional commit title in ASCII (titles are English per CLAUDE.md, a task may not be), else
# the handoff, the task as it is, the branch name.
TITLE="$(first_line "$PR_FILE")"
if [ -z "$TITLE" ]; then
    TITLE="$(first_line "$TASK_FILE" | LC_ALL=C grep -E '^[a-z]+(\([^)]*\))?!?: [ -~]+$' || true)"
fi
for src in "$HANDOFF_FILE" "$TASK_FILE"; do
    if [ -z "$TITLE" ]; then
        TITLE="$(first_line "$src")"
    fi
done
if [ -z "$TITLE" ]; then
    TITLE="$(git rev-parse --abbrev-ref HEAD)"
fi
# GitHub PR titles are capped at 256 chars; keep them concise.
if [ "${#TITLE}" -gt 120 ]; then
    TITLE="${TITLE:0:117}..."
fi

# Commit changes if the worktree is dirty (safe inside isolated pipeline run worktree).
if [ -n "$(git status --porcelain)" ]; then
    git add -A
    # the project's commit identity, whatever the machine's git config says
    git -c user.name="Mike Shukshin" -c user.email="mikeshukshin@users.noreply.github.com" \
        commit -m "$TITLE"
fi

git push -u origin HEAD

# Idempotency: if a PR already exists for this branch, report it and exit 0.
if EXISTING_URL="$(gh pr view --json url -q .url 2>/dev/null)" && [ -n "$EXISTING_URL" ]; then
    echo "PR already exists: $EXISTING_URL"
    protoagent run link pr "$EXISTING_URL" || true
    exit 0
fi

BODY_FILE="$RUN_DIR/pr-body.md"
{
    if [ -n "$(first_line "$PR_FILE")" ]; then
        # everything after the title
        awk 'seen { print } NF { seen = 1 }' "$PR_FILE"
        echo ""
    else
        echo "## Summary"
        echo ""
        if [ -f "$HANDOFF_FILE" ]; then
            cat "$HANDOFF_FILE"
        else
            echo "_See commits and task in pipeline run._"
        fi
        echo ""
    fi
    if [ -f "$RUN_DIR/handoff-review.md" ]; then
        echo "## Review"
        echo ""
        cat "$RUN_DIR/handoff-review.md"
        echo ""
    fi
    if [ -f "$RUN_DIR/handoff-audit-claude.md" ]; then
        echo "## Audit (Claude)"
        echo ""
        cat "$RUN_DIR/handoff-audit-claude.md"
        echo ""
    fi
    if [ -f "$RUN_DIR/handoff-audit-agy.md" ]; then
        echo "## Audit (Agy)"
        echo ""
        cat "$RUN_DIR/handoff-audit-agy.md"
        echo ""
    fi
    if [ -n "${PROTOAGENT_UNVERIFIED:-}" ]; then
        echo "## Checks that did not run"
        echo ""
        sed 's/^/- /' <<< "$PROTOAGENT_UNVERIFIED"
        echo ""
    fi
    echo "---"
    echo "Pipeline: \`feature-wave\` · Base: \`${BASE_SHA:0:12}\` · Tree: \`${TREE_SHA:0:12}\`"
} > "$BODY_FILE"

PR_URL="$(gh pr create --title "$TITLE" --body-file "$BODY_FILE" | tail -n 1)"
echo "$PR_URL"
if [ -n "$PR_URL" ]; then
    protoagent run link pr "$PR_URL" || true
fi
