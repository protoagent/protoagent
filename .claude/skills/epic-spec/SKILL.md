---
name: epic-spec
description: Plan and track a multi-PR feature or cross-crate epic using a lightweight local change pack (Clarify -> spec.md + contract.json -> Analyze -> Waves -> Close-out) without duplicating docs/.
---

# Epic spec

Work as `/rust-engineer` when designing and writing Rust code. Plan and execute a large feature or
cross-crate epic with minimal ceremony while keeping `docs/` as the single source of truth. Follow
`CLAUDE.md` and `docs/ARCHITECTURE.md`.

## When to use / skip

- **Use** for cross-crate features, new subsystems, wire-protocol changes, or multi-PR epics.
- **Skip** for bug fixes, `issue-loop` passes, local refactors, or minor UI tweaks.

## Location (zero repo clutter, shared across worktrees)

Resolve the shared repository root so every `git worktree` sees the same active pack:

```sh
COMMON_ROOT="$(cd "$(git rev-parse --path-format=absolute --git-common-dir)/.." && pwd)"
PACK_DIR="$COMMON_ROOT/.protoagent/changes/<slug>"
```

`.protoagent/changes/` is gitignored (never committed; enforced by `ARCH-05` in
`scripts/arch-check.sh`). Each pack contains **2 core files** (`spec.md`, `contract.json`) plus
generated wave task files (`wave-<N>.md`) for pipeline runs:

1. **`spec.md`** (<= 150 lines):
   - **Goal & Non-goals** — what is built and what is explicitly out of scope.
   - **Clarified Decisions** — choices locked during Clarify so later sessions do not revisit them.
   - **Architecture & Boundaries** — crates, locks, wire formats, UI tokens, and invariants touched.
   - **Docs to Update on Close-out** — exact `docs/components/*.md`, `docs/INDEX.md`, or `CLAUDE.md` files.
   - **Waves** — independent PR-sized slices, each executable in a fresh session/worktree. Keep
     each wave PR scoped to 1–2 subsystems (~15–20 files) to avoid multi-round audit rework.

2. **`contract.json`** (machine-checkable validation contract):

```json
{
  "epic": "<slug>",
  "docs_targets": [
    "docs/components/daemon.md",
    "docs/components/protocol.md"
  ],
  "criteria": [
    {
      "id": "C1",
      "wave": 1,
      "description": "Concrete observable behavior required by the epic",
      "verify": "cargo test -p protoagent-daemon <test_name>",
      "passes": false,
      "evidence": null
    }
  ]
}
```

**Contract rule:** once approved, never rewrite or drop `description` or `verify` without owner
approval. Only flip `passes` to `true` and fill `evidence` (commit hash, test summary, or command
output) after actually running `verify`.

## Lifecycle

1. **Clarify** — Read relevant `docs/components/*.md`, `docs/ARCHITECTURE.md`, and code. Ask 3–5
   concrete questions about ambiguities, edge cases, and trade-offs, with a recommended default for
   each.
2. **Draft** — Create `$PACK_DIR/spec.md` and `$PACK_DIR/contract.json`.
3. **Analyze** — Cross-check the draft against `docs/ARCHITECTURE.md` (crate boundaries, no `tokio`
   in `core`/`daemon`, `target_os` in `crates/sys`, lock order, frozen v1 formats, UI tokens and
   snapshots) and `CLAUDE.md` engineering lessons. Wait for owner sign-off before coding. Once
   approved:
   - Generate `$PACK_DIR/wave-<N>.md` for the next wave (or all planned waves):
     - **Line 1:** English conventional commit title, e.g. `feat(ui): …` (the `implement` step keeps it as
       line 1 of `pr.md`, which `.protoagent/steps/pr.sh` uses as the PR and commit title).
     - **Body:** wave goal, exact paths to `$PACK_DIR/spec.md` and `$PACK_DIR/contract.json`,
       criterion IDs (`C*`) to close, and their exact `verify` commands.
   - **Explicitly offer to launch** the wave via `/wave-run <slug> <N>` (wraps
     `protoagent run feature-wave --task-file "$PACK_DIR/wave-<N>.md"` with periodic monitoring and
     a systemic post-run retrospective) instead of asking the owner to paste prompts into the UI.
     In All-Waves Mode, generate all `wave-1.md`..`wave-N.md` and offer `/wave-run stack <slug>`
     (wraps `./scripts/run-epic-stack.sh <slug>`) or queueing for the autonomous `local_waves`
     trigger worker via `protoagent queue add <slug>` (pass `--workdir "$COMMON_ROOT"` from a
     worktree) instead (see below).
4. **Execute by Waves** — Default path: launch `$PACK_DIR/wave-<N>.md` via `/wave-run <slug> <N>`
   (or directly with `protoagent run feature-wave --task-file "$PACK_DIR/wave-<N>.md"`; headless is
   default, pass `--no-headless` to force a PTY, and pass `--trust` only with explicit owner
   approval). For continuous multi-wave execution as stacked Draft PRs,
   see **All-Waves Mode** below. Each wave runs in a fresh worktree and context. When running
   a wave interactively instead of via pipeline:
   - Work as `/rust-engineer`: read `spec.md` and `contract.json` from `$PACK_DIR`.
   - Run every wave criterion's `verify` command (`env -u CLAUDE_CODE_SESSION_ID` for Cargo tests;
     wgpu tests with `--nocapture` and confirm no `"skipped"` line; if touching `crates/core`,
     also run `cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings`).
   - Update `passes` and `evidence` in `contract.json`.
   - Run `./scripts/ci.sh` (includes `./scripts/arch-check.sh`).
   - Paste a short table of closed criteria (`id`, `description`, `verify`, `evidence`) into the PR
     description.
5. **Close-out** — When all criteria pass, update every file listed in `docs_targets` in the final
   PR so `docs/` reflects the shipped behavior, then delete `$PACK_DIR`.

## All-Waves Mode (Stacked Draft PRs)

Use this mode when the owner asks to run all waves continuously (for example,
`/epic-spec ... --all` or "run all waves").

1. **Generate all wave files** — After `Analyze` sign-off, create `$PACK_DIR/wave-1.md` through
   `$PACK_DIR/wave-N.md` for every planned wave. Keep line 1 of each file as its English
   conventional commit / PR title, and include exact paths to `$PACK_DIR/spec.md` and
   `$PACK_DIR/contract.json`, criterion IDs (`C*`), and their exact `verify` commands.
2. **Offer and launch the stack runner** — After owner approval, use `/wave-run stack <slug>` (adds
   periodic monitoring and one unified post-run retrospective with separated fix PRs) or run the
   script directly:

   ```sh
   ./scripts/run-epic-stack.sh <slug>
   ```

   Pass `--trust` only with explicit owner approval. Each wave runs sequentially via
   `feature-wave-draft`, opening stacked Draft PRs (`wave-1 -> main`, `wave-2 -> wave-1`, ...).
   Alternatively, if the project has a trusted `local_waves` trigger in `.protoagent/triggers.toml`,
   enqueue the approved pack with `protoagent queue add <slug>` (passing `--workdir "$COMMON_ROOT"`
   when invoked from a worktree) so the daemon's `trigger-loop` executes waves sequentially in the
   background (`protoagent queue ls|pause|resume|rm`).
3. **Run until completion or critical error** — Do not stop early between waves. Monitor the
   runner until all waves finish in state `done` or a critical error stops the stack (`paused`,
   `failed`, `aborted`, or a non-zero exit from `run-epic-stack.sh`).
4. **Never merge automatically** — Keep every PR in Draft for human review.
5. **Final report:**
   - **On success:** list all opened Draft PR URLs in wave order, summarize `contract.json` pass
     status, and include the stacked-PR merge reminder: retarget each child PR to `main`
     (`gh pr edit <child> --base main`) before merging its base PR with `--delete-branch`, because
     deleting the base branch auto-closes child PRs.
   - **On critical failure:** stop immediately and report the failing wave, pipeline run ID,
     failure state/reason, and the resume command:

     ```sh
     ./scripts/run-epic-stack.sh <slug> --from <N>
     ```
