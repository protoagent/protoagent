#!/usr/bin/env bash
# Code factory v0: GitHub issue -> worktree -> headless agent -> gate -> PR.
#   scripts/run-issue.sh <issue-number>
# The gate (scripts/ci.sh) decides, never the agent's word. Failed gate output goes back to the
# same agent session, at most MAX_TRIES times, then the run ends "blocked" for a human.
# Every run appends one line to .protoagent/factory.jsonl (tries, cost, seconds, outcome, pr).
# Env: MAX_TRIES=3  BUDGET_USD=5 (per agent call)  BASE=origin/main  GATE=scripts/ci.sh
#      NO_PR=1 (stop after a green gate, push nothing)  CLAUDE=claude
set -euo pipefail

issue=${1:?usage: run-issue.sh <issue-number>}
root=$(cd "$(dirname "$0")/.." && pwd)
max_tries=${MAX_TRIES:-3}
budget=${BUDGET_USD:-5}
base=${BASE:-origin/main}
gate=${GATE:-scripts/ci.sh}
claude=${CLAUDE:-claude}
ledger=$root/.protoagent/factory.jsonl
started=$(date +%s)

meta=$(gh issue view "$issue" --json title,body)
title=$(jq -r .title <<<"$meta")
slug=$(tr -c 'a-z0-9' '-' <<<"$(tr 'A-Z' 'a-z' <<<"$title")" | tr -s - | cut -c1-40 | sed 's/^-//;s/-$//')
branch=agent/issue-$issue-$slug
wt=${WT_DIR:-$root/.protoagent/worktrees}/issue-$issue
gatelog=$wt.gate.log

git -C "$root" fetch -q origin
[ -d "$wt" ] || git -C "$root" worktree add -q -b "$branch" "$wt" "$base"
cd "$wt"

task=$(printf 'Resolve GitHub issue #%s in this repository.\n\nTitle: %s\n\n%s\n\nRules: read CLAUDE.md first; write the failing test before the fix; do not commit or push; stop when `%s` would pass.' \
  "$issue" "$title" "$(jq -r .body <<<"$meta")" "$gate")

cost=0 sid="" tries=0 outcome=blocked pr=""
prompt=$task
while [ "$tries" -lt "$max_tries" ]; do
  tries=$((tries + 1))
  args=(-p "$prompt" --output-format json --max-budget-usd "$budget" --permission-mode acceptEdits
        --allowedTools "Bash(cargo:*)" "Bash(git:*)" "Bash(scripts/*)")
  [ -n "$sid" ] && args+=(--resume "$sid")
  out=$("$claude" "${args[@]}") || true
  sid=$(jq -r '.session_id // empty' <<<"$out")
  cost=$(jq -n --argjson a "$cost" --argjson b "$(jq '.total_cost_usd // 0' <<<"$out")" '$a+$b')

  if "$gate" >"$gatelog" 2>&1; then
    git add -A
    git diff --cached --quiet || git commit -q -m "Resolve #$issue: $title"
    if [ "$(git rev-list --count "$base..HEAD")" -gt 0 ]; then outcome=green; break; fi
    prompt="The gate passes but there is no change. The issue is not resolved yet; make the change."
  else
    prompt=$(printf 'Gate `%s` failed (try %s of %s). Fix the cause, not the symptom. Last output:\n\n%s' \
      "$gate" "$tries" "$max_tries" "$(tail -n 60 "$gatelog")")
  fi
done

if [ "$outcome" = green ] && [ -z "${NO_PR:-}" ]; then
  git push -q -u origin "$branch"
  pr=$(gh pr create --title "Resolve #$issue: $title" --body "Closes #$issue" --head "$branch")
  outcome=pr
fi

mkdir -p "$(dirname "$ledger")"
jq -nc --arg issue "$issue" --arg outcome "$outcome" --arg pr "$pr" --arg branch "$branch" \
  --argjson tries "$tries" --argjson cost "$cost" --argjson secs "$(($(date +%s) - started))" \
  '{issue:$issue,outcome:$outcome,tries:$tries,cost_usd:$cost,seconds:$secs,pr:$pr,branch:$branch}' >>"$ledger"
echo "#$issue: $outcome after $tries/$max_tries tries, \$$cost ${pr:+-> $pr}"
[ "$outcome" != blocked ]
