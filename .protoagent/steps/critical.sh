#!/usr/bin/env bash
# Fails (pausing the run for human review or skip) when the diff touches critical or guardrail paths.
# With --unverified also when a check that matters for this diff passed without running, so the human
# decides on both in one stop. PROTOAGENT_UNVERIFIED: one `step: check` per line, from the closed steps.
set -euo pipefail

BASE_REF="${PROTOAGENT_BASE:-origin/main}"
CRITICAL_RE='^(\.claude/skills/|\.protoagent/|\.github/|CLAUDE\.md$|scripts/arch-check\.sh$|crates/ui/clippy\.toml$|crates/daemon/|crates/protocol/)'

# joined with `&&`: a failed `git diff` must fail the step, not look like an empty diff
CHANGED="$(git diff --name-only "$BASE_REF" && git ls-files --others --exclude-standard)"

STOP=0

MATCHED="$(grep -E "$CRITICAL_RE" <<< "$CHANGED" || true)"
if [ -n "$MATCHED" ]; then
    echo "Critical/guardrail paths touched; pausing for human review or skip:"
    sed 's/^/  /' <<< "$MATCHED"
    STOP=1
fi

if [ "${1:-}" = "--unverified" ]; then
    BLOCKING=""
    while IFS= read -r item; do
        [ -n "$item" ] || continue
        echo "not verified: $item"
        # The gate always runs in a sandbox without a GPU, so these tests never run there: they block
        # only a diff that touches the code they cover. Anything else blocks every diff.
        case "$item" in
            *"no nested bwrap"*) paths='^crates/(sys/src/sandbox|daemon/src/(manager|pipelines)/|daemon/src/holdout|daemon/tests/pipeline)' ;;
            *"no wgpu adapter"*) paths='^crates/ui/src/termw/' ;;
            *) paths='' ;;
        esac
        if [ -z "$paths" ] || grep -qE "$paths" <<< "$CHANGED"; then
            BLOCKING+="  $item"$'\n'
        fi
    done <<< "${PROTOAGENT_UNVERIFIED:-}"
    if [ -n "$BLOCKING" ]; then
        echo "Checks this diff needs did not run; run them by hand, then skip this step:"
        printf '%s' "$BLOCKING"
        STOP=1
    fi
fi

[ "$STOP" = 0 ] || exit 1
echo "critical: OK"
