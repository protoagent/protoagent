---
name: wave-run
description: Launch a protoagent pipeline wave (or stacked epic waves), monitor execution every few minutes, and run a systemic post-run retrospective that immediately opens separated fix PRs (protoagent engine, gates, pipelines, and rules/skills) with a /rust-engineer two-pass audit.
---

# Wave run

Work as `/rust-engineer` and follow `CLAUDE.md` and `docs/ARCHITECTURE.md` (English only in code,
comments, docs, commits, PR titles, and PR descriptions).

Orchestrate a pipeline wave — or an entire stacked epic — through one continuous loop:
**Preflight & Launch → Periodic Watch → Systemic Retro (with separated, audited fix PRs)**.

## Arguments & Modes

| Form | Behavior |
|---|---|
| `/wave-run <path/to/wave-N.md>` | Launch single wave in `feature-wave` (default) |
| `/wave-run <slug> <N>` | Resolve `$COMMON_ROOT/.protoagent/changes/<slug>/wave-<N>.md` and launch in `feature-wave` |
| `/wave-run --pipeline <name> (--task-file <path> \| "<task>") [--trust] [--no-headless] [--ticket <url\|id>]` | Launch any project pipeline with the given task |
| `/wave-run stack <slug> [--from <N>] [--trust]` | Launch `./scripts/run-epic-stack.sh <slug>` (`feature-wave-draft` stacked Draft PRs), monitor every wave until all finish `done` or stop critically, then run one unified retro |
| `/wave-run attach <run_id>` | Attach Watch + Retro to an already-running pipeline run |

Optional flag for all modes:
- `--every <minutes>` — polling interval in minutes (default: `3`; recommended range: `3`–`5`).

## Phase 1 — Preflight & Launch

1. **Resolve the shared repository root** (works across `git worktree`s):

   ```sh
   COMMON_ROOT="$(cd "$(git rev-parse --path-format=absolute --git-common-dir)/.." && pwd)"
   ```

2. **Check daemon freshness:** run `protoagent runs` and inspect stderr. If it warns
   `daemon is running an older binary`, run `protoagent daemon --restart` before launching (running
   sessions resume; avoids chasing already-fixed bugs).
3. **Validate environment:**
   - Run `protoagent pipelines` and confirm zero parse errors for the target pipeline.
   - Check active runs (`protoagent runs`) for conflicts (especially if `worktree = false`).
   - Check free disk space (`df -h`); each Rust worktree `CARGO_TARGET_DIR` is ~14 GB.
4. **Launch** (skip if using `attach <run_id>`):
   - **Single wave / custom pipeline:** headless mode is the default on `protoagent run`
     (`--no-headless` forces a PTY terminal). Pass `--trust` only with explicit owner approval.

     ```sh
     OUT="$(protoagent run <pipeline> --task-file "<path>" [--trust] [--no-headless] [--ticket "<id>"])"
     RUN_ID="$(printf '%s' "$OUT" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')"
     ```

   - **Stack mode:** launch `./scripts/run-epic-stack.sh <slug> [--from <N>] [--trust]` in the
     background and log output to `$COMMON_ROOT/scratchpad/wave-run-<slug>.log`. Track each wave's
     `RUN_ID` as it starts.
5. **Create the live Observation Log** (gitignored under `.protoagent/reflections/`):

   ```sh
   REFLECT_FILE="$COMMON_ROOT/.protoagent/reflections/$(date +%Y-%m-%d)-<slug-or-run-id>.md"
   ```

   Record start timestamp, `origin/main` SHA (`git rev-parse origin/main`), mode/pipeline, task
   path or slug, `RUN_ID`(s), and polling interval.

## Phase 2 — Periodic Watch (every 3–5 minutes)

Use the runtime's native non-blocking scheduler:
- In `agy`: use the `schedule` tool (recurring cron or one-shot timer matching `--every`).
- In Claude Code: use `/loop <N>m` or an equivalent non-blocking timer.
- **Never** poll with a blocking shell `sleep` loop.

On each tick:

1. **Read run state:** query `protoagent runs` (JSON) for every tracked `RUN_ID` — capture `state`,
   current step, attempt counter, elapsed time, reported cost, and any pause/failure reason. In
   Stack Mode, also inspect the tail of `$COMMON_ROOT/scratchpad/wave-run-<slug>.log` to catch newly
   launched waves and Draft PR URLs.
2. **Inspect run artifacts** in `$COMMON_ROOT/.protoagent/runs/<run_id>/`:
   - `run.json` (step transitions, timestamps, verdicts, cost)
   - `handoff-*.md` (completed step summaries)
   - `feedback-*.md` (failure/rejection feedback sent to retried steps)
   - `unverified-*.txt` (skipped or unrun checks)
   - `pr.md` and `stack-run.env` (if present)
3. **React to state:**
   - **Running normally:** log concise progress only if step/state/attempt changed; keep watching.
   - **Waiting at a human gate** (e.g. `approve`): present a concise summary (scope/diff summary,
     `audit-claude` / `audit-agy` verdicts, `unverified-*.txt` contents, elapsed time, reported cost)
     and ask the owner to approve, reject, or skip (`protoagent run approve|reject|skip <run_id>`).
   - **`paused` / `failed` / `no progress` / suspected stall:** immediately diagnose:
     - `protoagent doctor <session>` (redacted `*.wire.jsonl` ACP/RPC diagnostics)
     - `protoagent log <session>` (recent session output)
     - relevant tail of `~/.protoagent/daemon.err`
     Append a timestamped incident entry (symptoms, log excerpts, hypothesis) to `$REFLECT_FILE`.
     Apply `protoagent run retry <run_id>` or `protoagent run replay <run_id> <step> [feedback]`
     **only** for clearly transient/recoverable failures (e.g. temporary network flake or tunnel
     reconnect); otherwise escalate to the owner with the evidence.
4. **Hard trust-snapshot rule:** **never** edit `.protoagent/pipelines/*.toml`,
   `.protoagent/steps/*`, `.protoagent/agents.d/*.toml`, or `.protoagent/roles.json` while any wave
   or stack is active. Per `docs/PIPELINES.md` §3, trust is re-verified before every step and any
   edit mid-run pauses live execution.
5. **Stack Mode completion rule:** keep watching across wave boundaries until all waves finish in
   state `done` or the runner stops on a critical error (`paused`, `failed`, `aborted`, or non-zero
   exit). Record every opened Draft PR URL in wave order.

Once the single run (or entire stack) reaches a terminal state (`done`, `failed`, `aborted`, or
unrecoverable critical stop), cancel the recurring schedule and proceed immediately to Phase 3.

## Phase 3 — Systemic Retro (Post-Run Root-Cause Elimination)

### 3.1 Collect Evidence

Gather all evidence for the completed run(s):
- `$COMMON_ROOT/.protoagent/runs/<run_id>/run.json` (for every run in the wave or stack)
- `protoagent runs --stats` (aggregated metrics from `core::pipeline::metrics`)
- All `handoff-*.md`, `feedback-*.md`, and `unverified-*.txt` files in each `run_dir`
- `protoagent doctor <session>` output for every session that stalled, errored, or timed out
- Relevant `~/.protoagent/daemon.err` lines from the run window
- The live Observation Log accumulated in `$REFLECT_FILE`

### 3.2 Root-Cause & Prevention Ladder (5-Why)

For each failure, pause, stall, false audit rejection, unnecessary retry, skipped check, or
operational surprise, perform a **5-Why** analysis and classify the fix into the **strongest
(lowest-numbered) layer** that prevents recurrence:

| Priority | Layer | Paths | Why this layer wins |
|---|---|---|---|
| **1 (strongest)** | `protoagent` engine / CLI / UI | `crates/**`, `docs/components/*.md`, `docs/INDEX.md` | Fixes runtime bugs structurally with a regression test that fails without the fix |
| **2** | Mechanical gates | `scripts/arch-check.sh`, `crates/ui/clippy.toml`, `.protoagent/steps/gate.sh` | Deterministic check catches the defect 100% of the time without relying on prompt compliance |
| **3** | Pipeline & step configs | `.protoagent/pipelines/*.toml`, `.protoagent/steps/*.sh`, `scripts/run-epic-stack.sh`, `docs/PIPELINES.md` | Fixes step wiring, timeouts, `requires`, `cacheable`, scripts, and trims redundant/obsolete prompt rules |
| **4 (last resort)** | Rules & skills | `CLAUDE.md` (`Engineering lessons`), `.claude/skills/*` | Only for judgment heuristics that cannot be enforced mechanically |

Triage discipline:
- Always ask *"can Layer 1 or Layer 2 catch this deterministically?"* before adding prose to Layer 3 or Layer 4.
- **Anti-bloat rule:** when touching pipeline prompts (Layer 3), move mechanically checkable rules up to Layers 1–2 and remove duplicates or obsolete bans.
- **Exclude wave-local feature bugs:** defects inside the feature code being implemented belong in the wave PR (or replay), not in systemic retro PRs.
- If no systemic issues occurred, record that finding with concrete evidence in `$REFLECT_FILE`, skip PR creation, and jump to 3.5.

### 3.3 Immediately Open Separated PRs (No Confirmation Pause)

Do **not** pause for owner confirmation before opening retro PRs. **Never mix layers in a single
PR.** Create one fresh `git worktree` from `origin/main` per affected PR group (with its own
branch and, if compiling Rust, its own `CARGO_TARGET_DIR`):

- **PR Group A — Layer 1 (`protoagent` Rust engine / CLI / UI):**
  - Work strictly as `/rust-engineer`: minimal root-cause fix, `docs/components/*.md` / `docs/INDEX.md`
    updated if behavior/modules changed, and a regression test exercising the broken path (verify it
    fails when the fix line is reverted).
  - Run all local gates:
    - `./scripts/arch-check.sh`
    - `cargo fmt --all --check`
    - `cargo clippy --workspace --all-targets -- -D warnings`
    - `cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings`
    - `env -u CLAUDE_CODE_SESSION_ID cargo test --workspace`
    - `env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-cli`
    - If UI changed: wgpu tests with `--nocapture` (confirm no `"skipped"` line) and re-recorded /
      visually inspected snapshots.
  - Branch `fix/retro-<slug-or-id>-...`, PR title `fix(<scope>): ...`, body containing incident
    evidence, 5-Why root cause, exact verification commands/results, and reference to the run ID(s).

- **PR Group B — Layer 3 + `.protoagent/steps/gate.sh` (pipelines & step scripts):**
  - Validate every modified shell script with `bash -n <script>`.
  - Run `protoagent pipelines` and `./scripts/arch-check.sh`.
  - Branch `chore/retro-<slug-or-id>-pipelines`, PR title `chore(pipeline): ...`, body noting the
    **trust snapshot will change on merge** (re-approval required before the next run) and listing
    any prompt rules promoted up to Layers 1–2 or trimmed.

- **PR Group C — Layer 2 repo guardrails & Layer 4 (`scripts/arch-check.sh`, `crates/ui/clippy.toml`, `.protoagent/hooks/*`, `.claude/skills/*`, `CLAUDE.md`):**
  - Run `./scripts/arch-check.sh` (and `cargo clippy --workspace --all-targets -- -D warnings` if
    `crates/ui/clippy.toml` changed).
  - Branch `chore/retro-<slug-or-id>-rules`, PR title `chore(skills): ...` or `chore(ci): ...`.
  - Explicitly mark the PR body **"Human merge required"** (per `.claude/skills/pr-merger/SKILL.md`,
    autonomous mergers never merge `.claude/skills/`, `.protoagent/hooks/`, `scripts/arch-check.sh`,
    or `crates/ui/clippy.toml`).

Keep each PR focused, commit with explicit staged paths (never `git add -A`), push, and open via
`gh pr create`.

### 3.4 Mandatory `/rust-engineer` Two-Pass Audit on Every Retro PR

Before finalizing, audit **every** opened retro PR diff against `origin/main` as `/rust-engineer`
(in the PR worktree, before removing it):

- **Pass 1 — Spec, root cause & scope:**
  - Fixes the actual root cause (no boolean flags, retries, or band-aids layered over a broken invariant).
  - Strict layer separation (no Rust + pipeline + skill/guardrail mixing).
  - Affected docs updated; no dead code, unused helpers, or prompt bloat.
- **Pass 2 — `protoagent` invariants & soundness:**
  - `ARCH-01..05` crate, async (`tokio` only in `crates/ui`), OS (`target_os` only in `crates/sys`),
    and doc boundaries.
  - Lock order (`Registry` / `Session`), single state owner (`turn.rs`), no work moved out of a lock
    without preserving serialization.
  - Frozen v1 formats (`#[serde(default)]`, no renamed/removed fields), protocol wire-shape test +
    `is_unknown_request` fallback for new requests.
  - Keep `lock().unwrap()`; eliminate other non-test `unwrap()`.
  - `unsafe` soundness: verify every `// SAFETY:` invariant actually holds (aliasing, lifetime,
    alignment, signal-safety) and check whether safe `std`/`nix` covers it.
  - Regression test calls the broken code path and fails without the fix.
  - Trust-snapshot, sandbox (`ctl.sock`, `sandbox_writable`, `sandbox_env`), and secret-redaction
    implications checked.

If any blocking finding is found, fix it on that PR branch, re-run the affected verification gates,
push, and re-audit until clean. Append a concise **`## /rust-engineer Audit`** summary to the PR
body (or post it as a PR comment) stating both passes and any findings resolved.

After auditing and pushing each retro PR, **delete its worktree and its `CARGO_TARGET_DIR`**
(~14 GB each) and any temporary scratch files.

### 3.5 Finalize Reflection & Report

Update `$REFLECT_FILE` with:
- Run metrics (`protoagent runs --stats`, duration, attempts, cost, pauses, unverified checks)
- Root-cause table (`Incident | 5-Why Root Cause | Layer (1–4) | Non-Recurrence Proof | PR`)
- Opened retro PR URLs, grouped by layer, with `/rust-engineer` audit status and human-merge flags
- Wave PR URLs (and in Stack Mode, the reminder to retarget child PRs with
  `gh pr edit <child> --base main` before merging any base PR with `--delete-branch`)

Reply concisely to the owner with the summary, wave PR status, and all opened retro PR links.

## Never

- **Never** auto-merge wave PRs or retro PRs.
- **Never** edit trust-snapshot inputs (`.protoagent/pipelines/*.toml`, `.protoagent/steps/*`,
  `.protoagent/agents.d/*.toml`, `.protoagent/roles.json`) while a wave or stack is running.
- **Never** mix Layer 1 (Rust), Layer 3 (pipelines), and human-gated Layer 2/4 changes in one PR.
- **Never** poll with blocking shell `sleep` loops.
- **Never** leave retro `git worktree`s or per-worktree `CARGO_TARGET_DIR` directories behind.
- **Never** skip the `/rust-engineer` two-pass audit on a retro PR.
