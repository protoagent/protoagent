#!/usr/bin/env bash
# Merges the checked PR strictly matching the verified head commit SHA.
set -euo pipefail

RUN_DIR="${PROTOAGENT_RUN_DIR:?PROTOAGENT_RUN_DIR is required}"
META_FILE="$RUN_DIR/pr-meta.env"

if [ ! -f "$META_FILE" ]; then
    echo "Missing $META_FILE (expected from pr-checkout.sh)" >&2
    exit 1
fi

# shellcheck source=/dev/null
source "$META_FILE"

: "${PR_NUM:?PR_NUM missing from pr-meta.env}"
: "${HEAD_SHA:?HEAD_SHA missing from pr-meta.env}"

gh pr merge "$PR_NUM" --merge --delete-branch --match-head-commit "$HEAD_SHA"
