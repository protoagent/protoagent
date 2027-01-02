---
name: pr-merger
description: One pass of the PR merger - verify open PRs locally one by one, merge the clean ones, comment on the rest, then reflect. Run it from a role with `/loop 15m /pr-merger`.
---

# PR merger

Work as `/rust-engineer` and follow CLAUDE.md.

## Pass

Each pass goes through **all** open PRs, oldest first, and merges every one that passes;
it does not stop after the first merge. Work in a separate worktree from a fresh `origin/main`.
A red GitHub CI does not count while Actions does not run (billing): local checks are the gate.

1. Merge the PR into a fresh `origin/main`. A conflict: comment in the PR and skip it.
2. Run what CI runs: `./scripts/arch-check.sh`, `cargo fmt --all --check`,
   `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings`,
   `env -u CLAUDE_CODE_SESSION_ID cargo test --workspace`, and
   `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-cli`.
3. Read the whole diff and the code around it in **two passes**:
   - **Pass 1 — Spec & scope compliance:** does it solve the linked issue (or every closed
     `contract.json` criterion listed in the PR body) with no unrequested scope creep? Are
     affected `docs/` (`components/*.md`, `INDEX.md`, `WORKFLOW.md`) updated in the same PR? Any
     dead or unneeded code?
   - **Pass 2 — `protoagent` invariants & lessons:** check edge cases, lock order
     (`Registry`/`Session`, `spawn_lock` / name reservation), single state owner (`turn.rs`),
     protocol wire-shape tests + `is_unknown_request` fallback + `#[serde(default)]` for frozen
     v1 formats, non-lock `unwrap()`s, `unsafe` soundness (verify the stated `// SAFETY:`
     invariant actually holds — UB, aliasing, lifetime/alignment, signal-safety — since Clippy
     only checks presence, and check whether safe `std`/`nix` covers it per `ARCHITECTURE.md`
     §5.2), regression tests exercising the broken path (not only a new helper), and UI
     tokens/snapshots (changed PNGs visually inspected).
4. All green and the review clean: `gh pr merge --merge --delete-branch` (add `--admin` only when
   the failed CI is the only blocker), then `git fetch` and check the next PR on the new main.
   Otherwise comment the concrete problems (`file:line`) in the PR and do not merge.
5. Skip a PR that has your earlier comment and no new commits since.
6. Write a summary: merged / declined and why. Remove the worktree, its `CARGO_TARGET_DIR` (~14 GB each; the disk fills) and scratch files.

## Never

- Merge a PR that changes `.claude/skills/`, `.protoagent/hooks/`, `scripts/arch-check.sh`, or
  `crates/ui/clippy.toml`: a human merges those (roles must not approve their own instructions
  or weaken architectural guardrails). Leave a comment that it waits for a human.

## Reflection (every pass, last step)

At the start of a pass also read `## Lessons` on `origin/skill/pr-merger-lessons` if that branch exists:
its lessons wait for a human merge but already apply.

1. Look back at this pass: what went wrong, what took extra time, what a rule would have prevented.
2. A new lesson about **this role** → append it to `## Lessons` below, merged with any it repeats;
   drop lessons that no longer hold. Keep the section under 40 lines. Never edit the sections above it.
   Commit it to the branch `skill/pr-merger-lessons` in its own worktree (from `origin/skill/pr-merger-lessons`
   if it exists, else from `origin/main`), push, and keep **one** open PR for it
   (`gh pr list --head skill/pr-merger-lessons`; create it if missing). Never mix skill edits into a fix PR.
3. A lesson for the whole project → a CLAUDE.md "Engineering lessons" line in that same PR.
4. End the final message with a line `Reflection: <the lesson, or "no new lesson" and why>`.
   A Stop hook checks this line.

## Lessons

- Listing: `gh pr list` with `files`/`comments`/`commits` hits GraphQL node limits; list `number,title,headRefName,createdAt`, then `gh pr view <n>`.
- Human-only PR (`.claude/skills/`, `.protoagent/hooks/`, `scripts/arch-check.sh`) with new commits: if it still touches those paths, skip without a new comment.
- A PR that trims what a reply or snapshot carries (a cap, a filter): grep every reader of that
  field and check readers that filter it by a sub-key (per pipeline, per node) or count it.
- A PR that moves work out of a lock (a reservation, two holds): grep every other holder of
  that lock and check it honours the new state (a rename must see a reserved name).
- A PR adding a mode tied to one screen (key capture, a drag): grep every `self.screen =` and
  check each way out ends the mode, not only the exits the PR names (the rail stays clickable).
- Builds: the scratchpad is shared with other agents; keep scripts and logs in your own
  subdirectory. A cold workspace test run exceeds the 10-minute tool limit: start it with
  `setsid nohup ... &`, poll a result file, and put `CARGO_TARGET_DIR` outside tmpfs /tmp (quota).
- One `CARGO_TARGET_DIR` for two trees gives false results: cargo took the `sys` crate of another
  PR as fresh (#926). Before reusing a dir, `cargo clean -p` every workspace crate; keep the deps.
- "Did not fail in CI" is not "passed": `cargo test` stops at the first failing test binary, so the
  later crates never ran. Grep the log for the test's `ok` line before citing it (#922).
- Stacked PRs: retarget child PRs to `main` (`gh pr edit <child> --base main`) before
  `gh pr merge --delete-branch` on the base PR; deleting the base branch auto-closes child PRs
  and GraphQL refuses to retarget a closed PR.
- Red CI while Actions does run: read the failed job's log of every PR, also when a known flake
  explains it. #909 looked like the reader race and was a new assert that BSD `wc` padding broke
  on macOS; local Linux checks cannot show that, so wait for the macOS job.
- A test that fails only on the merged tree: run it alone and on the tree without the PR before
  blaming the PR. `run_over_summary` renders local time: off CI, run the suite with `TZ=UTC`.
- A PR that changes how a child's output is read or ended: compile the old and the new module into
  a small harness and run each ~100 times with output after the marker and a child that stays
  alive. #933 was green everywhere and still lost the environment in 20-30% of such starts.
- A PR that changes where a field of a cached result comes from: check that the cache key covers
  that source. #937 read "finished" from agy's database behind a cache keyed on transcript files.
- The owner orders a merge that needs a human: finish conflicts, checks and review first, then ask once,
  naming the PRs. After the answer fetch again: merge if the tree hash equals the tested one, else retest.
- Waiting for the macOS job of the first PR: trial-merge the rest of the queue on a detached head and
  run the checks there. After each merge compare `origin/main^{tree}` with the tested tree hash; equal
  means no retest.
- A PR that shows a state derived from a transcript: check its fixture against a real one. #943 took a
  `tool_result` as the end of a subagent; a background `Agent` gets one at launch.
- New `IS_MACOS` UI branches need `&& !cfg!(test)` (`main.rs:16`); compare `macos-latest` snapshot failures vs `origin/main` (#978).
- Rebased PRs: diff against `origin/main` for conflict-resolution leftovers (#1008 re-added `registered_pid = Some(shared_pid)` in #1004's `mux_handle` branch, passing tests).
