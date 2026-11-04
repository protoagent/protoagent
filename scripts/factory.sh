#!/usr/bin/env bash
# Factory loop: take open issues labeled `ready` one by one (oldest first) and run each through
# scripts/run-issue.sh. Label is the lease: `ready` -> `in-progress` -> `in-review` | `blocked`.
#   scripts/factory.sh
# Env: MAX_ISSUES=5 (per run)  MAX_BLOCKED=2 (consecutive blocked tickets stop the loop:
#      likely a systemic fault, e.g. broken main)  READY_LABEL=ready  RUN=scripts/run-issue.sh
set -uo pipefail
cd "$(dirname "$0")/.."

limit=${MAX_ISSUES:-5}
max_blocked=${MAX_BLOCKED:-2}
ready=${READY_LABEL:-ready}
run=${RUN:-scripts/run-issue.sh}

for l in in-progress in-review blocked; do gh label create "$l" >/dev/null 2>&1 || true; done

done_n=0 blocked_streak=0
while [ "$done_n" -lt "$limit" ] && [ "$blocked_streak" -lt "$max_blocked" ]; do
  issue=$(gh issue list --label "$ready" --state open --json number \
    --jq 'sort_by(.number)[0].number // empty')
  [ -n "$issue" ] || { echo "queue empty"; break; }

  gh issue edit "$issue" --remove-label "$ready" --add-label in-progress >/dev/null
  if "$run" "$issue"; then
    gh issue edit "$issue" --remove-label in-progress --add-label in-review >/dev/null
    blocked_streak=0
  else
    gh issue edit "$issue" --remove-label in-progress --add-label blocked >/dev/null
    blocked_streak=$((blocked_streak + 1))
  fi
  done_n=$((done_n + 1))
done
echo "factory: $done_n ticket(s) processed; ledger .protoagent/factory.jsonl"
