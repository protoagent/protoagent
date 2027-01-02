# Pipelines

Version: 0.3 (2026-11-07) · Status: engine merged (tracker #180); remaining work — §9
Related: [`../FACTORY.md`](../FACTORY.md) (§3.1 current state, §4 gaps G1–G19, §7 tasks A1–A10),
[`verification.md`](verification.md) (`requires`, `verdict`, tasks V1–V6),
[`orchestration.md`](orchestration.md) (§6.1 session `ctl.sock` and sandbox: O1, O1b, O2).

**Update (`pipeline-parallel-studio`):** contiguous parallel fan-out/fan-in groups are now supported
via `Step.parallel` (`[a-z0-9-]+`, validated contiguous by `spec::parse`), `Step.join`
(`collect` | `all_ok` | `majority`), and per-step `Step.model` (via `CliAdapter::model_args`),
with `{handoffs}` and `{findings}` fan-in placeholders, `read_only_workdir` on sandboxed parallel
steps, and synchronous pre-run validation in `core::pipeline::preflight`.

**Changes since 0.2:**
- document describes the code rather than a plan; tasks T0–T11 are summarized in a table (§9);
- `Handoff` is a durable ack after `run.json` is written, rather than `try_send` with an immediate reply (§4);
- engine wakes up once per 1 s, channel is `std::sync::mpsc::sync_channel` (§4);
- `Notify` is a log line in the daemon; needs-me reads runs from the project snapshot (§4, §8; #177);
- handoff file check on `Stop`, run-step environment, and project scanning to recover `runs.json` are not in the code: marked
  as gaps with links to A-tasks (§9);
- rule: run steps are idempotent (§3.4, G8);
- `requires` and `verdict` fields are planned (§3.1, verification.md).

---

## 1. Goal

Assemble **any pipeline** in a project from steps: agent, command or script, human decision.
The next step starts automatically, and a human intervenes where needed. Each step is a live session:
it is visible in the built-in terminal, can be attached to, and survives a daemon restart.

**Non-goals for v1:**
- parallel steps (DAG);
- conditions and expressions in TOML;
- cross-project step library;
- auto-deploy; auto-merge is not an engine feature: it is handled by the `pr-merge` pipeline (FACTORY §5.3);
- adding, removing, and reordering steps in the UI (a step's fields are editable, §8);
- cost of agents that report none (§4.2);
- opencode in an `agent` step (§11).

---

## 2. Code Map

| What | Where |
|---|---|
| Spec, parsing, `list`, `resolve_roles`, `duration_opt` | `core/src/pipeline/spec.rs` |
| `Run`, `StepRun`, `StepState`, `HistoryItem` | `core/src/pipeline/run.rs` |
| `Event`, `Action` | `core/src/pipeline/mod.rs` |
| State machine `next`, `render_prompt`, `STEP_CONTRACT`, `HANDOFF_ALLOW` | `core/src/pipeline/next.rs` |
| Trust | `core/src/pipeline/trust.rs` |
| Step cache: `CacheKey`, `StepCache` | `core/src/pipeline/cache.rs` |
| Unverified checks: report format, reading it | `core/src/pipeline/unverified.rs`, `daemon/src/pipelines/report.rs` |
| Steps on another node: sending and taking back, the node's side | `daemon/src/pipelines/transport.rs`, `daemon/src/pipelines/received.rs` |
| Retro metrics `aggregate` | `core/src/pipeline/metrics.rs` |
| Requests, engine thread, watcher | `daemon/src/pipelines.rs` |
| Step assignments (`assignment_new_step`), `sh` profile | `daemon/src/assignments.rs`, `core/src/profiles.rs` |
| Protocol, CLI | `protocol/src/lib.rs`, `cli/src/main.rs` |
| UI: graph, run screen, needs-me | `ui/src/pipeline_view.rs`, `ui/src/views/run.rs`, `ui/src/app/runs.rs`, `ui/src/views/queue.rs` |
| Tests | `core/tests/fixtures/pipeline/`, `core/tests/pipeline_metrics.rs`, `daemon/tests/pipeline.rs`, `daemon/tests/pipeline_node.rs` |

---

## 3. Model

### 3.1. A Pipeline Is a File in the Project

`<project>/.protoagent/pipelines/<name>.toml`:

```toml
name = "feature"
description = "plan → approve → code → lint/test → PR → CI"
worktree = true          # one worktree + branch pa/<slug> per run
max_minutes = 240        # the whole run; default 240
max_usd = 5.0            # reported cost of the whole run; no limit by default (§4.2)

[[step]]
id = "plan"
role = "planner"         # agent step: a role from roles.json (id or name)

[[step]]
id = "approve-plan"
gate = "Approve the plan?"          # gate step: a question to the human

[[step]]
id = "code"
agent = "claude"                    # agent step, inline: Role fields without roles.json
args = ["--model", "opus", "--permission-mode", "acceptEdits"]
prompt = "Implement the plan in {handoff}. Task: {task}"

[[step]]
id = "lint"
run = "cargo clippy --all-targets -- -D warnings"   # run step: any command
on_fail = "code"

[[step]]
id = "test"
run = ".protoagent/steps/test.sh"   # a project script is a custom step
timeout = "20m"
on_fail = "code"
max_attempts = 3                    # default 3 wherever on_fail is set

[[step]]
id = "pr"
role = "pr-writer"

[[step]]
id = "ci"
run = "gh pr checks --watch --fail-fast"
on_fail = "code"
```

Exactly one of `role` / `agent` / `run` / `gate` specifies the step kind.

| Field | Kinds | Meaning |
|---|---|---|
| `id` | all | unique within the pipeline, `[a-z0-9-]+` |
| `role` | agent | role from `roles.json` by id or name; roles snapshot is taken at run start |
| `agent`, `args`, `prompt`, `mem_max` | agent | inline role, same fields as `Role` |
| `run` | run | command for `sh -c` in the run's worktree |
| `gate` | gate | question text for the human |
| `timeout` | agent, run | `"90s"`, `"20m"`, `"2h"`, greater than 0; default agent 120m, run 30m |
| `on_fail` | agent, run, gate | id of an **earlier** step to loop back to |
| `max_attempts` | with `on_fail` | how many times execution can loop back to the `on_fail` target (target's `attempt` counter), default 3 |

- `requires = ["gate", "review"]` — **implemented** (V1, V3): the step starts only if the listed
  earlier steps are done, fresh on the current worktree tree fingerprint, and (for `verdict = true`
  steps unless human-skipped) passed review with `ok`; a forward/unknown reference is a `BadRequires`
  error;
- `verdict = true` — **implemented** (V1, V4): agent/role steps only; the step closes with
  `protoagent handoff --verdict ok|reject --finding "…"` or `--findings-file <run_dir>/findings.json`
  (strictly validated), `handoff` without a verdict fails with `no verdict`, and findings go into
  back-edge feedback;
- `cacheable = true` — agent, role and run steps, off by default: a pass is reused by later runs
  (§4.3); on a gate it is a `CacheableGate` error;
- `sandbox = true|false` — **implemented** (O1b/A5): overrides the profile's `sandbox: Option<bool>`;
- `holdout_dir = "<dir>"` — **implemented** (B8): run steps only, hidden acceptance checks (§3.6);
- `node = "<id>"` — agent, role and run steps: runs on that fleet node (§3.7). `[a-zA-Z0-9_-]+`,
  otherwise `BadNode`; on a gate it is `NodeGate`, on a step `holdout_dir` covers `NodeHoldout`;
- `max_concurrent_agents` (pipeline TOML and `<home>/config.toml`, `>= 1`) — caps simultaneous local
  agent steps (`Running` + in-flight `OpenStep`, excluding `Done`) with FIFO queueing so shell/gate
  steps are never starved; the stricter cap applies;
- `required_mcp_transports = ["stdio" | "http" | "sse"]` — agent/role steps only; validated in
  `preflight::check_mcp_transports` and `run_start` (checking primary and `fallback_agent` against
  `drops_mcp_servers` and `supported_mcp_transports`) before creating `run_dir`, and enforced
  post-`initialize` in `AcpDriver` (`mcp_blocked` + `TurnErrorKind::ProtocolFatal`);
- `model_intent` (`fast`|`balanced`|`deep`), `effort` (`low`|`medium`|`high`|`max`) — agent/role
  steps; resolved against `AcpProfileCfg::intents` via `resolve_step_intent` without overriding
  explicit flags;
- `fallback_agent`, `fallback_model` — agent/role steps; used once on `TurnErrorKind::ProviderOverloaded`
  (fresh restart with `unique_name = true` so the new assignment auto-disambiguates, or
  `SetModel`/restart for `fallback_model`); active fallback overrides persist on `StepRun`, and
  `fallback_agent` profiles are included in trust snapshots;
- `context = "handoff:<earlier-step>"`, `handoff_max_bytes` (`>= 1`, default 16 KiB) — agent/role
  steps; builds `portable-handoff-<earlier-step>.md` from canonical logs (stripping `ThoughtDelta`,
  falling back to regular-file `handoff-<earlier-step>.md`) and overrides `{handoff}`.

Headless steps also handle `Event::TurnError`: `RateLimit` (up to 3 bounded-backoff retries via
`retry_after`, then pause bypassing `on_fail`), `ProviderOverloaded` (fallback once, else pause),
`ContextOverflow` (`Action::Compact` when `can_compact && alive`, else `context-<step>.md`
`PortableHandoff` restart, else pause), `LoopAborted`/`BudgetExceeded`/`Auth`/`ProtocolFatal`
(immediate pause bypassing `on_fail`), `ToolFailure` (follows `on_fail`), and `Cancelled` (no-op).
`Verdict` / `HandoffVerdict` accept optional strictly validated `deliverables` (≤ 32 entries,
`kind` `[a-z0-9_-]+`, relative non-`..` paths, lowercase 64-hex `sha256`, `deny_unknown_fields`).

**What counts as a step failure:**
- agent: `protoagent handoff --blocked`, session exit without handoff, `timeout`;
- run: non-zero exit code, exit without code, `timeout`;
- gate: Reject;
- any step: an engine action error. `CreateStep` and `WriteFeedback` become `Event::ActionFailed` for
  their step, `OpenStep` becomes `Event::Blocked` with its assignment. `CreateWorktree` becomes
  `Event::Blocked` without one: every `Pending` step at the cursor fails.

In a `parallel` group a failure ends only its member: the queued actions of the other members still
run, and the join decides once all are done or failed. When it sends the run back, `on_fail` and
`max_attempts` come from the last member that has `on_fail`, also if that one passed. The return
(History, feedback header and "Last output", the message to the target) names the first member that
failed; the feedback text lists the reasons of all.

Failure with `on_fail` loops the run back (target attempt + 1), unless it repeats the failure of the
last return to that target: then the run pauses with `no progress: identical failure feedback` (B6,
§5). Without `on_fail`, or when
`max_attempts` is exhausted, the run **pauses** (rather than failing): the human chooses retry, skip, or
abort. Exceeding `max_minutes` (plus held time, §4) marks the run `Failed`, and the current step
is stopped.

### 3.2. Substitutions and Environment

An agent step prompt is a template. **Paths** are substituted, not file contents:

| Substitution | Value |
|---|---|
| `{task}` | `<run_dir>/task.md` |
| `{handoff}` | `<run_dir>/handoff-<step>.md` of the nearest earlier `Done` step with a session (gates are skipped) or `""`. If that is a run step, the file may not exist (G3 → A1) |
| `{feedback}` | `<run_dir>/feedback-<step>-<attempt>.md` when `attempt > 0`, otherwise `""` |
| `{run_dir}` | `<workdir>/.protoagent/runs/<run_id>` |

The **step contract** (`STEP_CONTRACT`) is appended to the prompt:
> When the step is complete, write a summary for the next step to `<run_dir>/handoff-<step>.md`
> and run `protoagent handoff`. If you cannot complete it, run
> `protoagent handoff --blocked "<reason>"`.

For agents with `AgentCaps::user_prompt` (Claude and `agy`), the step prompt is rendered and
`--add-dir <run_dir>` (`pipeline_add_dir`) is added, and for Claude also `--allowedTools 'Bash(protoagent handoff:*)'`
(`pipeline_allowed_tools`): the agent runs in the worktree while `run_dir` lives outside it; without `--add-dir`,
`acceptEdits` / `accept-edits` mode prompts for permission to write the handoff, and `agy` in pipeline roles/steps
needs `--mode auto` or `--dangerously-skip-permissions` to run `protoagent handoff`.
Both flags are variadic, so `cmd_suffix` places the prompt **before** args (for `agy`, `-i` or `-p`
in a headless step). For other agents (opencode), the prompt and contract are not rendered (§11, question 1).

**Step environment (implemented: A1, V5, V2, O1):** `PROTOAGENT_CTL`, `PROTOAGENT_RUN_DIR`,
`PROTOAGENT_STEP`, `PROTOAGENT_ATTEMPT`, `PROTOAGENT_TASK`, `PROTOAGENT_BRANCH`, `PROTOAGENT_BASE`,
`PROTOAGENT_TREE`, `PROTOAGENT_UNVERIFIED` (§4.4), and for a step with `holdout_dir` (§3.6) `PROTOAGENT_HOLDOUT_DIR`, set in `manager/spawn.rs` from `Assignment.step` and `run.json`. `{base}` also
renders in agent prompts, and `{handoff}` skips earlier `Done` steps whose `handoff-<id>.md` does
not exist on disk (`StepRun::has_handoff`, populated by the engine before `CreateStep`).

### 3.3. Run on Disk

`<project>/.protoagent/runs/<run_id>/` (in the project's `.gitignore`, written by `store.rs`). The sole
writer of `run.json` is the engine thread (§4); `RunStart` writes the initial `run.json` before the engine
knows the path.

```
run.json                 state (§5), "v": 1
task.md                  task text
handoff-<step>.md        written by an agent (a script once A1 lands)
feedback-<step>-<n>.md   written by the engine on a loop: what failed + last 200 lines
```

`~/.protoagent/runs.json` — paths to `run.json` of unfinished runs, written only by the engine; a run
is removed from it on `Done` / `Failed` / `Aborted` and on deletion. If the file is lost, unfinished
runs **do not come back** after a restart: there is no project scan (`pipelines.rs::recover`).

### 3.4. Steps as Assignments

**Every** agent and run step is a regular assignment with `run = <run_id>`:
- agent: `Role` (from the roles snapshot or inline) → `assignment()`, plus the run's `run`, `worktree`, and
  `branch`;
- run: `agent = "sh"`, `prompt = <command>`. The built-in `sh` profile (`launch = "sh -c"`,
  `resume = ""`, `detect.kind = "none"`) receives the command via `cmd_suffix`; it is not offered to humans
  for their own sessions. Output is a regular log that can be opened in the terminal. Budgets, process
  groups, and the reaper work like any other session.

Step assignment name: `"{pipeline}·{run_id[..4]}: {step}"`.

Assignments with `run`:
- are exempt from the "one live session per role" rule;
- do not create their own worktree and do not delete it on deletion;
- are not started by `resume_on_start`: the engine brings them up (§4).

**Run steps are idempotent (G8).** After a daemon crash, a run step restarts from scratch: `sh` has no
resume. A run step's command or script must tolerate re-execution: `gh pr view || gh pr create`,
repeated push is safe, deploy checks the version. Code does not enforce this; that is how the factory's
`steps/*.sh` are written (`pr.sh`, FACTORY §5.2).

### 3.5. Headless Steps

On an `agent`/`role` step for an agent with `AgentCaps::headless` (Claude and `agy`), `headless` defaults to `true`
(opt out with `headless = false`): the engine sets
`spec.headless = true` on the step assignment — the daemon spawns the process via `PtyChild::spawn_pipes` with
`AgentKind::headless_interactive_args` (for Claude: `-p --input-format stream-json --output-format
stream-json --verbose --replay-user-messages --include-partial-messages --permission-prompt-tool stdio`;
for `agy`: `--input-format stream-json --output-format stream-json`), sends the prompt on stdin, and
writes NDJSON to the session log. Budgets, reaper, and completion rules (handoff → `Done`, exit without
handoff → failure, timeout) are the same as for a regular step. `parse` rejects `headless = true` on unsupported
agents and on `run`/`gate`.

- **Consent.** Enabled by default across UI (`prefs.headless_steps = true`, can be disabled in Settings),
  CLI (`protoagent run`, opt out with `--no-headless`), and daemon triggers;
  `RunStart { headless }` consent is persisted in `Run.headless` and survives a daemon restart; without it,
  the step runs in the terminal as usual.
- **Permissions and UI.** `can_use_tool` prompts are intercepted by `HeadlessStreamScanner` and placed into
  `Session::asks` → the attention queue (`needs_me` / peek) and `feed_pane`, where the operator responds
  with buttons, and opening the step session shows the full headless feed. For autonomous steps without
  human involvement, a role can still be given `--permission-mode acceptEdits` or `dontAsk` with
  explicit `--allowedTools` (`research/context-permissions.md`).
- **Step summary.** `step_result` reads the last `result` event from the tail of the log (cost,
  turns, duration, `is_error`, count of `permission_denials`); `step_results` collects them for
  headless steps of displayed runs, and the project snapshot carries `step_results` by assignment id. The summary
  is computed on read rather than written to `run.json`: `result` arrives after `handoff`, and only the engine
  writes `run.json`. The run screen appends the summary to the step's last `handoff`/`failed` entry
  in History: `handoff · $0.0054 · 7 turns · 1 denied`.

Verified experimentally (Haiku, single-step pipeline): 15 s from start to `done`, $0.005;
failing without handoff pauses the run; a compound command with a disallowed part is rejected.

### 3.6. Hidden Checks (`holdout_dir`)

A run step with `holdout_dir` runs checks that the agents of the pipeline cannot read. The OS sandbox
enforces it, so it does not depend on the agent CLI.

- **Path:** absolute, or relative to the **project** directory, not to the run's worktree, where an
  agent could put checks of its own. No `..`, no `~` expansion. Links are resolved.
- **The step itself** gets the directory mounted read-only and its path in `PROTOAGENT_HOLDOUT_DIR`.
- **Every other sandboxed step** sees an empty directory (Linux) or gets a permission error (macOS),
  and so does a copy of a relative `holdout_dir` in the worktree.
- **Sandbox:** agent and role steps of such a pipeline and the step itself always run sandboxed,
  whatever the profile says; `sandbox = false` on them is a `HoldoutUnsandboxed` error. Other run
  steps keep their setting, so a trusted `sandbox = false` step can read the directory.
- **Fails closed:** a step does not start when a holdout is missing (it may have been moved), leads
  elsewhere than when the step was created, or contains the project, the runs directory or a home
  directory.
- `cacheable = true` on the step is a `HoldoutCacheable` error: the cache key (§4.3) does not cover
  the files.

**Who decides.** `CreateStep` computes the access (`daemon/src/holdout.rs`) from the confirmed TOML and
saves it as `~/.protoagent/holdouts/<assignment id>.json`; every start of the session, also one the
user opens after the run is over, reads it from there. The sandbox hides the daemon home. `run.json` and,
in a run without a worktree, the assignment files are writable for an agent, so they are not used for
this. A read-only mount of `run.json` would not hold: the engine replaces the file by a rename, which
detaches the mount. The record is deleted with the assignment. The mounts are in `sys::sandbox`
(`SandboxPolicy::{ro_mounts, deny_paths}`).

A step session of any pipeline does not start without a readable `run.json`.

What it does **not** protect from:
- files committed to git: an agent reads them with `git show`. Keep the directory untracked or, better,
  outside the project;
- a nested directory in the project of a run without a worktree: the agent can rename a parent, and the
  step then fails or finds other files;
- what the step prints: the last 200 lines of a failed step go into the agent's feedback file. Print
  which check failed, not its source;
- the code under test, which the step runs with read access to the checks: it can copy them to the
  worktree;
- sessions that are not steps: a fork of an agent step is a session of the user, with no sandbox of the
  run;
- `systemd-run --user` on Linux, which starts a process outside `bwrap` (`XDG_RUNTIME_DIR` is let
  through for the memory budget).

### 3.7. Steps on Another Node (`node`)

Design, security and limits: `fleet.md`, "Pipeline steps on another node". In the engine:

- `StepTransport` creates, opens and stops the session of a step: `LocalTransport` as described above,
  `FleetBundleTransport` for a step with `node`. The assignment id of the latter is `<node>:<token>`; it
  has no assignment file or session here.
- `hand_over(run, step)` makes the one-step `Run` that goes to the node. `{run_dir}` stays in its prompt
  for the node to fill in.
- `tick` sends `PollNode` jobs instead of reading the registry. Their results become the usual events:
  `Session { alive, waiting }` and `Spend` while it works, then `Tree`, `Unverified`, `Verdict` and
  `Handoff`, `Session { exit_code: 0 }` or `Blocked`. The engine then stops the assignment, which cleans up the node.
- These jobs and `CreateStep` of such a step have their own pool (`engine-node-*`, 4 threads), so a slow link
  does not hold up local steps.
- `next` never reopens such a step: a return, Retry or replay creates a new one and stops the old one.
- `preflight` skips it: profile, binary and sandbox are the node's.
- The `cacheable` key includes `node`: a pass on a Mac is not a pass on Linux.

---

## 4. Engine in the Daemon

```
conn thread: Event (RunStart→Recover, RunAction) ──┐
conn thread: Durable(Handoff, ack) ────────────────┤
conn thread: Delete(reply) ────────────────────────┤  bounded(256)
pipeline-watch: reg.wait_lifecycle_change → Wake ──────────┼────────────────────▶ engine thread
                                                   │                       │ next(run, event) (core, pure)
worker completions (Done, internal) ───────────────┼───────────────────────▶ write run.json if changed
1 s select timeout ────────────────────────────────┘                       ├─ inline: Notify, Input, WriteFeedback
                                                                           ├─ step pool (4): CreateWorktree, CreateStep, OpenStep
                                                                           └─ cleanup pool (2): Stop, Delete
```

- **A single engine thread is the sole writer of `run.json` and `runs.json`**, so no separate lock is
  needed for them. Blocking actions are offloaded to two lazy worker pools with bounded queues
  (`bounded(256)`): `engine-step-*` (4 threads: `CreateWorktree`, `CreateStep`, `OpenStep`) and
  `engine-clean-*` (2 threads: `Stop`, `Delete`). Workers do not write `run.json` — they return
  results to the engine over an internal `Done` channel, so a slow `git worktree add`, `Stop`
  (up to 5–13 s), or `RunDelete` on one run does not block ticks or `handoff` for other runs.
  Assignments are created via `assignment_new_step` / `assignment_open`, which acquire
  `assign_lock` and `spawn_lock` themselves. The external queue is created in `Manager::new`, so requests
  arriving before the thread starts wait in it.
- **Per-run serialization:** at most one step action (`in_flight`) executes at a time for a given `run.json`;
  subsequent actions in the chain (`CreateWorktree` → `CreateStep` → `OpenStep`) and a deferred `RunDelete`
  wait for it to finish, and duplicate `Recover` requests are dropped.
  If a run was aborted (`Abort`) or a step was skipped while `OpenStep` was in flight, the engine immediately sends
  `Stop` to the opened session when `Done::StepOpened` arrives.
- **Queue full** → `try_send` returns the error "pipeline engine is busy" (test
  `inv_pipeline_queue_flood`). When the queue is full, the watcher skips the wakeup: the engine will inspect
  sessions anyway.
- **Replies:** `RunStart` and `RunAction` reply immediately after enqueueing. `RunDelete` waits for
  completion up to 120 s. **`Handoff` is a durable ack:** the daemon replies once the new `run.json` is written,
  before executing actions, and waits up to 30 s. An acknowledged handoff survives `kill -9`. The `handoff`
  CLI waits 1 s for a reply and always exits 0: the agent does not see a slow reply or error
  (G6 → A2).
- **Wakeups:** a message, a registry change (`Wake` from `pipeline-watch`), or the 1 s tick. On
  each wakeup, `tick()` delivers `Event::Now` and `Event::Session` for the current `Running` step
  (`alive`, `idle`, `waiting`, `exit_code`) to every active run. Writes to disk happen only when
  something other than `now` changed.
- **Timers** are evaluated by `next` using `Run.now`: step — `since + timeout`, run —
  `created_at + max_minutes + held_secs`. Pausing and an open gate "hold" the clock (`held_since`); on
  `Resume` / `Approve` / `Reject` / `Retry` / `Skip`, the held duration is added to `held_secs` and
  shifts the current step's `since`, in a `parallel` group that of every `Running` member. Waits of
  several members at once count once in `held_secs`. Time spent while a session is `waiting` counts toward the step `timeout` (G7 → A6).
- **Two-phase step start:** `CreateStep` → `assignment_new_step` → executor writes
  `Starting { assignment }` → `OpenStep` → `assignment_open` → `Running`. Re-opening an
  assignment (loop-back, `Retry`) transitions to `Starting` inside `next` itself. `OpenStep` executes only if
  the step is still `Starting` with the same assignment. A crash between writing the assignment file and `Starting`
  leaves an orphan assignment (G17 → A7).
- **Agent step completion** happens only via `Handoff` (or `Blocked`). There is no check for
  `handoff-<step>.md` on `Stop`: an agent that forgets `protoagent handoff` holds the step until timeout
  (G5 → A2). An agent step session exiting without handoff is a failure.
- **`Input`** (loop-back feedback, "do the step again") is emitted by `next` only on `Session { alive, idle, !waiting }`;
  the executor re-checks `idle && !waiting` right before sending, otherwise returning the text to
  `pending_input`.
- **`Notify`** is only a log line in the daemon. Needs-me gets gates and pauses from
  runs in the project snapshot (§8), not from here; node-level attention tracking is planned in O4
  (`orchestration.md` §7.1, #343).
- **Recovery:** the engine thread starts **after** `resume_on_start` (`server.rs`), reads
  `runs.json`, re-opens `Running` steps (every member of a `parallel` group) whose session stopped
  from a crash (`Stopped`, code −1), and sends `Event::Recover` to each run. A new run starts with the same `Recover` right after
  `RunStart`.
- **Step sessions:** the engine stops only the current step's session on `Abort`, `Skip`, and timeout.
  Completed step sessions stay alive (needed for loop-backs) even after the run finishes (G9 → A3).

### 4.1. Replay

`RunReplay` → `Manager::run_replay` → the engine's `begin_replay` → `Event::Replay`. A `Paused`,
`Done`, `Failed`, or `Aborted` run becomes `Running` from the given step on.

- `Run::replay_start(step)` decides whether it may: the run is not `Running` and every step before is
  `Done` (a failed member of a joined `parallel` group counts). A group member moves the start to
  the group's first step.
- The engine refuses while an action of the run is in flight or its deletion is pending, and when the
  run's worktree is gone. It deletes `handoff-<step>.md` of every replayed step, since a stale file
  would close its step at the first idle turn, and takes a fresh tree fingerprint.
- `next` resets the steps to `Pending` with `attempt = 0`, keeps their assignments in
  `prev_assignment`, and gives agent steps a `pending_input`. With feedback the first step starts at
  `attempt = 1` and reads `feedback-<step>-1.md`.
- A session still at work in a replayed step is stopped first; opening its assignment waits for that
  stop.
- Both limits start anew: `held_secs` absorbs the time so far, `replay_base_usd` the cost.
- A session may report cost of the earlier pass after the replay began. `replay_stale` lists the
  agent sessions that existed at the replay; a reading of one of them raises `replay_base_usd` along
  with the total. A session leaves the list where its new work begins, right after a last reading:
  one whose process is down as it is opened (`StepJob::OpenStep` reads the meter first; without an id
  to resume the prompt goes in at once), one still alive when `next` sends its `pending_input`
  (`settle_replayed`: it is idle, so a headless one has reported all of its old turns). A terminal
  Claude session that was still alive reports its cost only at its exit, both passes in one number,
  which then counts for the replay.

### 4.2. Cost Meter and `max_usd`

The step pool reads each step session's meter (`core::pipeline::read_spend`) every 3 s while a step
works, every 30 s while the run waits, and for 30 s after the run is over, because the last turn
and the cost of an interactive Claude session are written only as it stops. `Event::Spend` adds a
reading to `StepRun.spend`, cumulative over passes and replays. A resumed Claude session, `-p`
included, goes on from the total in its transcript (checked on 2.1.357), so a reading adds its
difference from the last one. A lower reading means the process was killed before it wrote its total;
it is counted in full, so after such a kill the sum is an estimate: a restored part counts twice, and a
first turn that costs more than the last total hides that total.

Sources: a headless step's cost is the last `result` event of its log (one per turn) and nothing else,
so a turn cut off by a stop shows up only if the session is resumed. Any other step's cost, and all
tokens, come from the agent's transcript. Claude writes its cost there only when the process exits; codex, `agy`, and
opencode give tokens and no cost. Therefore `max_usd` works live only for headless steps.

When `total_usd() - replay_base_usd` exceeds `max_usd`, the run becomes `Failed` with
`run cost $X exceeded max_usd $Y` in History and its sessions stop.

### 4.3. Step Cache

A step with `cacheable = true` that passed is not run again, later in the same run or by a later run
(of any pipeline of the project), when nothing that decides its result changed. The results are in
`<project>/.protoagent/step-cache.json`: at most 512, the least recently used dropped first, read
and written only by the engine thread. A missing or damaged file is an empty cache.

- **Key** (`CacheKey`): the step's `id`, kind (with `agent`, `args`, `prompt`, `mem_max` or the
  command), `model`, `verdict`, `headless`, `sandbox` and `node`; the text of the `.protoagent/steps/`
  scripts its command names; its role from the run's snapshot; the project `agents.d` file of its
  agent; `Run.tree` and `Run.base`. The fields that only place the step in its pipeline (`on_fail`,
  `max_attempts`, `requires`, `timeout`, `parallel`, `join`) are left out, so `issue` and `pr-merge`
  can share one `gate`. No tree fingerprint or an unreadable script: no key, the step runs.
- **Not in the key:** the task text, handoffs, environment, tool versions, and profiles outside the
  project. Do not mark a step whose result depends on them, e.g. a review against `{task}` that must
  be repeated for another task.
- **Hit:** before executing `CreateStep` or `OpenStep` the engine looks the key up and feeds
  `Event::CacheHit`. `next` closes the step as `Done` on the current tree with the saved verdict and
  unverified checks (§4.4). A step reopened by a return keeps its assignment, a new one gets none. It
  logs `cached` / `from run <id>`. `requires` accepts it. It leaves no
  `handoff-<step>.md`, so later prompts get no `{handoff}` from it.
- **Record:** when the step's session closes it successfully (a `verdict` step: with `ok`; a human
  `Skip` does not count). The key is taken as the session is opened and again at the end; if they
  differ, the step or someone else changed the tree and nothing is saved. A step under way when the
  daemon restarts is not saved either.
- **Always runs:** a step the run returned to via `on_fail` (it has feedback, which the key does not
  cover), the step a replay starts from, and a step the user retries.
- The tree fingerprint leaves the cache file out. New projects ignore it in `.protoagent/.gitignore`;
  add `/step-cache.json` there in a project created earlier.

### 4.4. Unverified Checks

A green step may have passed checks that never ran: a test that skips itself, another OS. The step
lists them in `<run_dir>/unverified-<step>.txt`, one per line. The engine deletes the file before each
round, reads it right before the step closes (regular files only, at most 64 KB, 50 items, control
characters become spaces) and keeps the lines in `StepRun.unverified`; a cache hit restores them with
the pass. They never fail a step.

- The run screen shows them in the status strip, so also at a gate; `runs` prints them and
  `runs --stats` counts them per step.
- Later steps get them in `PROTOAGENT_UNVERIFIED`, one `step: check` per line, empty when there are
  none. In this repository `gate.sh` reports skipped tests, `pr.sh` lists them in the PR, and
  `critical.sh --unverified` in `pr-merge` pauses the run when one of them covers the changed code,
  in the same stop as for critical paths; Skip accepts both.

### 4.5. Late Handoffs and Rounds

- A handoff that would be dropped because its step is not running (the run went back, or a reject
  comes after the step closed) is answered with an error that names the current step. It used to be
  acked. Repeating a success of a step that is done is still acked: the first answer may have been lost.
- Each `started` history item of a step carries `spent`, the step's spend up to then. `Run::rounds`
  splits the step's cost by round from it: the step panel shows `rounds $3.10 + $0.90`, and
  `runs --stats` has `micro_usd` and `rework_micro_usd` (all rounds after the first) per step.

---

## 5. Types (`core::pipeline`)

Source of truth is the code: `spec.rs`, `run.rs`, `mod.rs`. Below is what you need to read
`run.json`.

- `Pipeline { name, description, worktree, max_minutes, max_usd, steps }`, `Step { id, kind, timeout,
  on_fail, max_attempts, cacheable, holdout_dir, node, … }`, `StepKind::{Role, Agent, Run, Gate}` (`untagged`).
- `parse(toml, roles)` — two passes: first `toml::Table` (errors name the step and field), then
  serde and defaults. `SpecError`: `Toml`, `NoSteps`, `BadId`, `DuplicateId`, `NoKind`, `ManyKinds`,
  `OnFailForward`, `UnknownRole`, `BadTimeout`.
- `Run { v: 1, id, pipeline (snapshot), roles (snapshot), workdir, worktree, branch, state, cursor,
  steps, history (≤ 500), created_at, now, held_secs, held_since, replay_base_usd,
  replay_stale }`.
- `RunState`: `running`, `paused`, `done`, `failed`, `aborted`.
- `StepRun { attempt, state, pending_input, prev_assignment, spend, last_feedback_hash, unverified }`; `StepState` (`state` tag):
  `pending`, `starting`, `running`, `gate`, `done`, `failed`.
- `HistoryItem { at, step, attempt, event, detail, spent }`; events: `started`, `handoff`, `exited`,
  `failed`, `gate`, `approved`, `rejected`, `returned`, `retry`, `skipped`, `paused`, `resumed`,
  `aborted`, `replayed`, `cached`, `done`.
- `Event`: `Handoff`, `Blocked`, `Session`, `Approve`, `Reject`, `Retry`, `Skip`, `Pause`, `Resume`,
  `Abort`, `Now`, `Recover`, `Replay`, `Spend`, `CacheHit`, `Unverified`, `ActionFailed`,
  `TurnError`. `Action`: `CreateWorktree`, `CreateStep`, `OpenStep`, `Input`, `Stop`,
  `WriteFeedback`, `Notify`, `Compact`, `SetModel`, `WritePortableHandoff`.
- `next(&Run, &Event) -> (Run, Vec<Action>)` — pure function: no IO or clock access. An event not for
  the current step is a no-op; repeating an event yields the same result as a single event.

Loop-back on `on_fail`: `WriteFeedback`, steps between the target and current step are reset to `Pending`, their
assignment is saved in `prev_assignment`, and restarting re-opens it rather than creating a new one.
If the target is an agent step, the text "Step `x` failed … Read feedback, fix it, then run `protoagent handoff`"
is placed into `pending_input`. Every later agent step that is reset and will be reopened gets a
`pending_input` too: its session still holds the result of the earlier pass, so the message says that
the files may have changed, that earlier findings must be checked anew, and how to close the step (a
verdict step: `--verdict`). `Retry` of a failed agent step sends the same kind of message, unless
undelivered feedback is still stored. Without it the session would get only the idle reminder and
could repeat its old verdict.

**No progress (B6).** The target keeps the hash of the failure that returned the run to it
(`last_feedback_hash`; whitespace is normalized). When it has been returned to before and the same
failure comes again, the run pauses instead, with the failed step left for Retry, Skip, or a replay
with feedback. The reason of a failed `run` step is only `exit code N`, the same for every failure,
so there the hash covers `Run.tree` too: the run pauses only when the retry changed no file. Without
a tree (not a git repository) a `run` step is limited by `max_attempts` alone.
Any other reason is compared by its text alone, so a gate rejected twice with the same (or no) reason
also pauses the run, even if the tree changed.

---

## 6. Protocol and CLI

Replies are JSON `core::pipeline::Run`; `protocol` does not depend on `core`, just like `ProjectSnapshot`.

| Request | Reply |
|---|---|
| `Pipelines { workdir }` | list of project pipelines with parse errors |
| `RunStart { workdir, pipeline, task, trust, headless? }` | `Run`; without trust — `ERR_UNTRUSTED` (§7); `headless` — consent for headless steps (§3.5) |
| `Runs { workdir }` | `Vec<Run>` (CLI; the UI reads runs from the project snapshot) |
| `RunAction { workdir, run, verb, reason }` | `ok`; verb: `approve`, `reject`, `retry`, `skip`, `pause`, `resume`, `abort`; `reason` for `reject` |
| `RunReplay { workdir, run, step, feedback }` | `ok`: runs again from step index `step` (§4.1); empty `feedback` — none; needs `cap::RUN_REPLAY` |
| `RunDelete { workdir, run }` | `ok`: deletes step assignments (and `prev_assignment`), worktree per `remove_worktree` rules, run directory |
| `StepStart { package }`, `StepPoll { token }`, `StepDrop { token, discard }` | a step for another node (§3.7), daemon to daemon; needs `cap::STEP_START` |
| `Handoff { name, blocked }` | `ok` after `run.json` is written (§4) |

`Assignment.run: String` (`serde(default, skip_serializing_if)`); `NewAssignment` omits the field: only the engine
creates steps.

CLI:
- `protoagent pipelines`;
- `protoagent run <pipeline> "<task>" | --task-file F [--trust]`;
- `protoagent runs`;
- `protoagent run <approve|reject|retry|skip|pause|resume|abort|rm> <run>`;
- `protoagent run replay <run> <step id> [feedback]` (§4.1);
- `protoagent handoff [--blocked "<reason>"]` — session from `PROTOAGENT_SESSION`, always exits 0,
  waits 1 s.

Any socket client, including a step session, can run `run approve` on its own gate or
`run … --trust`: the socket does not distinguish human from agent (G10 → A5 = orchestration.md §6.1).

---

## 7. Pipeline Trust

A `run` step is an arbitrary command from a repository file. Therefore:
- commands execute only on an explicit `RunStart`;
- `RunStart` compares the text of the TOML and any `.protoagent/steps/` scripts referenced in `run` against
  the copy approved by the human: `~/.protoagent/trusted/<FNV-1a of TOML path>.json`. The full text is stored,
  compared byte-for-byte;
- the directories that `holdout_dir` leads to (§3.6) are part of the record, links resolved, so a link
  that points elsewhere needs a new confirmation. Their content is not compared;
- on mismatch → `ERR_UNTRUSTED`, with commands, scripts and read-only holdout mounts listed in the error message. The UI shows them in
  a modal and sends `RunStart { trust: true }` on confirmation; the CLI uses `--trust`.

Excluded from the snapshot: project profiles in `.protoagent/agents.d` (can specify an arbitrary `launch`) and
role args from `roles.json` (G11 → A4).

---

## 8. UI

Implemented per mockup `docs/ui/mockup/pipeline.html` (#177, U1–U6):
- runs and pipelines arrive in `ProjectSnapshot`; the UI makes no separate `Runs` request;
- **Pipelines** tab: searchable sidebar with the last run's state and parse errors, graph preview,
  start with task, trust modal, Step Inspector;
- **Step Inspector**: a draft of the step's fields (`pipeline_studio::StepDraft`). Save reads the TOML
  from the node, sets the changed keys with `toml_edit` (`apply_draft`), runs `parse` on the result,
  and only then writes it. The write carries the file's modification time from the snapshot the draft
  came from (`ProjectSnapshot::pipeline_mtimes`), so a file changed since is refused with
  `ERR_CONFLICT` and left as it is; an older node sends no time and its file is not checked. `join`
  is written on every member of the group, as the engine reads the first one's;
- **run screen**: step graph (nodes are widgets, one column per step or `parallel` group; edges, group
  frames, and loop-back arcs are a canvas beneath them), step panel, `RunAction` buttons, replay (§4.1),
  spend (§4.2), and merged findings whose `path:line` opens in the Files editor;
- a run is **one row** in the sessions table;
- **needs-me from two sources**: sessions and runs (`RunState::Paused` or a current `Gate`) with
  Approve / Reject or Retry / Skip / Abort buttons;
- no animations: repaints only when the run changes.

`aggregate` metrics are not displayed in the UI. Headless step summaries (§3.5) appear in History on the run screen.

---

## 9. Status and Remaining Work

Tasks for v0.2 (tracker #180):

| T | What | Issue → PR | Status |
|---|---|---|---|
| T0 | checks against live Claude | #169 | results in §12; worktree folder trust → A8 |
| T1 | types and fixtures | #170 → #184 | merged |
| T2 | parsing and validation | #171 → #186 | merged |
| T3 | `next` state machine (+ held clock, `pending_input`, assignment reuse) | #172, #190 → #187, #199 | merged |
| T4 | step assignments, `sh` profile | #173, #191 → #188, #202 | merged |
| T5, T9 | protocol, CLI, `handoff` | #174 → #189 | merged; `ERR_NOT_IMPLEMENTED` not needed |
| T6 | engine | #175 → #204 | merged; step env → A1, orphan in `CreateStep` → A7 |
| T7 | trust | #176 → #200, #204 | merged; incomplete snapshot → A4 |
| T8 | UI | #177 (U1–U6) → #205, #207–#211 | merged; no metrics in UI |
| T10 | e2e and `kill -9` | #178 → #206 | merged (`daemon/tests/pipeline.rs`) |
| T11 | retro metrics | #179 → #201 | merged; tests are the only consumer |

Code gaps (details — FACTORY §4, tasks — FACTORY §7):

| G | What | Task |
|---|---|---|
| G2, G3, G4 | no run-step environment; `{handoff}` may point to a missing file; run step receives no feedback | **done** (A1 / V5, `pipeline-hardening` Wave 1) |
| G5, G6 | no handoff-file check; CLI stays silent on handoff failure | **done** (A2, `pipeline-hardening` Wave 2: auto-handoff + 1 reminder/turn, 5s ack + non-zero exit) |
| G9 | sessions of completed steps and finished runs are not stopped | **done** (A3, `pipeline-hardening` Wave 2: `stop_all()` on `Done`/`Failed`/`Aborted`) |
| G11 | trust does not cover `agents.d` and role args | **done** (A4, `pipeline-hardening` Wave 4: `Trusted.profiles` & `Trusted.roles`, reverified on every step) |
| G10, G18 | socket does not distinguish human from agent; agent inherits env secrets | **done** (A5 = O0/O1/O1b/O2, `pipeline-hardening` Wave 5: `ctl.sock` + `crates/sys/src/sandbox.rs`) |
| G7 | `waiting` consumes the step `timeout` | **done** (A6, `pipeline-hardening` Wave 2: `StepRun::waiting_since`) |
| G17 | orphan assignment after crash in `CreateStep` | **done** (A7, `pipeline-hardening` Wave 2: orphan reuse in `CreateStep`) |
| G13 | Claude trust dialog for the worktree directory | **done** (A8, `pipeline-hardening` Wave 4: documented in §12) |
| G12 | two runs in the same checkout without worktree | **done** (A10, `pipeline-hardening` Wave 2: `warning` log & history item) |
| G8 | re-running a run step after a crash | rule §3.4, not enforced in code |

Verification primitives `requires`, tree fingerprint (`core::pipeline::tree`), `verdict` (`core::pipeline::verdict`),
and verification metrics (`verdicts`, `stale`, `skips`, prefix-grouped `failures`) are implemented
(V1–V6, `pipeline-hardening` Waves 1, 3, 6).

**Retro.** The run screen's Retro tab starts a session that writes `retro.md` (`ui/src/app/runs.rs`).
On a local node the app names every file it should read (run documents, `run.json`, the logs and
transcripts of the run's step sessions) and allows exactly those with `Read(...)` rules, so the
session needs neither shell commands nor permission prompts. Claude runs in `--permission-mode auto`:
the user goes on working in the session after the retro is written, and `acceptEdits` would ask
about nearly every shell command. A retro can also be an agent step in the
user's pipeline. `aggregate(runs)`
reads only `run.json`, without touching the clock: `states` by state; `steps[id].attempts` /
`max_attempts`; `steps[id].secs` from `started`/`gate` to the next record for the step; `failures` —
`detail` of `failed` entries with counts (a rejected gate logs `rejected` and `failed` — counted once); `pauses` / `paused_secs`. Guard against an agent modifying
`.protoagent/` — a run step after retro:

```toml
[[step]]
id = "retro"
agent = "claude"
prompt = "Read the run metrics and suggest pipeline improvements in {handoff}. Do not edit .protoagent/."

[[step]]
id = "retro-guard"
# fails if the agent touched roles.json, pipelines/, or anything else in .protoagent/
run = "git diff --quiet -- .protoagent/ && test -z \"$(git ls-files --others --exclude-standard -- .protoagent/)\""
```

---

## 10. Risks

| Risk | Mitigation |
|---|---|
| Agent says "done" but did the wrong thing | verification run steps, exit code decides; gate; later `requires` and `verdict` (verification.md) |
| Infinite loop | `max_attempts` (default 3), pause on identical feedback (§5), step `timeout`, run `max_minutes` |
| Handoff lost (crash) | durable ack: reply after writing `run.json`; `Recover` |
| Handoff did not arrive (queue full, agent forgot to call) | **open**: CLI exits 0 silently, no file check — step hangs until timeout (G5, G6 → A2) |
| Double step start | two-phase `Starting`; `next` ignores events not for the current step; `ensure` under `spawn_lock` |
| Double side effect of run step after crash | "run steps are idempotent" rule (§3.4, G8) |
| Input lands in permissions dialog | `Input` only on `idle && !waiting`, re-checked right before sending |
| Untrusted repo with commands | approved copy of text (§7); loophole via `agents.d` and roles — A4 |
| Agent approves its own gate | **open**: socket does not distinguish clients (G10 → A5) |
| Path supplied by agent | `handoff` takes no paths; the engine knows them itself |
| Reaper steals exit code | no commands outside sessions: a run step is an assignment and a session |
| Processes accumulate | **open**: completed step sessions stay alive (G9 → A3) |

## 11. Open Questions

1. opencode in an agent step: currently non-Claude agents do not receive the prompt or step contract. Start without
   a prompt and send the first message via `Input` after startup — do this in v1?
2. Is the run output a PR opened by a pipeline step (as in the example), or a branch?

Closed: `.protoagent/runs/` stays out of git — `store.rs` writes `.protoagent/.gitignore` with `/runs/`.

## 12. T0 Results

Tested on 2026-11-06 on Claude Code 2.1.310 (macOS), `--model haiku`. Items 1–3 and 6 via
`claude -p` (where permission prompts become denials), 4–5 in an interactive PTY session, input as
in `Action::Input` (text, then separate `\r`), events captured via `Stop` / `Notification` /
`UserPromptSubmit` hooks. Every permission check had a control run.

| # | Check | Result |
|---|---|---|
| 1 | `--add-dir <run_dir>` + `acceptEdits`, writing `handoff-x.md` outside worktree | **Yes**, no prompt. Control without `--add-dir`: write denied. |
| 2 | `protoagent handoff` with `--allowedTools 'Bash(protoagent handoff:*)'` | **Yes**, no prompt. Control without allowlist: "This command requires approval". Allowlist added to agent step args (§3.2). |
| 3 | 7.8 KB prompt (`'`, `"`, `$`, `` ` ``, `\`, `;`, `&&`, newlines) via `sh -c` quoted with `shell_quote` | **Yes**: argv matches byte-for-byte (`cmp`), Claude sees markers at the start and end. |
| 4 | `Input` + `\r` in `idle` session / in `waiting` (permissions dialog) | `idle`: message goes through (`UserPromptSubmit`, then `Stop`). `waiting`: text is lost, and `\r` **selects the highlighted "1. Yes" and approves the command**. The `idle && !waiting` guard is mandatory. |
| 5 | `Stop` after interrupting with Esc | **Does not fire** (for 12 s after Esc only `UserPromptSubmit`). Session stays non-`idle` until the next turn, and `pending_input` waits. That fails safe: a human at the terminal presses Esc, and their next turn ends with `Stop`. |
| 6 | `--add-dir` before positional prompt | **Bug confirmed**: `claude -p --add-dir /r 'prompt'` → "Input must be provided…", prompt was parsed as directories. Putting the prompt before args fixes it. Fixed in `Assignment::cmd_suffix`: prompt goes before args in all sessions. |

### A8 Worktree Folder Trust (2026-12-20, Claude Code 2.1.353, Linux)

Tested with an isolated `CLAUDE_CONFIG_DIR` (`hasCompletedOnboarding: true`, `theme: "dark"`) against a
temporary git repo `<base>/repo` and sibling worktree `<base>/repo-wt/step1` (matching
`assignments::add_worktree`'s `<repo>/../<repo>-wt/<slug>` layout), without modifying `~/.claude.json`.

| # | Check | Result |
|---|---|---|
| 1 | Interactive PTY, **neither** `<repo>` nor `<wt>` trusted (control) | **Prompts:** `Trust this repository? <repo> Opened from <wt>` with default selection `No, exit` (plain non-worktree folder asks `Trust this folder? <plain>`). |
| 2 | Interactive PTY, `<repo>` has `hasTrustDialogAccepted: true`, `<wt>` absent | **No prompt** — worktree inherits trust from the main repository root (same for default mode, `--permission-mode acceptEdits`, and `--dangerously-skip-permissions`, which shows its own bypass warning instead). |
| 3 | Interactive PTY, both `<repo>` and `<wt>` have `hasTrustDialogAccepted: true` | **No prompt.** |
| 4 | Headless `claude -p --output-format stream-json --verbose`, untrusted `<wt>` | **No trust prompt** — immediately emits `{"type":"system","subtype":"init",...}` (isolated config exited `rc=1` only for missing login). |

**Takeaway for unattended runs:** no per-worktree pre-trust entry is needed. Trusting the main
repository path once in `~/.claude.json` (`projects[<repo>].hasTrustDialogAccepted = true`) covers
every fresh sibling worktree created by `add_worktree`; an untrusted repository will stall interactive
agent steps on the `No, exit` dialog.

**`agy` (2026-12-29, 1.6.5, Linux)** trusts by exact path text (`trustedWorkspaces` in its
`settings.json`), without inheritance from a parent folder or the main repository:

| # | Check | Result |
|---|---|---|
| 1 | Interactive PTY, new folder, `--dangerously-skip-permissions` | **Prompts:** `Do you trust the contents of this project?` |
| 2 | Same with `--settings '{"trustedWorkspaces":["<folder>"]}'` | **No prompt**; `settings.json` unchanged, its other settings still apply. |
| 3 | Folder opened through a symlink, only the real path listed | **Prompts.** |
| 4 | Headless `--input-format stream-json --output-format stream-json`, new folder | **No prompt** — emits `init`. |

`AgyCli::format_cmd_suffix` therefore adds that `--settings` to interactive steps in a run's worktree.
