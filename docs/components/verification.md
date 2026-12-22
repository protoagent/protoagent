# Plan: Verification in Pipelines (Tool Primitives)

Version: 0.4 (2026-12-20) · Status: V1–V6 implemented (`pipeline-hardening` Waves 1, 3, 6); V7–V9 planned
Changes vs. 0.2: client identity — session `ctl.sock` and sandbox (orchestration.md §6.1),
not peer pid (P3, P9, V4); automerge — `pr-merge` pipeline (FACTORY §5.3), §6.2 and §6.4 aligned
with it; answers to §9 items 3 and 5.
Changes vs. 0.1: added §1a (observations of current factory state) and §10 (what the factory
needs outside the engine); in §9 — questions about the merger rule and the `perf` gate.
Links: [`pipeline.md`](pipeline.md) (the engine this builds on), [`../FACTORY.md`](../FACTORY.md)
(stages A/B, G1–G19 breakdown), [`orchestration.md`](orchestration.md) (agent/human boundary,
feedback loop §8).
Basis: `main` code at `90a4ebd` — `core/src/pipeline/{spec,run,next,trust,metrics}.rs`,
`daemon/src/pipelines.rs`, `cli/src/main.rs` (`handoff`).

---

## 1. Why

**Update (`pipeline-parallel-studio`):** `verdict.rs` now accepts both plain strings and structured
`{ file, line, severity, message }` entries in `findings.json` via `RawFinding`, parses `file:line`
prefixes with `Finding::parse_plain`, and provides deterministic cross-client clustering via
`cluster_findings` (`±3` lines on the same file or matching normalized message → `consensus: true`
with `found_by` attribution).

Today "verified" means: the agent ran `ci.sh` itself and wrote about it. The engine decides based
on a run step's **exit code**, the agent's **handoff**, and human **approve** — and that is all.
What it cannot do:

1. **Know what exactly was verified.** A gate passed on one code state, then the agent (or a human
   via `retry`/`skip`) modified files, and the PR goes out with code nobody checked.
2. **Avoid trusting the agent's word.** A review verdict is a file or phrase that anyone can
   write, including the author. Session identity comes from `PROTOAGENT_SESSION`: any process with
   this value impersonates a step (G10).
3. **Block a step until conditions are met.** `merge` must not start without a fresh gate and
   review verdict; right now that is only a prompt convention.
4. **Measure quality.** `aggregate` knows attempts and duration, but does not know how many times
   review rejected work, how many checks went stale, or how many times a human overrode the
   automation.

This document is a set of **universal primitives** in the engine. Project-specific rules (what
counts as a violation, which ticket classes exist, which paths are critical) do not belong here
and live in the project's `.protoagent/steps/` (§7, example).

## 1a. Current State (Observations 2026-11-07)

Captured from the `protoagent` repository, `origin/main` at `90a4ebd`. This is not an evaluation,
but baseline input data for the plan.

- **The issue worker is not a pipeline.** The `Issue Loop` role in `.protoagent/roles.json`:
  `/loop 30 minutes /rust-engineer pick the oldest issue …`, `--dangerously-skip-permissions`,
  model opus. A free-form agent without engine steps or gates. Everything from `FACTORY.md` §4
  about A5 and G18 (the agent approves itself, inherits user tokens) applies to it right now.
- **No merger worker found.** It is not in `roles.json`, and `.protoagent/pipelines` and `steps`
  directories do not exist in the repo. The rule it uses to merge PRs is unknown.
- **No reviews.** The last 12 merged PRs (#297–#325): author and merger are the same account
  `mikeshukshin`, 0 reviews. An agent merge cannot be distinguished from a manual one.
- **GitHub CI gives no signal.** Checks are red on every PR, including merged ones, because jobs
  fail with 0 steps: the runner does not start (infrastructure, not code). Red became noise, and
  there is no independent green. "Verified" today means "the agent ran `ci.sh` itself".
- **Parallel PRs collide.** Issue #319: "Open PRs #270 #273 #280 #282 #291: rebase notes".
- **Docs diverged from practice.** `FACTORY.md` 0.2 stated "automerge is not a v1 goal", while
  the merger is already running. Removed in FACTORY 0.3: automerge is a v1 goal via the `pr-merge`
  pipeline, and merging outside the pipeline is being phased out (B11).

## 2. What We Do Not Change (and Why)

- `next` remains a pure function without IO or clocks. Everything new enters it as events, like `Event::Now`.
- The sole writer of `run.json` is the engine thread. Only it writes verdicts and fingerprints.
- Automerge remains a **project step** (`steps/merge.sh`), not an engine feature. The engine is
  only responsible for ensuring a step does not start without its conditions (`requires`).
- We do not introduce conditionals in TOML (decision 2026-11-07). "Critical paths" remain a run
  step that fails without `on_fail` and pauses the run.

## 3. Primitives

### P1. Content Fingerprint (Tree Fingerprint)

**What.** A hash of the run worktree's file tree: contents of tracked and untracked files,
excluding ignored ones. Computed via a temporary index:

```sh
GIT_INDEX_FILE=$(mktemp) git -C "$worktree" add -A && git -C "$worktree" write-tree
```

The agent's real index is untouched. The fingerprint is a **tree hash, not a commit SHA**: a commit
with identical content (created by the `pr` step) does not change the fingerprint; an edit does.

**Why.** Bind check results to what was actually checked. Without this, "the gate is green" says
nothing about the code that goes into the PR.

**How it works.**
- `Run.base` — the commit from which the worktree was created (recorded at `CreateWorktree`).
- `Run.tree` — the latest fingerprint the engine passed to the state machine (`Event::Tree`, like `Event::Now`).
- `StepRun.tree` — the fingerprint at step closure (`finish` copies `Run.tree`).
- The engine captures the fingerprint **only at closure points** (before `Handoff`, `Session` with
  `alive = false`, `Approve`) and before starting a step with `requires`. It does not capture it
  on every tick: otherwise `run.json` would be rewritten on every agent edit.

**Limit.** Does not see ignored files or state outside the worktree (cargo caches, environment,
network). A gate that depends on those is not covered by the fingerprint.

### P2. Step Preconditions (`requires`)

**What.** A step field listing IDs of **earlier** steps:

```toml
[[step]]
id = "merge"
run = ".protoagent/steps/merge.sh"
requires = ["gate", "policy", "review"]
```

**Why.** Enforce the check in the engine rather than in the agent's prompt: the step does not start
until the conditions are satisfied.

**How it works.** Before starting a step, the state machine checks each ID in `requires`:
- step is `Done` and `StepRun.tree == Run.tree`; otherwise it fails with reason
  `stale: <id> was checked on <tree7>, the tree is now <tree8>` or `missing: <id> is not done`;
- if the step has `verdict = true` — a verdict exists and is `ok` (P3).

Failure follows the usual path: `on_fail` and `max_attempts`, otherwise pause. A stale check sends
the run back to `code` and re-runs the gate and review.

**Human `Skip`** closes the step as completed, and `requires` accepts it: this is an explicit
human decision recorded in history (`skipped`). Therefore A5 (forbidding the agent from pressing
`run skip`) is a trust prerequisite for `requires`.

**Validation in `parse`:** `requires` may only reference earlier steps; new error
`SpecError::BadRequires { step, target }`.

### P3. Step Verdict (`verdict`)

**What.** An agent step with `verdict = true` must finish not with plain `protoagent handoff`, but:

```sh
protoagent handoff --verdict ok
protoagent handoff --verdict reject --finding "crates/core/src/x.rs:42 unwrap on user input" \
                                    --finding "no test for the empty file case"
```

**Why.** Review produces a structured result: `ok` or a list of findings. The engine automatically
returns work to the author without parsing prose.

**How it works.**
- Protocol: `Request::Handoff` gains an optional `verdict` (`#[serde(default)]`, an old daemon
  ignores it; the CLI must warn about an old daemon, as done for pipeline requests).
- Type in `core::pipeline::verdict`: `Verdict { ok, findings: Vec<String> }`, `parse`/validation:
  at most 50 findings of 2 KB each; an empty `reject` with no findings is rejected.
- `Event::Verdict { assignment, ok, findings }` arrives **before** `Handoff`. The verdict belongs
  to the step whose assignment matches this `assignment`: the daemon identifies the step from the
  session, not from text.
- `handoff` without a verdict on a `verdict = true` step fails with `no verdict`.
- `ok = false` fails with the findings as the reason: they go into `feedback-<step>-<n>.md`, and
  the author receives them via the same `go_back` mechanism used today.
- The verdict's fingerprint is the step's `StepRun.tree` (P1), so an `ok` verdict on an older
  version will not satisfy `requires`.

**Trust prerequisite.** Currently the CLI determines the session from `PROTOAGENT_SESSION`, and
`handoff` always exits 0 in 1 s (G6). That is unacceptable for verdicts: A5 and A2 are required
(CLI waits for ack and prints errors). A5 is the session `ctl.sock` (the verdict arrives via the
step's socket, and the daemon identifies the step from the socket rather than an env var) plus a
sandbox blocking the main socket and other steps' `ctl.sock` files (orchestration.md §6.1, O1, O1b).
Checking peer pid was rejected: an agent running under the same uid bypasses it via `ssh` and
node tunnels. Without A5 and A2, a verdict can be forged from another session or silently lost.

### P4. Review Context

**What.** The review step receives only the task and the diff, not the author's reasoning.

**How.** `{base}` substitution in prompts (the `Run.base` commit) and run-step environment
variables `PROTOAGENT_BASE`, `PROTOAGENT_TREE` (together with A1). The reviewer role in
`roles.json` references only `{task}` and `{base}` and does not use `{handoff}`; permissions are
restricted in `args`: `--allowedTools Read Grep "Bash(git diff:*)"`.

**Limit (honestly).** This is prompt-level and tool-permission isolation, not hard isolation:
`run_dir` containing `handoff-*.md` files is accessible via `--add-dir`, so the reviewer could
technically read them. Hard isolation (a separate inputs directory) is a separate task if data
shows that reviews get "contaminated" by the author's reasoning.

### P5. Diff Policy Hook

**What.** Nothing new in the engine. Policy is a regular run step reading changes from
`PROTOAGENT_BASE` (`git diff "$PROTOAGENT_BASE"`) and returning an exit code.

**Why.** Project rules (deleted tests, `unsafe` without `SAFETY`, edits to `.github/`,
`.protoagent/`) change more often than the engine. The tool only provides environment variables
(A1 + P4).

### P6. Ticket-to-Pipeline Routing

**What.** A convention, with no config field: ticket intake picks the pipeline named after the
label (`.protoagent/pipelines/<label>.toml`), otherwise `default`.

**Why.** The ticket class (`bug`, `refactor`, `perf`, `docs`) selects the set of checks, while the
classes and checks themselves are defined by the project. The engine knows nothing about classes.

**Where.** In `factory.sh` (B2): `protoagent run "$pipeline" --task-file "$task"`.

### P7. Ticket → PR → Merge → Revert Chain

**What.** `Run.ticket` and `Run.links` (PR, merge commit), populated by running
`protoagent run link <key> <value>` from a step; the daemon records it by step session, not text.

**Why.** The one metric an agent cannot game: the share of runs whose PR was reverted or ticket
reopened within N days. It requires the chain in `run.json` (B3) and a query in `github.rs`.

**Order.** Only after enough data accumulates (≥ 10 runs).

### P8. Commit Status and Emergency Stop

**What.** Project steps publish the gate result as a commit status (`gh api …/statuses/<sha>`);
a flag file `.protoagent/PAUSE` is checked by ticket intake before each ticket and `RunStart`.

**Why.** Branch protection with required statuses works without GitHub runners (CI is dead).
Stopping the factory is a single file instead of killing a session.

**Limit.** The status is written by the local machine; trust in it equals trust in the machine
running the daemon.

### P9. Identity and Secrets (A5/G18)

**What.** A separate requirement, not new functionality: GitHub tokens are available only to
trusted unsandboxed run steps (`pr.sh`, `merge.sh`); all other sessions run in a sandbox with a
secret-free environment; a step's `ctl.sock` rejects `RunAction approve/reject/skip` and
`RunStart{trust}`, and the main socket is unreachable from the sandbox (orchestration.md §6.1, §6.2).

**Why.** Without this, P2 and P3 are a formality: an agent with a token bypasses any `requires`
by approving everything itself.

## 4. Metrics (`aggregate` Extension)

From `run.json`, without clocks:
- `verdicts[step] = {ok, rejected}` — review rejection rate and number of rounds to `ok`;
- `stale` — how many times `requires` sent a run back due to a stale check;
- `skips` — how many times a human overrode a step (`skipped`), per step;
- failure reasons grouped by **prefix before `:`** (`stale`, `missing`, `verdict`, `exit code`,
  `timeout`, `no verdict`): currently `failures` is keyed by full text and grows unboundedly.

For P7 later: `reverted_rate`, `reopened_rate`.

## 5. Tasks

Each is a separate issue and PR, verified with `./scripts/ci.sh`. **Tasks V1–V6 modify the engine
itself and are submitted by a human, not the factory:** a pipeline modifying its own state machine
cannot be considered verified by its own gate (the "self-modification" risk from `FACTORY.md` §8).

| # | What | Files | Depends on | Tests |
|---|---|---|---|---|
| V1 | `requires`, `verdict` fields in `Step`; `BadRequires`, `VerdictNotAgent`; validation | **done** (Wave 3) |
| V2 | Fingerprint: `core/pipeline/tree.rs::fingerprint(worktree)`; `Run.base`, `Run.tree`, `StepRun.tree`; `Event::Tree`; `PROTOAGENT_TREE` | **done** (Waves 1, 3) |
| V3 | `requires` enforcement in `start`/`reopen`: `stale:`/`missing:`; human `Skip` counts as satisfied | **done** (Wave 3) |
| V4 | Verdict: `core/pipeline/verdict.rs`, `Event::Verdict`, `Request::Handoff{verdict}` + `cap::HANDOFF_VERDICT`, CLI `--verdict/--finding/--findings-file` over `ctl.sock`; `no verdict`; findings in feedback | **done** (Wave 6) |
| V5 | Environment and substitutions: `PROTOAGENT_RUN_DIR/STEP/ATTEMPT/TASK/BRANCH/BASE/TREE`, `{base}` | **done** (Waves 1, 3) |
| V6 | Metrics: `verdicts`, `stale`, `skips`, failure grouping by prefix | **done** (Wave 6) |
| V7 | Ticket → PR → merge chain: `Run.ticket`, `Run.links`, `run link`, display in `runs` | `core/pipeline/run.rs`, `protocol`, `cli` | V5 | run with PR link, daemon restart |
| V8 | Revert metric: query in `github.rs`, `runs --stats` | `core/github.rs`, `cli` | V7, data | — |
| V9 | UI: verdict, `stale`, and `skip` in the run graph | `ui/views/…` | V3, V4 | — |

Order: **V1 → V2 → V3** (fingerprint and preconditions, providing stale-check protection without an
LLM) → **V5** (per A1 plan) → **A2, A5** (from `FACTORY.md` plan) → **V4** (verdicts) → **V6** →
the rest based on data. V3 already delivers value without a review agent, so review does not block
the rest.

## 6. How to Use This in the Factory

### 6.1. Verification Layers for a Single Ticket

| Layer | Implemented by | Solves |
|---|---|---|
| Mechanical gate | run step `gate` (`ci.sh`), fingerprint P1 | "do build and tests pass on **this** content" |
| Diff policy | run step `policy`, P5 | project rules, factory self-modification |
| Independent review | agent step `review` with `verdict = true`, P3/P4 | "does this solve the ticket", what tests miss |
| Critical paths | run step `critical` without `on_fail`: fails → pause (decision 2026-11-07) | human in the loop on irreversible changes |
| Merge preconditions | `requires` on `merge` step, P2 | gate, policy, and review are fresh for this content |
| Post-merge | P7/V8 | true quality: reverts and reopenings |

### 6.2. Factory Pipeline (`default` Example)

Merging in the factory is handled by a separate `pr-merge` pipeline (FACTORY §5.3): the same set
of `gate`, `policy`, `review`, `critical`, and `merge` with `requires`, but for any PR and without
`on_fail`. The example below is the "ticket-to-merge in one run" variant; the "all good" rules must
match `pr-merge`.

```toml
name = "default"
worktree = true
max_minutes = 180

[[step]]
id = "code"
role = "issue-worker"        # plus {feedback} on return

[[step]]
id = "gate"
run = ".protoagent/steps/gate.sh"        # ci.sh and commit status by fingerprint
on_fail = "code"

[[step]]
id = "policy"
run = ".protoagent/steps/policy.sh"      # project rules on diff
on_fail = "code"

[[step]]
id = "review"
role = "reviewer"                         # read-only, sees {task} and {base}
verdict = true
requires = ["gate"]
on_fail = "code"
max_attempts = 2

[[step]]
id = "critical"
run = ".protoagent/steps/critical.sh"    # no on_fail: run pauses

[[step]]
id = "pr"
run = ".protoagent/steps/pr.sh"
requires = ["gate", "policy", "review"]

[[step]]
id = "merge"
run = ".protoagent/steps/merge.sh"       # gh pr merge --match-head-commit, token only here
requires = ["gate", "policy", "review", "critical", "pr"]
```

Any edit after `review` (even by a `pr`-writing agent step) invalidates the checks, and `requires`
returns the run to `code` instead of silently shipping unverified code.

Before merging, `merge.sh` compares the PR head's tree hash (`git rev-parse <head>^{tree}`) with
`$PROTOAGENT_TREE` and uses `gh pr merge --match-head-commit <sha>`: GitHub rejects the merge if
the PR head has changed.

### 6.3. Routing (P6)

Ticket intake selects `pipelines/<label>.toml`: `bug.toml` (with a red-check step), `refactor.toml`
(a "tests unchanged" step), `perf.toml` (before/after benchmark), otherwise `default.toml`. The
contents of those steps belong to the project, not the tool.

### 6.4. What Stays with the Human

The "all good" rules (`policy.sh`, `critical.sh`, the `reviewer` role) and, if needed, ticket
classes barred from automerge. Decision 2026-11-07 (FACTORY §10): automerge is enabled for
everything that passes `pr-merge`; narrowed later based on V8 data. The `critical_paths` set,
handling pauses after `critical`, and `skip`. All human overrides are recorded in history and
counted in the `skips` metric.

## 7. What Is Project-Specific vs. Tooling (Example for protoagent)

Not added to the engine; lives in the repository's `.protoagent/steps/` and `pipelines/`:
- `gate.sh`: `scripts/ci.sh`, publishing commit status;
- `policy.sh`: banning `unwrap()` outside tests and `unsafe` without `// SAFETY:` (from `CLAUDE.md`),
  deleted tests, `#[ignore]`, edits to `.github/`, `.protoagent/`, `CLAUDE.md`;
- `critical.sh`: paths `crates/daemon/`, `crates/protocol/`;
- `reviewer` role and its prompt; ticket classes and their pipelines.

## 8. Risks and Limits

| Risk | Mitigation |
|---|---|
| Review agent rubber-stamps everything | a verdict is evidence, not proof; review accuracy is measured by reverts (V8), and if accuracy is low, replace with hard checks |
| Check depends on state outside the worktree | P1 limit; the gate must be reproducible (`cargo` in a clean environment) |
| Agent forges a verdict or approves itself | A5 (`ctl.sock` + sandbox) is a hard prerequisite for V4 |
| Silently dropped verdict | A2 — CLI waits for ack and prints an error |
| Human `skip` bypasses all checks | deliberate decision: it is recorded in history and in the `skips` metric |
| Engine changes made by the factory itself | V1–V6 are submitted by a human (see §5) |
| `run.json` growth from fingerprints | a fingerprint is 40 chars per step, captured only at closure |

## 9. Open Questions

1. Do we need a separate `StepState` for "skipped by human", or is a history entry sufficient?
2. ~~Should the verdict be passed via CLI flags (as in §P3) or a validated file in `run_dir`?~~
   Decided (`pipeline-hardening` Wave 6): support **both** CLI flags (`--verdict`/`--finding`) and a
   structured JSON `--findings-file` constrained to `run_dir`, strictly validating schema
   (`deny_unknown_fields`), allowed values (`ok`|`reject`), finding count (`<= 50`), finding byte
   length (`<= 2048`), and file size (`<= 128 KiB`).
3. ~~Which ticket classes are eligible for automerge at all?~~ Decided 2026-11-07: everything that
   passes `pr-merge`; narrowed based on reverts (V8). Open: whether an exclusion list is needed from
   day one.
4. Should fingerprints also be captured for run steps that modify nothing (`gate`, `policy`) — yes,
   `requires` needs them; the cost is one `git add`/`write-tree` per step closure.
5. What rule does the current merger use to merge, and where is it defined? Not determined; the
   question is closed by phasing out the merger in favor of `pr-merge` (FACTORY B11).
6. Is `ci.sh` sufficient as the sole gate for `perf` tickets (needs before/after measurement) and
   `refactor` tickets (needs "behavior unchanged, tests unchanged")? These classes are not covered
   by red-check, and their steps are written by the project (§7).

## 10. Outside the Engine: What Else the Factory Needs

Not engine primitives, but conditions without which the verification in §3 is weaker than it looks.

| What | Why | Where it is solved |
|---|---|---|
| **Bot account or GitHub App** with minimal permissions | author, merger, and human are distinct identities in GitHub history; agent token does not equal owner token | GitHub settings, P9 |
| **Fix or disable dead CI** | red must mean something again; while CI is broken, the signal comes from the local gate and commit status (P8) | `.github/workflows`, P8 |
| **Emergency stop and daily limit** | stop the factory with `.protoagent/PAUSE` instead of killing the session; cap daily spend | P8, B5 in `FACTORY.md` |
| **Retry protection** | if a PR was reverted, the ticket must not automatically be picked up with the same solution | ticket intake (B2), revert metric P7/V8 |
| **Input quality** | a vague ticket produces a PR that passes the gate without solving the problem; acceptance criteria in the ticket are part of verification | project issue template |
| **Parallel PR conflicts** | each ticket starts from `origin/main`; `requires` catches stale content, not base-branch drift | branch freshness check before `merge` (project step) |

Principle of separation: everything depending on ticket classes, critical paths, and the project's
`CLAUDE.md` stays with the project (§7); only the §3 mechanisms belong to the engine.
