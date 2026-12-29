# Research: Code Factory and Multi-Agent Workflows in protoagent (2026-12-23)

Origin: research into how to build a "code factory" and compose workflows from multiple agents inside `protoagent`,
what market peers are doing (2025–2026), and how to apply those findings to multiply the product's leverage.

Basis: code audit of `main` (`2950c3c`, v0.8.28+; originally audited at `4501e34`) across crates `core`, `daemon`, `protocol`, `sys`, `ui`;
cross-checked against [`../ARCHITECTURE.md`](../ARCHITECTURE.md), [`../ui/SYSTEM.md`](../ui/SYSTEM.md),
[`../FACTORY.md`](../FACTORY.md) v0.4, [`../components/pipeline.md`](../components/pipeline.md),
[`../components/verification.md`](../components/verification.md), [`../components/orchestration.md`](../components/orchestration.md).

Status: **Wave 1 (`A1–A10`, `V1–V6`, `A5` sandbox/`ctl.sock`, repo pipelines) and part of Wave 2 (parallel fan-out/fan-in, `Step.model`, `Finding` clustering, `preflight.rs`, Pipeline Studio preset creator & step inspector, merged findings panel, workspace tabs for runs) are shipped through PRs #853–#874.** Remaining proposals are tracked below — see open decisions in §7.

---

## 1. Market 2025–2026: Peers and Patterns

The multi-agent development market has split into five archetypes: autonomous "dark/industrial factories",
orchestrators over issue trackers, local swarms, cloud event-driven runners, and desktop workspaces.

### 1.1. Product Comparison Table

| Product / Project | Archetype | Workflow Model | Agents / Models | Isolation | Verification & Control | What to Adopt |
|---|---|---|---|---|---|---|
| **StrongDM Software Factory / Attractor** | Dark Factory | **Graphviz DOT graph** + NLSpecs (Markdown) | Multi-LLM | Cloud sandboxes + **Digital Twin Universe (DTU)** | **Holdout scenarios** inaccessible to the agent | Hidden (holdout) checks + behavioral validation |
| **Factory.ai (Droids & Missions)** | Enterprise Code Factory | **Orchestrator → Milestones → Workers → Validators** | Multi-model routing (`--worker-model`, `--validator-model`) | Fresh isolated sessions per milestone | **Validation Contracts** + adversarial validators + JSON artifacts | Fresh context per phase + validation contract before coding |
| **OpenAI Symphony** | Issue-Tracker Control Plane | `WORKFLOW.md` in repo + state machine over Linear / GitHub | Codex / extensible harness | Isolated workspace per ticket | Proof-of-work artifacts + PR gate | Tracker as control plane + **Proof-of-Work bundle in PR** |
| **Gas Town + Beads** (Steve Yegge) | Industrial Swarm (Local OSS) | **Formulas** (TOML) → **Molecules** → **Beads** (Git/Dolt) → **Convoys** | Claude Code / CLI agents | Git worktree per worker | **Witness** (watchdog) and **Refinery** (merge & rebase queue) | **Refinery** — serial rebase + re-check PR queue |
| **Warp Oz (Warp Factories)** | Hybrid Orchestrator (Local + Cloud) | Parent/Child + async **Mailbox** + triggers | **Harness-agnostic**: Warp, Claude Code, Codex | Local terminal + cloud | Audit trail, policies, cloud sandboxes | Cross-machine orchestration (for us — over our SSH Fleet) |
| **GitHub Agentic Workflows (`gh-aw`)** | Event-Driven CI Factory | Markdown → compiled to `.lock.yml` Actions | Copilot, Claude, Codex, Gemini | Firewalled containers, read-only tokens | **Safe Outputs**: agent declares intent, trusted step writes | Split "secretless sandbox → trusted step with token" |
| **Devin Playbooks & Dynamic Workflows** | Cloud Agent + Programmable Workflows | **Playbooks** (macros) + **Dynamic Python Workflows** | Devin | Cloud VMs | **Caching/replay** of completed steps | Check caching by state fingerprint + preset library |
| **Cursor Automations / OpenAI Codex App** | IDE / Desktop Command Center | Triggers (PR, Slack, PagerDuty, cron) + worktree threads | Cursor / Codex | Cloud sandboxes / Git worktrees | Self-verification, Bugbot, UI checks | Triggers beyond issue trackers (review comments, CI, cron) |
| **Paperclip AI** | Org Control Plane | Org chart, roles, **heartbeat checklists** | Multi-agent | External adapters | Hard **budgets ($)**, approval rails | Daily/project `$` budgets and kill switches |
| **Conductor / Superset (Paradev) / Vibe Kanban** | Multi-Agent Desktop Workspace | Kanban / workspace list "1 task = 1 worktree = 1 agent" | Claude Code, Codex, OpenCode | Git worktree (Conductor Cloud — microVM) | Built-in **Diff Viewer**, PR status, manual review | Convenient built-in **Diff Viewer**; but they lack a pipeline FSM |
| **LangGraph / Temporal / n8n / Dify** | General Workflow Engines | StateGraph (code) / visual canvas (n8n, Dify) | Any LLM API | No native worktree/PTY support | `interrupt()`, `request_id`, typed reducers | `request_id` on attention requests; drag-and-drop loses to Git files for code |

### 1.2. Five Validated Market Takeaways

1. **A declarative file in Git + deterministic engine + visual inspector** beat visual drag-and-drop editors (TOML, DOT, and Markdown are reviewed in PRs and edited by agents under trust controls).
2. **Creator-Verifier Split + cross-model review**: a single model is prone to reward hacking. A mechanical gate + independent reviewers from a **different model family** (without the author's reasoning) + hidden holdout checks is far more reliable.
3. **The factory bottleneck is not code generation, but review and merge conflicts.** Solved by a serial merge queue (**Refinery**) and a **Proof-of-Work** report in the PR.
4. **Fresh sessions + Filesystem-as-State** (`task.md`, `handoff-*.md`, `contract.json`) beat one endless chat with context degradation.
5. **An autonomous factory without secret and permission isolation is untenable** (**Safe Outputs** pattern: agents run without tokens; GitHub writes happen only in a trusted step).

---

## 2. `protoagent` Audit: Shipped Foundations and Remaining Gaps

Updated against `main` (`2950c3c`, PRs #853–#874, v0.8.28+).

### 2.1. Already Shipped (including PRs #853–#874)

- **Hardened pipeline engine & verification (`A1–A10`, `V1–V6`, PR #853)**:
  - Step env (`PROTOAGENT_RUN_DIR/STEP/ATTEMPT/TASK/BRANCH/BASE/TREE`), `{base}` substitution, existing `{handoff}` resolution (`A1`).
  - Reliable handoff with `idle && !waiting` auto-close / single reminder and sync CLI ack (`A2`), terminal session cleanup (`A3`), waiting clock pause (`A6`), orphan reuse (`A7`), concurrent non-worktree warning (`A10`).
  - Full trust snapshot covering `agents.d` profiles and `roles.json` (`A4`), Claude sibling worktree trust note (`A8`).
  - Per-session `ctl.sock` with role-scoped enforcement and OS sandbox `crates/sys/src/sandbox.rs` (`bwrap` on Linux, Seatbelt + separate `~/.protoagent/gh-token` on macOS, profile-driven writable paths and env allowlist; `A5` / `O0–O2`).
  - `Step.requires`, `Step.verdict`, worktree tree fingerprint (`tree.rs`), structured verdicts (`verdict.rs`), and verification metrics (`V1–V6`).
- **Parallel fan-out/fan-in & Pipeline Studio (PRs #859, #860, #862, #863, #873, #874)**:
  - Parallel group execution, `Step.model`, `Finding` clustering, and `preflight.rs` (#859).
  - Pipeline Studio 1B preset creator and 2B step inspector with cached preflight (#862).
  - 3B merged findings panel with consensus filters and triage on the run screen (#863).
  - Project and pipeline run views opened as workspace tabs (#873), deferred CR submit for interactive PTY steps (#874).
- **Repo pipelines & step scripts (PRs #857, #858, `2950c3c`)**:
  - `.protoagent/pipelines/feature-wave.toml`, `issue.toml`, and `pr-merge.toml` with critical path gate.
  - `.protoagent/steps/{critical,gate,merge,pr-checkout,pr}.sh`.
  - Conditional prompt blocks (`{?feedback}...{/feedback}`) and sandboxed bash/shell fixes (`2950c3c`).
- **Existing platform assets still ready to leverage**:
  - Interactive `stream-json` runtime (`spawn_pipes`, `HeadlessStreamScanner`, `AnswerPermission`, `rewind_files`, `feed_pane`), native GitHub + Linear clients (`core/src/github/`, `core/src/linear.rs`), `Halt` kill switch, `pane_grid` + `CodeEditor` + Markdown viewer, SSH Fleet + `MoveSession` (`git bundle`).

### 2.2. Current Remaining Gaps

1. **Headless pipeline steps still run through PTY `-p`** rather than `spawn_pipes` + `feed_pane` + Human Takeover ("Open in terminal" / `rewind_files` clean retry).
2. **`codex` and `opencode` lack parity in `AgentCaps`**, and `agy` / `codex` lack a USD price table (`pricing.rs` — `cost_usd` is still `0.0` for `agy`).
3. **No standalone built-in Git/PR Diff Viewer tab** (`Request::GitDiff`) for reviewing changes directly inside `pane_grid` / `Gate` steps.
4. **Remaining Phase B items (`B2–B9`, `B11`)**: `Run.ticket`/PR links (`B3`), cost & `runs --stats` (`B4`), `max_usd` (`B5`), no-progress stop (`B6`), ticket intake / `triggers.toml` + `Refinery` (`B2`/`B7`), `StepCache`, hidden checks (`B8`), fleet-wide `NeedItem` inbox (`O4`), and retiring `Issue Loop` (`B11`) after the first 10 manual runs of `issue.toml` / `pr-merge.toml`.

---

## 3. Positioning: How This Strengthens the Product

The "terminal session / worktree manager for agents" niche is quickly commoditizing (Conductor, Superset/Paradev, Vibe Kanban, Codex App). Combining `protoagent`'s assets secures a stronger, largely unoccupied position:

> **Local-First Heterogeneous Code Factory & Fleet Control Plane** — a native Rust system where developers compose verifiable pipelines from **different** agent families (`claude` + `codex` + `agy` + `opencode`), run them on **their own hardware** (local + SSH Fleet), switch freely between `Headless Feed` and live `PTY`, and accept PRs with cryptographic verification (`tree fingerprint`, `requires`, cross-model `verdict`, built-in `Diff Viewer`).

Why this is a durable moat:
- vendor clients (Codex App, Claude Code) will not orchestrate competitors as first-class equals;
- cloud factories (Factory.ai, Warp Oz, Devin) require the cloud and do not run over a local SSH Fleet;
- local UI wrappers (Conductor, Superset, Vibe Kanban) lack a crash-only state machine, tree-hash verification, and a bidirectional `stream-json` control protocol.

---

## 4. Seven Product-Architectural Levers for `protoagent`

All proposals below are designed to comply with [`ARCHITECTURE.md`](../ARCHITECTURE.md) (no `tokio` in `daemon`/`core`, pure `next`, frozen `"v": 1` via `#[serde(default)]` only, `#[cfg(target_os)]` only in `crates/sys`) and [`SYSTEM.md`](../ui/SYSTEM.md) (zero HTML, no animations, hue = state only).

### 4.1. Wire Pipelines with `spawn_pipes` + `feed_pane` + Human Takeover
- Move `headless = true` steps to `NewAssignment.headless = true` (`spawn_pipes`) instead of PTY + `-p`:
  - instant detection of `TurnEnd` / `Result` / `cost_usd` / `denials` from `HeadlessStreamScanner`;
  - `on_fail` loop-back via structured `headless_user_message` on stdin instead of brittle `\r` in PTY;
  - auto-closing a step when `handoff-<step>.md` exists on `TurnEnd` (closes G5/A2 for headless steps).
- Embed `feed_pane` in `views/run.rs` (live feed with tool diffs instead of an 8-line tail) plus a **"Take over in terminal"** button: graceful stop of the pipe process → opening the same session (`agent_session_id`) in a normal PTY via `--resume` in a `pane_grid` tab.
- For Claude (`control_requests = true` + file checkpointing) — a "Retry clean" option that reverts files (`rewind_files`).

### 4.2. Heterogeneity (`AgentCaps` parity) + `parallel_group` + `StepCache`
- **Agent parity (`core/src/agent.rs`)**:
  - `codex`: support `codex exec --json` (`headless = true`), session ID auto-detection from the stream's `init` event, parser in `HeadlessStreamScanner` and `step_result`.
  - `opencode`: support `user_prompt = true` and `opencode run --format json` (`headless = true`).
  - `core/src/activity/pricing.rs`: per-model pricing table (`~/.protoagent/pricing.toml` override) → unified USD accounting for Claude + Agy + Codex and a `max_usd` cap per run.
- **Pragmatic parallelism without breaking `"v": 1` (`parallel_group`)**:
  - New optional field `#[serde(default)] parallel_group: Option<String>` on `Step` (`spec.rs`).
  - Consecutive steps sharing a group (e.g., `review-codex` and `review-agy` with `verdict = true` and `requires = ["gate"]`) form a read-only phase on a frozen `Run.tree` (zero file conflicts).
  - `Run.cursor: usize` is preserved; `next.rs` operates on `active_group() -> Range<usize>`, and `Engine` changes `in_flight` from `HashMap<PathBuf, Flight>` to `HashMap<(PathBuf, usize), Flight>`. Findings from all failed/rejected steps in the group are concatenated into a single `feedback`.
  - In UI (`pipeline_view.rs` + `components/pipeline.rs`): steps in the same group render as a vertical stack in one `136×76` graph column with fork/join arcs in `Wires`.
- **Check cache (`StepCache`)**:
  - If `(step_spec_hash, tree_fingerprint, base_sha)` already received `Done` (and `verdict = ok`) in a trusted run, a step with `cacheable = true` can reuse the result (`cached from run <id>`). Eliminates paying twice for gate/review across `issue` and `pr-merge` (`FACTORY.md` §5.3 question).

### 4.3. Security Boundary: `crates/sys/src/sandbox.rs` + `ctl.sock` (`Safe Outputs`)
- `crates/sys/src/sandbox.rs` (all OS-specific code inside `sys`):
  - `SandboxPolicy` → `bwrap` on Linux, `sandbox-exec` (Seatbelt) on macOS: read-only `/`, rw only on `worktree`, `run_dir`, and build caches, hidden `~/.ssh`, `~/.config/gh`, `~/.protoagent` (except its own `ctl.sock` and `run_dir`), secret-free environment allowlist.
  - `sandbox: Option<bool>` field on profile and step: `true` by default for `agent` and `run`, explicitly `sandbox = false` for trusted `pr.sh`/`merge.sh` (highlighted in the trust modal).
- `ctl.sock` per session (`daemon/src/server.rs`):
  - `serve(..., role: ClientRole::{Human, Step { .. }, Supervisor { .. }})`.
  - `Step` is only allowed `Handoff` (with `verdict`/`blocked`), `RunLink`, and `Notify` for its own step; `Approve`/`Skip`/`Trust`/`GithubMerge` → `ERR_DENIED`.
- Full trust snapshot (`A4`): include roles and `agents.d` profiles in `trust.rs::Trusted`, plus show diff against the trusted copy in the UI modal.

### 4.4. Built-in Run/PR Diff Viewer + Proof-of-Work PR
- `Request::GitDiff { workdir, base, head }` in daemon (works over SSH Fleet too).
- `Diff` tab in `pane_grid` (and on `Gate` steps in `views/run.rs`): split layout like `views/files_editor.rs` (file tree with `+N −N` + unified diff based on `feed::diff_lines` and `POS`/`NEG` tokens), reviewer verdict panel, and `Approve` / `Request Changes` (looping back via `on_fail`) / `Merge` buttons.
- Proof-of-Work generator (`protoagent run report <id> --markdown`): table of steps and models, verdicts, tree fingerprint, `$` cost, duration, screenshot links (`ui-shots.sh`) — inserted into the PR body by the `pr.sh` step.

### 4.5. Event-Driven Intake (`triggers.toml`) + "Refinery" (Serial Merge Queue)
- Extend `core/src/github/` and `core/src/linear.rs` with queue queries (`list_issues`, `list_prs`, `pr_review_comments`).
- Declarative `.protoagent/triggers.toml` (under `trust.rs` trust) + `trigger-loop` thread (`std::thread`) in daemon:
  - triggers: `github.issues`, `linear.issues`, `github.prs`, `github.pr_changes_requested`, `cron`;
  - global limits: `max_concurrent_runs`, `daily_max_usd`, `max_consecutive_failures` (circuit breaker); respects `Halt` and `.protoagent/PAUSE`;
  - `serial = true` mode (**Refinery**) for `pr-merge`: processes PRs strictly one by one — `rebase origin/main` → `gate` → `policy` → `review` (or `StepCache`) → `--match-head-commit` merge, eliminating parallel PR conflicts.

### 4.6. Distributed Pipelines Over SSH Fleet (`node = "..."`)
- Optional field `#[serde(default)] node: Option<String>` on a step (`spec.rs`).
- Executor (`workers.rs`) ships worktree state to the target node via `git bundle` over the existing SSH tunnel `~/.protoagent/nodes/<node>.sock` (reusing `moves.rs` mechanics), executes the step (`cargo test` on Linux server, `ui-shots` on Mac), and returns the result.

### 4.7. "First 5 Minutes" (Init Factory) + Fleet Attention Inbox + Metrics
- **"Init Factory" wizard** (`protoagent pipelines init` + button in empty `Pipelines` tab): auto-detect stack (`Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod`) and installed CLI agents → generate ready presets (`Solo Safe PR`, `Cross-Model Review`, `Autonomous Issue Factory`) + `steps/gate.sh` in one click.
- **Global attention queue (`NeedItem` with `request_id`, `orchestration.md` `O4`)** in daemon across the entire fleet + "While I was away" report (`protoagent report --since 12h`).
- **Factory metrics bar** in `Pipelines` inspector (from `metrics::aggregate` + `pricing` + `P7/V8`): `Merged rate`, `Avg cost / PR`, `Today spend / cap`, `Top failure`, launch `Retro`.

---

## 5. Priority Matrix and Rollout Plan

| Priority | Block | Status | Product Impact / Notes |
|---|---|---|---|
| **P0** | `A1–A3`, `A4`, `A6–A10` (`env`, handoff, cleanup, trust, waiting clock, orphan reuse, warnings) + `V1–V3` (`tree` + `requires`) | **Done (#853)** | Reliable core without hangs, leaked processes, or stale checks |
| **P0** | `A5` (`ctl.sock` + `crates/sys/src/sandbox.rs`) | **Done (#853)** | Real secret and permission isolation ("Safe Outputs") |
| **P0** | `V4`, `V6` (`verdict`, verification metrics) + repo pipelines (`feature-wave.toml`, `issue.toml`, `pr-merge.toml`) | **Done (#853, #857, #858)** | First 10 manual runs & retiring `Issue Loop` (`B11`) still in progress |
| **P1** | Parallel fan-out/fan-in, `Step.model`, `Finding` clustering, `preflight.rs` + Pipeline Studio (1B/2B/3B) + run workspace tabs | **Done (#859, #862, #863, #873)** | Presets, step inspector, merged findings, parallel review execution |
| **P1** | Wiring headless steps with `spawn_pipes` + `feed_pane` + Human Takeover | **Next** | Biggest remaining UX leap (90% of runtime/UI already exists) |
| **P1** | `AgentCaps` parity (`codex`, `opencode`) + `pricing.rs` (`agy`/`codex` USD) + `B3–B5` (`Run.ticket`, `runs --stats`, `max_usd`) | **Next** | Full cross-model pipelines + unified cost tracking and spending caps |
| **P1** | Built-in Run/PR Diff Viewer (`Request::GitDiff`) + Proof-of-Work PR report | **Next** | Closes top UX gap; review a PR in 30 seconds |
| **P1** | UI metrics bar (`B9`) + fleet-wide `NeedItem` inbox (`O4`) | **Next** | Controllable Mission Control across all projects and nodes |
| **P2** | `triggers.toml` (GitHub + Linear) + `Refinery` (serial merge queue) + `StepCache` | Planned | 24/7 autonomous factory without merge conflicts |
| **P2–P3** | Fleet steps (`node = "..."`) + Holdout tests (`B8`) + `Retro` loop | Planned | Unique moat: distributed self-tuning factory |

### Updated Next Vertical Slice (Remaining P1 → P2)
1. Complete the first 10 manual runs on `issue.toml` / `pr-merge.toml` (`B1`, `B10`) and retire `Issue Loop` (`B11`).
2. Add `Run.ticket` / PR links (`B3`), `pricing.rs` + `runs --stats` (`B4`), and `max_usd` (`B5`).
3. Pick the first high-leverage UX/capability upgrade from Remaining P1: `spawn_pipes`/`feed_pane` + Takeover, `codex`/`opencode` parity, or built-in `Diff Viewer`.
4. Layer on `triggers.toml` + `Refinery` + `StepCache` (`P2`) based on real run metrics.

---

## 6. Non-Goals (What We Won't Build)

1. **No visual drag-and-drop graph builder** — TOML + presets + `Edit TOML` + static `pipeline_graph`.
2. **No rewriting `run.json` into an arbitrary DAG (`v: 2`)** — `parallel_group` + child runs (`Run.parent`) + serial `Refinery` are enough for now.
3. **No container runner in core** — OS sandbox in `crates/sys/src/sandbox.rs`; Docker remains a choice for a specific `steps/gate.sh`.
4. ~~No ACP right now~~ — **Superseded (`2026-12-29`)** by [`acp-integration-plan.md`](acp-integration-plan.md) (`AcpDriver` #928 + `CodexAppServerDriver` #927) after empirical 13-agent testing showed native ACP / app-server delivers structured approvals, live diffs, steering, and clean turn boundaries superior to PTY `-p` / `stream-json`.

---

## 7. Open Decisions (Revisit Point)

Sandbox/OS isolation (`O0`, `ctl.sock`, `crates/sys/src/sandbox.rs`) shipped in PR #853. Three remaining decisions need approval as we move into the rest of P1/P2:
1. **First remaining P1 pick:** what comes first — wiring `spawn_pipes`/`feed_pane` + Human Takeover, `codex`/`opencode` parity + `pricing.rs`, or the built-in `Diff Viewer` (`Request::GitDiff`)?
2. **`triggers.toml` format:** keep trigger rules in a separate `.protoagent/triggers.toml` file or as a `[trigger]` section directly inside `.protoagent/pipelines/<name>.toml`?
3. **`StepCache` timing:** add fingerprint-based check caching before or alongside `triggers.toml` + `Refinery`?
