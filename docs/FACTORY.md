# protoagent factory — "code factory" plan

Version: 0.4 (2026-12-23) · Status: Phase A (`A1–A10`), verification (`V1–V6`), parallel fan-out/fan-in + Pipeline Studio, and repo pipelines are merged; Phase B operational rollout (10 manual runs, intake, cost/stats, retiring `Issue Loop`) is in progress
Links: [`components/pipeline.md`](components/pipeline.md) (engine on which the factory is built),
[`components/verification.md`](components/verification.md) (fingerprint, `requires`, verdicts),
[`components/orchestration.md`](components/orchestration.md) (agent/human boundary, attention,
supervisor), [`research/code-factory.md`](research/code-factory.md) (2026 market research and ideas
for enhancements on top of v0.4: `spawn_pipes`/`feed_pane`, `codex`/`opencode` parity + `pricing.rs`, `Diff Viewer`, `triggers.toml` +
`Refinery`, `StepCache`, Fleet steps), `PLAN.md` §1 (vision: factory added to it 2026-11-07).

**Changes vs 0.3:**
- Phase A (`A1–A10`), verification primitives (`V1–V6`), per-session `ctl.sock`, and OS sandbox (`crates/sys/src/sandbox.rs`) merged in PR #853 (Wave 6);
- parallel fan-out/fan-in, `Step.model`, `Finding` clustering, `preflight.rs`, and Pipeline Studio (preset creator, step inspector, merged findings panel, workspace tabs for runs) merged in PRs #859, #862, #863, #873;
- repo pipelines and step scripts added: `feature-wave.toml` (#857), `issue.toml`, and `pr-merge.toml` with critical path gate (#858), plus sandboxed bash/conditional prompt fixes (`2950c3c`).

**Changes vs 0.2:**
- auto-merge is a v1 goal: a separate `pr-merge` pipeline verifies the PR and merges it if everything passes (§5.3);
- review is a step with a verdict (`verdict = true`), not `handoff --blocked`; `pr` and `merge` use `requires`
  (verification.md P2, P3);
- A5 uses per-session `ctl.sock` and OS sandbox (orchestration.md §6.1), rather than a peer pid check;
- step secrets are isolated by the sandbox, no container needed (§5.6).

**Changes vs 0.1:**
- the factory is a **protoagent pipeline** plus ticket intake and cost tracking, not a separate runner
  (`crates/factory` and F9 dropped: the engine is already in the daemon);
- the project adapter is the pipeline TOML itself and `.protoagent/steps/` scripts, without `factory.json`;
- ledger is `run.json` and `pipeline::metrics`, without `factory.jsonl`;
- added an architectural audit of the engine (§4): what needs to be closed in it before handing it
  unattended tickets;
- phases reorganized: A (harden pipelines) → B (factory) (§7).

---

## 1. Goal

Turn a ticket into a verified PR and merge it if all checks pass, on any project.
Humans stay on critical zones, command trust, and project rules (what counts as "all
good"); agents handle the rest through a pipeline with verifiable steps.

Secondary goal: measurable outcomes — share of tickets reaching a PR, share of PRs merged without
rework, cost and time per PR, number of retries/rollbacks. This informs decisions on "what to improve" and serves
portfolio tracking.

**Non-goals for v1:** custom model orchestrator, web UI, parallel steps (DAG), agent debates,
steps on other fleet nodes, opencode in agent steps.

## 2. Three layers (harness / loop / graph)

Framework against which every decision is checked (idea: post by @techwith.ram, 2026-10-25).

| Layer | Question | Covered in pipelines by | Missing for the factory |
|---|---|---|---|
| **Harness** | what the agent sees and what it is allowed to do | run worktree, step `args` (`--permission-mode`, `--allowedTools`), `--add-dir <run_dir>`, `CLAUDE.md`, TOML trust | run-step environment, trust for profiles and roles, preventing agent from approving itself, secrets in environment (§4, A1, A4, A5) |
| **Loop** | when to continue, when to stop | `on_fail` + `max_attempts`, step `timeout`, run `max_minutes`, pause | reliable handoff, cost per ticket, stop on "no progress" (A2, B5, B6) |
| **Graph** | which step is next, where the human sits | `agent` / `run` / `gate` steps, back-edges, needs-me | "critical paths" step and review as a template, ticket-driven trigger (B1, B2) |

## 3. What already exists

### 3.1. Pipeline engine (merged 2026-11-05…06, tracker #180)

- TOML `.protoagent/pipelines/<name>.toml`: `role`/`agent` steps, `run` (command via `sh -c`),
  `gate` (human prompt); `on_fail` to an earlier step, `max_attempts`, `timeout`, `max_minutes`.
- `core::pipeline::next` — pure state machine with no IO or clock; `run.json` is written atomically by a single
  engine thread in the daemon (`daemon/src/pipelines.rs`); runs survive `kill -9` of the daemon (tests T10).
- Each `agent`/`run` step is a regular assignment and session: visible in the terminal, attachable, with
  budgets, reaper, and resume working.
- Back-edge via `on_fail`: `feedback-<step>-<n>.md` (reason + 200 log lines); for a live agent session
  text is sent as `Input` only when `idle && !waiting`.
- Trust: `RunStart` verifies TOML and `.protoagent/steps/` scripts against the approved copy.
- Metrics for retro: `pipeline::metrics::aggregate` (attempts, durations, failure reasons, pauses).
- UI: Pipelines tab, run screen with graph, run row in the table, gate and pause in needs-me.
- CLI: `protoagent pipelines | run <p> "<task>" [--task-file F] [--trust] | runs | run <verb> <id>`,
  `protoagent handoff [--blocked "<reason>"]`.
- T0 (§12 `pipeline.md`): `--add-dir` + `acceptEdits` writes handoff without prompting; allowlist
  `Bash(protoagent handoff:*)` is added to step args; 8 KB prompt goes through; `\r` in `waiting`
  **approves** the command (the `idle && !waiting` rule is mandatory); `Stop` does not arrive after Esc.
  The bug found there ("`--add-dir` eats the prompt") is fixed in `cmd_suffix`.

### 3.2. Shell prototype (PR #140)

`scripts/run-issue.sh` and `scripts/factory.sh` (issue → worktree → `claude -p` → `ci.sh` gate →
PR, labels as lock) were never run against real `claude` and were removed on 2026-11-07: the factory
is built on the engine and agents, not on shell glue. Code remains in git history (PR #140).

## 4. Engine audit: what to close before the factory

Audit 2026-11-06…07 against main (`cee46ed`…`1f49b21`), issues #169–#197, and `pipeline.md` v0.2.
The core is solid: pure `next`, single writer for `run.json`, two-phase step start, durable-ack
handoff, snapshots of pipeline and roles in the run. Below is where the plan, issues, and code diverge or where
mechanics are missing for unattended operation. G-numbers are referenced from phases in §7.

### 4.1. Data passing between steps

| # | Issue | Where | Consequence |
|---|---|---|---|
| G1 | ~~Agent-step prompt went into `--add-dir`~~ | `store.rs::cmd_suffix` | **closed** in T0 |
| G2 | Missing run-step environment: `PROTOAGENT_RUN_DIR`, `_STEP`, `_ATTEMPT`, `_TASK`, `_BRANCH` (promised in §3.2 `pipeline.md` and #175); no `Assignment.step` | `manager/spawn.rs` | script does not know the run directory: cannot read `task.md`/handoff or write its own handoff |
| G3 | `{handoff}` is taken from the nearest `Done` step with an assignment — including a run step, which does not write a handoff | `next.rs::render_prompt` | agent after `test` gets a path to a non-existent `handoff-test.md` |
| G4 | On `on_fail` to a run step, feedback is written, but cannot be passed to the run step (no substitutions) | `next.rs::go_back` | closed by G2: `$PROTOAGENT_RUN_DIR/feedback-<step>-<n>.md` |

### 4.2. Step completion

| # | Issue | Where | Consequence |
|---|---|---|---|
| G5 | An agent step completes only via explicit `protoagent handoff`. The promised check for `handoff-<step>.md` on `Stop`/`Changed` (§4, §10 `pipeline.md`) is missing; the engine only uses `idle` for `pending_input` | `next.rs`, `pipelines.rs` | agent finishes its turn and forgets handoff → step hangs until the 120 min timeout |
| G6 | CLI `handoff` waits 1 s and always exits 0; the daemon holds the reply until written to disk (up to 30 s) | `cli/src/main.rs`, `pipelines.rs::handoff` | full queue or busy engine → agent thinks it submitted the step, run stalls (together with G5) |
| G7 | Time spent while the agent waits for a human (`waiting`, permissions dialog) counts toward the step `timeout` | `next.rs::check_deadlines` | unanswered permission prompt overnight → step fails; contradicts "waiting — run is untouched" |
| G8 | After a daemon crash, a run step is re-executed from scratch | `sh` without resume | non-idempotent command (`gh pr create`, deploy) runs twice; the plan does not specify this |
| G17 | Crash between the assignment file and `Starting` leaves an orphan assignment (solution exists in #175, not implemented) | `pipelines.rs::exec(CreateStep)` | junk row in the table, harmless |

### 4.3. Session lifecycle

| # | Issue | Where | Consequence |
|---|---|---|---|
| G9 | Sessions of completed steps are stopped neither on step `Done` (needed for back-edges) nor at run end; `Abort` only kills the current step | `next.rs` (Stop only in `stop_live` and on timeout) | every run leaves a live `claude` process per agent step; in a factory that means dozens of processes |
| G12 | No guard against two runs in the same checkout when `worktree = false` (default) | `run_start` | two runs edit the same files |
| G13 | Unverified whether Claude prompts for folder trust on a run worktree; dialog defaults to "No, exit" (§12 `pipeline.md`) | — | with `worktree = true`, an agent step stalls on the very first screen |

### 4.4. Trust and human role

| # | Issue | Where | Consequence |
|---|---|---|---|
| G10 | Daemon socket does not distinguish human from agent: a step session can run `protoagent run approve` for its own gate or `run … --trust` | `server.rs`, CLI | gate is an honor-system convention, not a control; for an unattended factory this is the main hole |
| G11 | Trust snapshot covers TOML and `steps/`. Missing: project `.protoagent/agents.d` (it can **add** a profile with arbitrary `launch`, `profiles.rs::load_all`) and `roles.json` (args like `--dangerously-skip-permissions`) | `pipeline/trust.rs` | `agent = "x"` from an untrusted repo runs an arbitrary command bypassing §7 |
| G18 | Agent inherits daemon environment, i.e., the user's login shell: `GH_TOKEN`, cloud keys from `.zshrc` | `shell_env.rs`, `spawn.rs` | agent can push and merge as the human regardless of `gh` `--allowedTools` |

### 4.5. Docs

| # | Issue |
|---|---|
| G14 | **closed** by `pipeline.md` v0.3 (2026-11-07). Was: `pipeline.md` v0.2 said "Status: plan, no code"; `Handoff` described as `try_send` with immediate reply (code uses durable ack); `Notify` described three different ways (plan: `waiting_msg`; #175: history and log only; code: `waiting` on session, not written to history); channel `crossbeam` (code uses `std::sync_channel`). Decisions from #175 and #177 were not carried into the plan. |

### 4.6. Missing from pipelines for the factory

| # | Missing | Why needed |
|---|---|---|
| G15 | Cost tracking (not a v1 goal for pipelines) | primary factory metric and per-ticket budget cap |
| G16 | Trigger: `RunStart` is manual only | factory picks up tickets on its own |
| G19 | Link between run, ticket, and PR in `run.json` | "ticket → PR → merged" metrics |

## 5. Factory architecture

### 5.1. Factory = ticket source + pipeline + accounting

```
issues (label ready) ──claim──▶ task.md ──protoagent run issue --task-file──▶ engine (daemon)
        ▲                                                                       │ steps = sessions
        │ labels: in-progress → in-review | blocked                             ▼
        └──────────────── ticket intake (B2) ◀── run.json (state, history) ──▶ metrics + cost
```

- **Source** (ticket intake, B2): picks a ticket, claims it, writes `task.md`,
  starts a run via CLI, and updates the label based on the run outcome. Contains no step logic.
- **Pipeline** (`.protoagent/pipelines/issue.toml` + `.protoagent/steps/*.sh`): everything the
  agent does and everything verified. This is the project adapter: another project means another TOML and other scripts.
- **Accounting**: `run.json` (history, reasons, attempts) + cost from Claude transcripts (B4) +
  PR status from `core::github`.

Core vs adapter (replacing table 5.1 from version 0.1):

| Core (protoagent, shared) | Adapter (per project) |
|---|---|
| engine, sessions, worktree, back-edges, timeouts, trust, needs-me | `issue.toml`: steps, models (`args`), limits |
| metrics, cost, `runs --stats` | `steps/gate.sh`: gate command (fast/full) |
| ticket claim, labels (intake, B2) | `steps/critical.sh`: critical paths |
| — | `steps/pr.sh`: commit, push, PR; `CLAUDE.md` |

### 5.2. Pipeline template

Proposal for this repository (the pipeline format is already frozen; no new fields needed except
those noted):

```toml
name = "issue"
description = "red → green → gate → review → critical paths → PR"
worktree = true
max_minutes = 120

[[step]]
id = "red"
agent = "claude"
args = ["--model", "opus", "--permission-mode", "acceptEdits"]
prompt = """Read the task in {task}. Write the failing test(s) that prove it, nothing else.
List the test names in the handoff, one per line. {feedback}"""

[[step]]
id = "red-check"                 # the named tests exist and fail on the base (needs G2)
run = ".protoagent/steps/red-check.sh"
on_fail = "red"

[[step]]
id = "green"
agent = "claude"
args = ["--model", "sonnet", "--permission-mode", "acceptEdits"]
prompt = "Make the tests from {handoff} pass. Task: {task}. Do not commit. {feedback}"

[[step]]
id = "gate"
run = ".protoagent/steps/gate.sh"  # scripts/ci.sh, or the fast gate for the touched crates
timeout = "40m"
on_fail = "green"
max_attempts = 3

[[step]]
id = "review"                    # read-only; `handoff --verdict ok|reject --finding …`
role = "reviewer"                # sees {task} and {base} only (verification.md P4)
verdict = true
requires = ["gate"]
on_fail = "green"
max_attempts = 2

[[step]]
id = "critical"                  # exit 1 when the diff touches critical paths → pause → human
run = ".protoagent/steps/critical.sh"

[[step]]
id = "pr"
run = ".protoagent/steps/pr.sh"  # idempotent: commit, push, `gh pr view || gh pr create`
requires = ["gate", "review"]
```

Design decisions baked into the template:
- **Exit code decides, not the agent's word:** `red-check`, `gate`, `critical` are run steps.
- **Red-first (F6 of version 0.1)** — two steps: the agent writes tests, a script verifies they fail on
  base. How to find the new tests: the agent lists them in handoff, the script runs them (needs G2).
- **Review (F7)** — separate read-only session with a verdict: `reject` with findings
  loops back to `green`, findings go into feedback (verification.md P3). Guards against reward hacking
  together with H1 (B8).
- **`requires` on `pr`:** edits after gate or review invalidate them (tree fingerprint,
  verification.md P1, P2), and the run loops back instead of submitting unverified code.
- **Critical paths without conditionals in TOML:** a run step without `on_fail` fails, pausing the run;
  needs-me surfaces it; human clicks Skip (= approve) or Abort. No new mechanism needed.
- **Model routing** via `--model` in step `args`: expensive on red/review, cheap on green.
  Whether it pays off is judged by metrics (B4).
- **Commit and PR are done by a script, not the agent:** commit and push are forbidden to the agent (`CLAUDE.md` and
  allowlist). `pr.sh` is idempotent because a run step may re-run after a crash (G8).

### 5.3. PR verification and merge: `pr-merge` pipeline (B10)

Decision 2026-11-07: merging is handled by a separate pipeline, not by an agent and not at the end of `issue`.
**Every** PR goes through it — from the factory, from a human, from another agent — so the "all good" rules
live in one place.

```toml
name = "pr-merge"
description = "checkout PR → gate → policy → review → critical → merge"
worktree = true
max_minutes = 90

[[step]]
id = "checkout"                  # PR head into the run worktree; base = merge-base with origin/main
run = ".protoagent/steps/pr-checkout.sh"

[[step]]
id = "gate"
run = ".protoagent/steps/gate.sh"        # ci.sh + commit status for the tree (verification.md P8)
timeout = "40m"

[[step]]
id = "policy"
run = ".protoagent/steps/policy.sh"      # project rules on the diff (verification.md P5)

[[step]]
id = "review"
role = "reviewer"
verdict = true
requires = ["gate"]

[[step]]
id = "critical"                          # exit 1 on critical paths or unverified checks → pause → human
run = ".protoagent/steps/critical.sh --unverified"

[[step]]
id = "merge"                             # gh pr merge --match-head-commit; GitHub token only here
run = ".protoagent/steps/merge.sh"
requires = ["gate", "policy", "review", "critical"]
```

- **"All good"** = gate, policy, and `ok` review verdict are fresh for this tree (`requires`),
  no critical paths touched, no check this diff needs was skipped, PR head has not changed
  (`--match-head-commit`), PR is up to date with base (checked in `merge.sh`).
- **No `on_fail`:** this pipeline does not fix PRs. Failure → run `failed`, PR comment with
  reason and review findings, label `blocked`. The author fixes it (or an `issue` run on the ticket).
- **Human:** critical paths or unverified checks → one pause in needs-me; `skip` = approve merge, recorded in history.
- **Halt switch:** `.protoagent/PAUSE` is checked before every start (verification.md P8).
- **Cost:** for PRs from `issue`, gate and review run a second time. Whether a second review pays off or can be
  skipped when the tree fingerprint matches the `issue` run will be decided from B4 data.
- The `Issue Loop` role (unconstrained agent with `--dangerously-skip-permissions`, merges bypassing
  the pipeline, verification.md §1a) is a temporary deviation; retired once `pr-merge` and `issue`
  pass B1 (B11).

### 5.4. Ticket intake (B2)

- Ticket intake picks open issues labeled `ready`, oldest first, and for each:
  1. **Claim**: `git push origin <base>:refs/heads/pa/issue-<N>` without `--force` — a second worker
     gets rejected (exit code 75, "busy"). Label `ready → in-progress` is set after claiming
     and acts as an indicator, not a lock.
  2. `task.md` = issue title, body, and link; `protoagent run issue --task-file task.md`.
  3. Polls until run finishes (`protoagent runs`, once per minute) and sets label: `done` → `in-review`;
     `failed`/`aborted` → `blocked` with a comment explaining the reason from history.
- Run branch: currently `add_worktree` creates its branch (`pa/<slug>`) **from HEAD of the current checkout**,
  not from `origin/main`: in a factory, the run would inherit whatever a human has checked out. B2 adds
  optional branch and base to `RunStart` so the run works on the claimed branch from `origin/main`.
- Batch limits: `MAX_ISSUES`, `MAX_BLOCKED` in a row (as in 0.1).

### 5.5. Accounting and metrics (B3, B4)

- `Run.ticket: String` (serde default, B3): ticket URL, set in `RunStart`. PR is taken from
  step session artifacts (extraction already captures PR URLs) or from `pr.sh` output.
- Cost (B4): Claude writes `message.usage` (tokens) to each session transcript; `core`
  already reads transcripts incrementally (`stats::claude_transcript`). Needs a per-model pricing table
  in `core` and summation across run assignments. Accuracy is up to table prices; this is an estimate, not an invoice.
- `protoagent runs --stats` (S1 of version 0.1): `metrics::aggregate` + cost + PR status
  (`core::github`): share of runs reaching PR, merged without rework, average attempts per step,
  failure reason breakdown, cost and time per opened and per merged PR.

### 5.6. Isolation (harness)

- Files: run worktree. A worktree does not protect network, host, or secrets.
- Secrets (G18) and agent/human boundary (G10): OS sandbox for agent sessions and run steps —
  Seatbelt on macOS, bubblewrap on Linux; main daemon socket, node tunnels, `~/.ssh`,
  `SSH_AUTH_SOCK`, and tokens are blocked; environment uses an allowlist. Daemon communication goes through the session's own `ctl.sock`.
  GitHub token is exposed only to trusted unsandboxed steps (`pr.sh`, `merge.sh`).
  Details: orchestration.md §6.1 (A5).
- Containers and a separate uid were rejected: they break the workflow (orchestration.md §6.1).

## 6. Success metrics

From `runs --stats`:
- share of tickets reaching PR; share of PRs merged without rework (merged PR rate);
- average back-edges per step and failure reason breakdown;
- cost and time per opened and per merged PR;
- share of pauses on `critical` and time to human decision.

Thresholds are set after the first 10 tickets (B1), not earlier. Goal of phase B: metrics show where
money and time are being lost.

## 7. Phases

Each item is a separate issue, branch, and PR, verified with `./scripts/ci.sh`. A makes pipelines
ready for unattended operation and is useful on its own; B builds the factory.

### A. Harden pipelines

| # | What | Closes | Depends on | Tests |
|---|---|---|---|---|
| A1 | Step environment (`PROTOAGENT_RUN_DIR/STEP/ATTEMPT/TASK/BRANCH/BASE/TREE`) in `spawn.rs` + `Assignment.step` + `Run.base`; `{base}` substitution; `{handoff}` resolved by engine to nearest step with existing `handoff-<id>.md` | G2, G3, G4 | **done** (Waves 1, 3) | `run_step_env_and_assignment_step`, `agent_prompt_resolves_base_and_existing_handoff` |
| A2 | Reliable handoff: on `idle && !waiting && turn_seq > 0` the engine auto-closes when `handoff-<step>.md` exists or sends at most 1 reminder per turn; CLI `handoff` waits up to 5 s and exits non-zero on error | G5, G6 | **done** (Wave 2) | `auto_handoff_on_idle_and_single_reminder_per_turn`, `handoff_waits_for_ack_and_exits_nonzero_on_failure` |
| A3 | Run sessions: `Stop` all step assignments on run `Done`/`Failed`/`Aborted` | G9 | **done** (Wave 2) | `terminal_states_stop_all_step_assignments`, `run_terminal_states_stop_all_step_sessions` |
| A4 | Trust: snapshot includes project `agents.d` profiles and `roles.json` entries referenced by the pipeline, reverified before every step | G11 | **done** (Wave 4) | `pipeline::trust::tests`, `editing_agent_profile_or_role_invalidates_trust` |
| A5 | Human and agent: per-session `ctl.sock` with role-scoped request set, OS sandbox (`bwrap` required on Linux; Seatbelt + separate `~/.protoagent/gh-token` on macOS), secret-free env allowlist (O0, O1, O2, O1b) | G10, G18 | **done** (Wave 5) | `protoagent-sys` sandbox tests, `ctl_sock_enforces_step_role_and_blocks_main_socket_handoff`, `sandboxed_step_blocks_secrets_and_main_socket_while_allowing_writes_and_ctl` |
| A6 | Pause step clock and run deadline while session is `waiting` | G7 | **done** (Wave 2) | `waiting_pauses_step_timeout_and_run_deadline` |
| A7 | `CreateStep` reuses an unrecorded step assignment after a crash | G17 | **done** (Wave 2) | `create_step_reuses_orphan_assignment_after_crash` |
| A8 | T0 follow-up: Claude Code 2.1.353 sibling worktree inherits main repo `hasTrustDialogAccepted` | G13 | **done** (Wave 4) | documented in §12 `pipeline.md` |
| A9 | `pipeline.md` updated with shipped engine behavior | G14 | **done** | — |
| A10 | Warn when a second live run starts in the same checkout without a worktree | G12 | **done** (Wave 2) | `concurrent_non_worktree_run_emits_warning` |

G8 (re-running a run step after a crash) is not closed in code: the rule "run scripts must be idempotent"
is written into `pipeline.md` (A9) and followed in the factory's `steps/*.sh`.

### B. Factory

| # | What | Depends on | Status |
|---|---|---|---|
| B1 | `issue.toml` and `steps/` (red-check, gate, critical, pr) in this repository; manual runs on 10 tickets | A1, A2, A3, A8 | pipelines & steps merged (#857, #858: `feature-wave.toml`, `issue.toml`, `gate/critical/pr.sh`); manual runs on 10 tickets in progress |
| B2 | Ticket intake on top of `protoagent run`: branch claim, outcome labels, branch in `RunStart` | B1 | **partly done**: `triggers.toml` + daemon `trigger-loop` (GitHub issues and PRs, Linear, cron), branch claim, limits, serial Refinery (`components/daemon.md`, "Triggers"); no outcome labels, no branch in `RunStart` |
| B3 | `Run.ticket` and run PR | — | **done** (`Run.ticket`, `Run.links`, `Request::RunLink`, `protoagent run link`) |
| B4 | Cost from transcripts + `runs --stats` | B3 | **done** (`activity/pricing.rs`, `Metrics` micro-USD/ticket/PR aggregates, `protoagent runs --stats`) |
| B5 | Per-run spending cap (`max_usd`, checked on engine tick; soft: current turn may exceed) | B4 | **done** (`components/pipeline.md` §4.2; live only for headless steps) |
| B6 | Stop on "no progress": back-edge feedback matches the previous one → pause instead of another attempt | B1 | **done** (`StepRun.last_feedback_hash`, `components/pipeline.md` §5) |
| B7 | Scheduled worker (`launchd`/`systemd` + `flock`) | B2, A5 | covered by the daemon's `trigger-loop` with `source = "cron"` (B2) |
| B8 | Hidden checks (H1): tests outside the worktree and outside agent visibility, executed by a run step | B1 | mechanism **done**: `holdout_dir` (`components/pipeline.md` §3.6); no pipeline of this repository uses it yet, who writes the checks is open |
| B9 | UI: factory as a run filter + metrics in the pipeline inspector | B4 | later |
| B10 | `pr-merge` pipeline and `steps/` (pr-checkout, policy, merge) (§5.3); manual runs on 10 PRs | V1–V4 (verification.md), A5 | pipeline & steps merged (#858: `pr-merge.toml`, `pr-checkout/gate/critical/merge.sh`); manual runs on 10 PRs in progress |
| B11 | Retire the `Issue Loop` role: tickets go through `issue`, merges go through `pr-merge` | B1, B10 | **done** (`Issue Loop` and `PR Merger` removed from `.protoagent/roles.json`) |
| B12 | Unverified checks: a green step reports what it did not run; shown at the approve gate, `pr-merge` pauses on them | B10 | **done** (`components/pipeline.md` §4.4, `steps/critical.sh --unverified`) |

Order: A1 → A2 → A3, in parallel A4, A5, A6, A8 and V1 → V2 → V3 (verification.md) → V4 (after A2,
A5) → B1 (first runs manually) → B10 → B11 → B3 → B4 → B2 → the rest driven by data. A5 and A8
are mandatory before B7: without them the factory cannot be left unattended. Unattended auto-merge (scheduled `pr-merge`)
also only comes after A5.

Old 0.1 items: F0 (script tests) is not needed — logic moves from shell into the test-covered engine;
F1 → adapter = TOML (§5.1); F2 → `timeout`/`max_minutes` already exist, cost is B5, progress is B6;
F3 → reasons are already in `run.json` history; F4 → B2; F5 → `steps/gate.sh`; F6, F7 → template §5.2;
F8 → B7; F9 → handled by the engine; F10 → B9; S1 → B4; H1 → B8.

## 8. Risks

| Risk | Mitigation |
|---|---|
| Gate passes without correctness (reward hacking) | red-check, verdict-based review, fingerprint `requires`, hidden checks (B8), human on critical paths, rollback metric (verification.md V8) |
| Bad PR auto-merged | `pr-merge` has no `on_fail`, `--match-head-commit`, critical paths → human, `PAUSE`; rollbacks are tracked (V8), narrow auto-merge scope if they rise |
| Agent approves its own gate or trust | A5 |
| Agent pushes/merges with someone else's token | sandbox and secret-free environment (A5), token only in `pr.sh` and `merge.sh` |
| `\r` in permissions dialog approves a command | `Input` only when `idle && !waiting`, checked right before sending (already implemented) |
| Step hangs because agent forgot handoff | A2 |
| Runaway spending on a schedule | B5, `MAX_ISSUES`, `MAX_BLOCKED`; manual runs first (B1) |
| Processes accumulate | A3 |
| Duplicate PR after crash | idempotent `pr.sh` (G8) |
| Conflicts between dependent tickets (each from `origin/main`) | do not batch tickets touching the same files; merge between them |
| Self-modification (factory edits its own pipelines and scripts) | trust is invalidated on edits to `pipelines/`, `steps/`, `agents.d` (A4); `policy.sh` rejects edits to `.protoagent/`, `.github/`, `CLAUDE.md`; humans merge such PRs |
| Premature generality | adapter is strictly TOML and scripts, no plugins or new format |

## 9. Open questions

1. ~~Should the factory be added to the `PLAN.md` §1 vision?~~ Resolved 2026-11-07: yes, PLAN v1.6 §1 and M9.
2. Container on the first external project (Cancore: custom CI, Daml, Solidity, critical zones)?
3. Which tickets are safe for auto-run: a human sets the `ready` label — is that enough, or
   do we also need a risk class on the ticket? Same question for auto-merge: anything that passed `pr-merge`, or
   only risk classes allowed by the project (verification.md §9 item 3)?
4. Model prices for B4: hardcoded table in code or in `~/.protoagent/`? (They change, though rarely.)
5. Run branch: pass the branch name to `RunStart` (B2) or rename the claimed branch afterward?

## 10. Decision log

- 2026-11-05: separate core and project adapter; factory is not tied to Rust/protoagent.
- 2026-11-05: shell prototype first, port to Rust only based on ledger data.
- 2026-11-06: the plan lives in `docs/FACTORY.md`; GitHub issues are created from it, not vice versa.
- 2026-11-07: factory is built on the pipeline engine: no separate runner (`crates/factory`),
  `factory.json`, or `factory.jsonl` format. Shell remains only for ticket intake.
- 2026-11-07: engine gaps are closed before the factory (phase A); without A5 and A8 the factory does not run
  on a schedule.
- 2026-11-07: shell prototype (`run-issue.sh`, `factory.sh`) removed; ticket intake (B2) is not
  a shell script, its form is undecided. Supersedes "shell remains for ticket intake" above.
- 2026-11-07: critical paths are a run step that pauses the run; no conditionals added to TOML.
- 2026-11-07: auto-merge is a v1 goal: the `pr-merge` pipeline checks every PR and merges if everything passes;
  out-of-band merging (the `Issue Loop` role) is being retired (B11).
- 2026-11-07: review is a verdict step; `pr` and `merge` use `requires` (verification.md).
- 2026-11-07: A5 = per-session `ctl.sock` + OS sandbox; peer pid check, container, and separate
  uid rejected (orchestration.md §6.1).
- 2026-11-07: factory is part of the protoagent vision (PLAN v1.6 §1); milestones: M8 — pipelines, M9 — factory.
- 2026-12-28: ticket intake (B2) is a daemon thread driven by a trusted `.protoagent/triggers.toml`,
  not a script or an external scheduler; it works only through `run_start`.
