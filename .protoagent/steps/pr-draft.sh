#!/usr/bin/env bash
# Idempotent Draft PR step for stacked waves (feature-wave-draft). Never merges.
set -euo pipefail

RUN_DIR="${PROTOAGENT_RUN_DIR:?PROTOAGENT_RUN_DIR is required}"
TASK_FILE="${PROTOAGENT_TASK:-$RUN_DIR/task.md}"
TREE_SHA="${PROTOAGENT_TREE:-unknown}"
COMMON_ROOT="$(cd "$(git rev-parse --path-format=absolute --git-common-dir)/.." && pwd)"

SLUG=""
BASE_BRANCH="main"
BASE_SHA="${PROTOAGENT_BASE:-unknown}"
if [ -f "$RUN_DIR/stack-run.env" ]; then
    # shellcheck source=/dev/null
    source "$RUN_DIR/stack-run.env"
    BASE_BRANCH="${BASE_BRANCH:-main}"
    BASE_SHA="${BASE_SHA:-${PROTOAGENT_BASE:-unknown}}"
fi

PR_FILE="$RUN_DIR/pr.md"
HANDOFF_FILE="$RUN_DIR/handoff-implement.md"

first_line() {
    [ -f "$1" ] || return 0
    awk 'NF { sub(/^#+[[:space:]]*/, ""); sub(/^[Hh]andoff:[[:space:]]*/, ""); print; exit }' "$1"
}

TITLE="$(first_line "$PR_FILE")"
if [ -z "$TITLE" ]; then
    TITLE="$(first_line "$TASK_FILE" | LC_ALL=C grep -E '^[a-z]+(\([^)]*\))?!?: [ -~]+$' || true)"
fi
for src in "$HANDOFF_FILE" "$TASK_FILE"; do
    if [ -z "$TITLE" ]; then
        TITLE="$(first_line "$src")"
    fi
done
CUR_BRANCH="$(git rev-parse --abbrev-ref HEAD)"
if [ -z "$TITLE" ]; then
    TITLE="$CUR_BRANCH"
fi
if [ "${#TITLE}" -gt 120 ]; then
    TITLE="${TITLE:0:117}..."
fi

if [ -n "$(git status --porcelain)" ]; then
    git add -A
    git -c user.name="Mike Shukshin" -c user.email="mikeshukshin@users.noreply.github.com" \
        commit -m "$TITLE"
fi

git push -u origin HEAD

# Record this wave's branch as the base for the next stacked wave.
record_stack_base() {
    if [ -n "$SLUG" ]; then
        mkdir -p "$COMMON_ROOT/.protoagent/changes/$SLUG"
        printf 'BASE_BRANCH=%q\n' "$CUR_BRANCH" > "$COMMON_ROOT/.protoagent/changes/$SLUG/stack.env"
    fi
}

if EXISTING_URL="$(gh pr view --json url -q .url 2>/dev/null)" && [ -n "$EXISTING_URL" ]; then
    echo "Draft/existing PR already exists: $EXISTING_URL"
    protoagent run link pr "$EXISTING_URL" || true
    record_stack_base
    exit 0
fi

BODY_FILE="$RUN_DIR/pr-body.md"
{
    if [ -n "$(first_line "$PR_FILE")" ]; then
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
    echo "Pipeline: \`feature-wave-draft\` · Base: \`$BASE_BRANCH\` (\`${BASE_SHA:0:12}\`) · Tree: \`${TREE_SHA:0:12}\`"
} > "$BODY_FILE"

PR_URL="$(gh pr create --draft --base "$BASE_BRANCH" --title "$TITLE" --body-file "$BODY_FILE" | tail -n 1)"
echo "$PR_URL"
if [ -n "$PR_URL" ]; then
    protoagent run link pr "$PR_URL" || true
fi
record_stack_base
