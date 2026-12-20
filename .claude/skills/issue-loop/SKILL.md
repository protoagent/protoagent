---
name: issue-loop
description: One pass of the issue loop - take the oldest open issue nobody works on, fix it in a worktree, open a PR, then reflect. Run it from a role with `/loop 15m /issue-loop`.
---

# Issue loop

Work as `/rust-engineer` and follow CLAUDE.md.

## Pass

1. Take the oldest open issue with no open PR referencing it and not claimed (see Lessons, rule 1).
   Comment in it right away that you take it, with the `(issue-loop)` tag.
2. Work in a separate worktree from a fresh `origin/main`.
3. Before code, write a plan: the root cause and every place the change reaches (callers, tests,
   fixtures). An unclear or too large issue: ask in the issue and take the next one.
4. Make the smallest complete change.
5. Before the PR run what CI runs; all must pass (GitHub CI may not run, local checks are the gate):
   `./scripts/arch-check.sh`, `cargo fmt --all --check`,
   `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings`,
   `env -u CLAUDE_CODE_SESSION_ID cargo test --workspace`, and
   `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-cli`.
6. Open the PR with `Closes #N` (or `Part of #N`): what changed, why, how it was checked.
   Comment the PR link in the issue.
7. Remove the worktree, its `CARGO_TARGET_DIR` (a per-worktree target is ~14 GB; the disk fills) and scratch files.

## Reflection (every pass, last step)

At the start of a pass also read `## Lessons` on `origin/skill/issue-loop-lessons` if that branch exists:
its lessons wait for a human merge but already apply.

1. Look back at this pass: what went wrong, what took extra time, what a rule would have prevented.
2. A new lesson about **this role** → append it to `## Lessons` below, merged with any it repeats;
   drop lessons that no longer hold. Keep the section under 40 lines. Never edit the sections above it.
   Commit it to the branch `skill/issue-loop-lessons` in its own worktree (from `origin/skill/issue-loop-lessons`
   if it exists, else from `origin/main`), push, and keep **one** open PR for it
   (`gh pr list --head skill/issue-loop-lessons`; create it if missing). Never mix skill edits into a fix PR.
3. A lesson for the whole project → a CLAUDE.md "Engineering lessons" line in that same PR.
4. End the final message with a line `Reflection: <the lesson, or "no new lesson" and why>`.
   A Stop hook checks this line.

## Lessons

1. Pick: `gh issue list` sorted by createdAt minus numbers in `Closes|Fixes|Part of #N`
   of open PR bodies (jq `scan("(?i)(?:closes|fixes|part of) #([0-9]+)")`); skip issues
   whose last comment is mine (a question, or a partial PR) — the owner posts under the
   same login, so every loop comment (taking, question, `PR (issue-loop): url`) carries
   `(issue-loop)`; jq `.comments[-1].body | test("issue-loop")`. A long list issue: do the
   stated priority, PR says "Part of #N" + what stays open — never `Closes` a partial.
   Skip a partial issue whose rest a loop PR listed as needing its own change; an owner
   comment there pointing at another issue is done in that issue's PR.
2. zsh: cwd resets per Bash call (`cd <abs worktree> &&`); quote globs (`--include='*.rs'`).
3. Cargo (one test filter per `cargo test`; a second one is silently taken as an arg):
   every call gets `timeout: 600000` (cold worktree > 2 min); tests always under
   `env -u CLAUDE_CODE_SESSION_ID`, full output to a scratchpad log (never `head`), check
   `exit=$?` + `grep -E "test result: FAILED|panicked"`. Fast loop on the target crate,
   full run once; `cargo build --workspace --all-targets` after removals/moves.
4. Scope: a bundle issue is fine whole if each item is local (one PR line per item).
   "Fix:" lines are suggestions — first read what the code already does; often a
   constant or one call site is the whole fix; for a regression, check the fix against the
   issue the code came from (#366 would bring #306 back). In the PR say why each skipped suggestion
   would only move the cost, add state, or be invasive; an item already fixed elsewhere
   (closed issue, earlier PR, main — check `git log -S`) is named and skipped.
   A tracking issue (a checklist of other issues, e.g. #254) is not a PR target: skip it.
   A design choice with a cost trade-off (GPU memory, wire format): ask in the issue with
   numbered options and a recommendation, then take the next one. A later owner comment
   that endorses one option is the answer; close linked same-root issues in one PR.
   A step this machine cannot do (manual macOS check): do the rest, record the open step
   in the docs and the PR, say so in the issue. UI audit issues: read the referenced mock
   and app PNGs (`git show <commit>:path > scratchpad`, then Read) — they often decide it;
   an unconfirmed finding explained by a later fix gets an analysis comment, no PR.
5. Incremental parsers: checkpoint at complete records, tail/end logic on a clone; test
   against a full read at several cuts.
6. PR flow: claim only what was run ("by reading" otherwise); `url=$(gh pr create ..)`
   then `gh issue comment N --body "PR (issue-loop): $url"`; note overlaps with other open PRs.
   `origin/main` already failing a gate (`cargo fmt --check`): fix it in a separate commit,
   or cherry-pick that commit from an open PR that has it (identical hunks merge clean).
7. Project-wide lessons (tests, protocol, refactors, editing, polls, messages) live in
   CLAUDE.md "Engineering lessons"; new ones of that kind go there via a PR note.

