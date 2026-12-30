# UX Heuristics & Core Journeys

Reference checklist for `/product` audits, drift checks, and feature evaluations in `protoagent`.
Inspect the listed snapshots and docs before reporting findings.

## 1. The 7 Core User Journeys

### J1. First-Run & Onboarding
- **Sources:** `README.md`, `docs/ui/SPEC.md`, `crates/ui/tests/snapshots/home-*.png`,
  `crates/cli/src/`.
- **Check:**
  - Can a new user go from install (`brew` / `install.sh`) to a live agent session in <60 seconds?
  - Are missing prerequisites (no agent CLI on `PATH`, missing `git`, daemon stopped) explained with
    a single actionable next step?
  - Do empty screens (`General`, fresh project, zero runs, zero PRs) teach the next step instead of
    showing a blank box?
  - Does `README.md` accurately reflect what the product feels like today?

### J2. Multi-Agent Command Center (5–15 Concurrent Sessions)
- **Sources:** `rail-*.png`, `home-*.png`, `project-*.png`, `queue*.png`, `docs/ui/SYSTEM.md` §1/§5.
- **Check:**
  - Can the operator tell within 2 seconds which sessions need attention (`waiting`, `error`,
    `ready`) vs. which are happily running?
  - Does the header attention counter match the queue and rail mental model without duplicate or
    conflicting badges?
  - When 10+ sessions span multiple projects or windows, do colour tags, group badges, and labels
    stay scannable without visual noise or truncation of the distinguishing part of the name?
  - Is notification/badge fatigue kept low (no false `waiting` states, no spam for background work)?

### J3. Active Session: Terminal & Headless Feed
- **Sources:** `feed-*.png`, `inspector-*.png`, `docs/components/terminal.md`, `docs/ui/SPEC.md`.
- **Check:**
  - Is switching between PTY terminal and headless feed predictable, and are differences in
    capabilities clear?
  - Are permission cards (Allow / Always / Deny), tool diffs, and Turn Stop actions unmistakable and
    safe against accidental clicks or wrong-session input?
  - Do composer ergonomics (`/command`, `@file`, multiline paste, send/stop) match user muscle
    memory?
  - Note explicitly that the live `wgpu` terminal shader and scrollback search are not covered by
    tiny-skia snapshots.

### J4. Worktree, Files & PR Review Loop
- **Sources:** `files-*.png`, `pr-*.png`, `inspector-*.png`, `docs/components/pr-viewer.md`.
- **Check:**
  - Does the path from "agent edited files in worktree `pa/<name>`" → "inspect local diff" →
    "review PR & CI" → "merge & clean up worktree" feel like one coherent loop?
  - Are destructive or git-mutating actions (revert file, delete worktree, merge PR) clearly
    labeled with accurate scope?
  - Is PR status (draft, checks failing, requested reviewers, mergeable) immediately actionable
    without jumping to the browser for routine reviews?

### J5. Fleet & Remote Linux Nodes
- **Sources:** `move-dialog*.png`, `halt-*.png`, `docs/components/fleet.md`,
  `docs/ui/FLEET-DESIGN.md`.
- **Check:**
  - Can users always tell whether a session/file/command runs locally or on a remote node?
  - When a node is unreachable, lagging on an older daemon build, or halted, is the failure honest
    and is the recovery action obvious?
  - Does moving a live session explain what moves, what pauses, and what happens if the move fails?

### J6. Pipelines, Roles & Project Config
- **Sources:** `pipeline-*.png`, `docs/PIPELINES.md`, `docs/FACTORY.md`,
  `docs/components/pipeline.md`.
- **Check:**
  - Can a user understand the difference between a `role`, a `pipeline`, and a `run` without
    reading internal docs?
  - Are trust prompts (project scripts, `roles.json`, `agents.d`) clear about *what* is being
    trusted and *why* trust was invalidated?
  - On `paused`, `failed`, or human-gate steps, are recovery options (retry, resume, inspect
    output, abort) obvious and non-destructive?
  - Are broken references (missing role/skill/profile) surfaced before launching a run?

### J7. CLI & Keyboard-First Ergonomics
- **Sources:** `docs/components/cli.md`, `docs/components/keys.md`, `crates/cli/src/`.
- **Check:**
  - Do CLI commands, flags, and output match UI terminology (`project`, `assignment`, `role`,
    `run`, `node`)?
  - Are common operations reachable via `Ctrl+P` palette and documented in `?` without relying on
    hidden key hints?
  - Do CLI errors tell the user *how to fix the problem*, not just what failed?
  - Do Linux and macOS conventions feel native (`Cmd` vs `Ctrl`, window lifecycle, system pickers)?

## 2. Orchestrator UX Criteria (Air-Traffic Control Lens)

In a multi-agent orchestrator, the user is an **operator / dispatcher**, not a synchronous chat
typer. Evaluate every workflow against these five criteria:

1. **Attention Budget & 3-Tier Compression**
   - Tier 1 (Glance): Only what needs a human decision *right now* (`waiting`, `error`, `ready`).
   - Tier 2 (Scan): Milestones, handoffs, changed files, PR links, and subagent summaries.
   - Tier 3 (Drill-down): Raw PTY output, tool payloads, and full logs strictly on demand.
   - Red flag: forcing the user to open raw logs just to learn whether a session is healthy or stuck.
2. **Time-to-Review (TTR) vs. Compute Time**
   - Generation outpaces human reading; the real bottleneck is **review → diff → CI → merge**.
   - Count context switches and window hops from "agent finished" to "PR merged & worktree cleaned".
3. **Permission Fatigue & Risk-Tiered Autonomy**
   - Tier 1 (autonomous): Read-only inspection, local tests, safe exploration — silent, no prompt.
   - Tier 2 (batched/deferred): Routine edits and branch writes — reviewable together as a diff.
   - Tier 3 (hard interrupt): Destructive git ops, external writes, `prod` nodes, untrusted scripts —
     explicit pause with clear side-effect preview.
   - Red flag: training users to spam *Allow* across 6 concurrent sessions.
4. **Trust Calibration, Reversibility & Failure Attribution**
   - Support diff-first previews and easy rollback when an agent goes off-track.
   - On failure, attribute *where* it broke: orchestrator/pipeline engine, agent worker, external
     tool/CI, or daemon/SSH transport — never dump an opaque blob.
5. **Ghost Failures, Stall Visibility & Worktree/Cost Friction**
   - Surface stalled/looping sessions before they burn time and tokens while pretending to be
     `running`.
   - Flag setup friction for parallel worktrees (env/deps/ports/trust) and hidden token/cost burn
     per run or session.

## 3. Anti-Bloat & Craft Checklist

Before endorsing any new feature, screen, toggle, or setting, verify:

1. **Subtract & justify moving parts:** Can this be solved by deleting, merging, or tightening an
   existing flow instead of adding a new tab, flag, modal, or abstraction?
2. **Zero entry ceremony:** Does it slow down starting a plain agent session?
3. **Concept budget:** Can it reuse an existing noun (`project`, `assignment`, `role`, `run`,
   `node`) instead of inventing a new one?
4. **80/20 placement:** Should it live behind `Ctrl+P`, a context menu, or CLI before earning
   permanent chrome in the header/rail?
5. **Honest failure recovery:** What does the user see when the network drops, a token expires, the
   daemon restarts, or the remote daemon is older?
6. **Progressive disclosure:** Is the default zero-config path clean while power users still get
   full control?
7. **Maintenance tax:** Does it fragment state across UI/daemon/CLI or add permanent snapshot and
   docs surface?

## 4. Classification Rule: `[UX/product]` vs `[visual -> /design]`

- Tag **`[UX/product]`** when the root cause is: missing or dead-end flow, unclear mental model or
  terminology, missing empty/loading/error/recovery state, poor default, wrong action placement,
  cognitive overload, notification/permission fatigue, keyboard/CLI parity gap, or unnecessary
  feature bloat.
- Tag **`[visual -> /design]`** when the flow and meaning are already right, and the problem is:
  spacing, alignment, contrast, truncation tunable by layout, color token usage (`SYSTEM.md` §1),
  icon clarity, or visual hierarchy on screen.
- When both apply, split them into two separate items so `/product` fixes the contract and `/design`
  owns the pixels.
