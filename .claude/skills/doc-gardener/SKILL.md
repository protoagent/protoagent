---
name: doc-gardener
description: Periodic documentation drift check - verify docs/INDEX.md and docs/components/*.md against the codebase and open one small sync PR if anything drifted.
---

# Doc gardener

Work as `/rust-engineer` and follow `CLAUDE.md` and `docs/ARCHITECTURE.md`.

## Rules

- Fix **only** verified factual drift: file paths, module maps, symbol/request/command names, and
  script references.
- Never invent rationale, never change Rust code behavior, and never rewrite historical
  `docs/research/*.md` bodies.

## Pass

Work in a fresh `git worktree` from `origin/main` on branch `docs/garden-YYYY-MM-DD`.

1. Run `./scripts/arch-check.sh` to catch missing `docs/INDEX.md` entries (`ARCH-04`) and any
   tracked temporary change packs (`ARCH-05`).
2. **Module map drift (`docs/INDEX.md`):** compare `crates/*/src/` against `## Where Code Lives`
   in `docs/INDEX.md`. Add missing modules, remove deleted ones, and fix renames.
3. **Component & guide drift (`docs/components/*.md`, `docs/ARCHITECTURE.md`, `docs/WORKFLOW.md`):**
   verify referenced file paths, module names, `Request` variants, CLI commands, and script paths
   against the codebase. Fix broken or stale references.
4. **Stale local packs (report only):** inspect
   `$(cd "$(git rev-parse --path-format=absolute --git-common-dir)/.." && pwd)/.protoagent/changes/`
   for packs whose criteria all pass or whose epic is already merged. List them for the owner
   without deleting them automatically.
5. **Verify & PR:** if no doc drift was found, remove the worktree and report `No doc drift found.`
   Otherwise:
   - Run `./scripts/arch-check.sh` and confirm it passes.
   - Review `git diff` to confirm every edit is factual and minimal.
   - Stage files by explicit paths (never `git add -A`), commit, push, and open one compact PR
     titled `docs: garden docs drift (YYYY-MM-DD)` listing every verified fix.
   - Remove the temporary worktree.
