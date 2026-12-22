#!/usr/bin/env bash
# Fails (pausing the run for human review or skip) when the diff touches critical or guardrail paths.
set -euo pipefail

BASE_REF="${PROTOAGENT_BASE:-origin/main}"
CRITICAL_RE='^(\.claude/skills/|\.protoagent/|\.github/|CLAUDE\.md$|scripts/arch-check\.sh$|crates/ui/clippy\.toml$|crates/daemon/|crates/protocol/)'

CHANGED="$(
    {
        git diff --name-only "$BASE_REF"
        git ls-files --others --exclude-standard
    } | sort -u
)"

MATCHED="$(printf '%s\n' "$CHANGED" | grep -E "$CRITICAL_RE" || true)"
if [ -n "$MATCHED" ]; then
    echo "Critical/guardrail paths touched; pausing for human review or skip:"
    printf '  %s\n' $MATCHED
    exit 1
fi

echo "critical: OK"
