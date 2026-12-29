#!/usr/bin/env bash
# Runs all waves of an /epic-spec pack sequentially via feature-wave-draft, opening stacked Draft PRs.
# Usage: ./scripts/run-epic-stack.sh <slug> [--trust] [--from <N>]
set -euo pipefail

if [ $# -lt 1 ]; then
    echo "Usage: $0 <slug> [--trust] [--from <N>]" >&2
    exit 2
fi

SLUG="$1"
shift
TRUST_FLAG=""
FROM_WAVE=1
while [ $# -gt 0 ]; do
    case "$1" in
        --trust)
            TRUST_FLAG="--trust"
            shift
            ;;
        --from)
            FROM_WAVE="${2:?--from requires a wave number}"
            shift 2
            ;;
        *)
            echo "Unknown option: $1" >&2
            exit 2
            ;;
    esac
done

if ! [[ "$FROM_WAVE" =~ ^[0-9]+$ ]] || [ "$FROM_WAVE" -lt 1 ]; then
    echo "--from must be a positive integer (got: '$FROM_WAVE')" >&2
    exit 2
fi

COMMON_ROOT="$(cd "$(git rev-parse --path-format=absolute --git-common-dir)/.." && pwd)"
PACK_DIR="$COMMON_ROOT/.protoagent/changes/$SLUG"

if [ ! -d "$PACK_DIR" ]; then
    echo "Epic pack not found: $PACK_DIR" >&2
    exit 1
fi

mapfile -t WAVE_FILES < <(
    find "$PACK_DIR" -maxdepth 1 -type f -name 'wave-*.md' \
        | awk -F'wave-|\\.md$' '$2 ~ /^[0-9]+$/ { print $2 "\t" $0 }' \
        | sort -n \
        | awk -F'\t' -v from="$FROM_WAVE" '$1 >= from { print $2 }'
)

if [ ${#WAVE_FILES[@]} -eq 0 ]; then
    echo "No wave-*.md files found in $PACK_DIR (from wave $FROM_WAVE)" >&2
    exit 1
fi

echo "== Epic stack: $SLUG (${#WAVE_FILES[@]} wave(s), starting at $FROM_WAVE) =="
for wf in "${WAVE_FILES[@]}"; do
    base_name="$(basename "$wf")"
    echo ""
    echo "== Starting $base_name =="
    cmd=(protoagent run feature-wave-draft --task-file "$wf")
    if [ -n "$TRUST_FLAG" ]; then
        cmd+=("$TRUST_FLAG")
        # Trust is only needed once on the first launched wave.
        TRUST_FLAG=""
    fi
    OUT="$("${cmd[@]}")"
    RUN_ID="$(printf '%s' "$OUT" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')"
    echo "Started run: $RUN_ID ($base_name)"

    while true; do
        STATE="$(
            protoagent runs | python3 -c '
import json, sys
rid = sys.argv[1]
runs = json.load(sys.stdin)
for r in runs:
    if r.get("id") == rid:
        print(r.get("state", "unknown"))
        break
else:
    print("missing")
' "$RUN_ID"
        )"
        echo "  [$RUN_ID] state=$STATE"
        if [ "$STATE" = "done" ]; then
            echo "== $base_name DONE ($RUN_ID) =="
            break
        fi
        if [ "$STATE" != "running" ]; then
            echo "Stopping stack: run $RUN_ID ended in state '$STATE' ($base_name)" >&2
            exit 1
        fi
        sleep 15
    done
done

echo ""
echo "== Stack complete for '$SLUG' =="
echo "Reminder: retarget child PRs to 'main' (gh pr edit <child> --base main) before merging a base PR with --delete-branch."
