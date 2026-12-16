# Research: Code Factory and Multi-Agent Workflows in protoagent (2026-12-13)

Origin: research into how to build a "code factory" and compose workflows from multiple agents inside `protoagent`,
what market peers are doing (2025–2026), and how to apply those findings to multiply the product's leverage.

Basis: code audit of `main` (`4501e34`) across crates `core`, `daemon`, `protocol`, `sys`, `ui`;
cross-checked against [`../ARCHITECTURE.md`](../ARCHITECTURE.md), [`../ui/SYSTEM.md`](../ui/SYSTEM.md),
[`../FACTORY.md`](../FACTORY.md) v0.3, [`../components/pipeline.md`](../components/pipeline.md),
[`../components/verification.md`](../components/verification.md), [`../components/orchestration.md`](../components/orchestration.md).

Status: **research and proposals on top of `FACTORY.md` v0.3** (decisions not yet promoted to the plan —
see open questions in §7).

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

## 2. `protoagent` Audit: Hidden Strengths and Real Gaps

The audit of `main` (`4501e34`) showed that the codebase already contains strong primitives that are not yet wired into the factory:

### 2.1. What Already Exists in Code (Underutilized Assets)

- **Interactive `stream-json` runtime + rich feed UI** (`daemon/src/manager/{spawn.rs, reader.rs}`, `core/src/feed.rs`, `ui/src/views/feed.rs::feed_pane`):
  - `PtyChild::spawn_pipes`, `HeadlessStreamScanner` (`Init`, `TurnStart`, `TurnEnd`, `Ask`, `Cancel`, `Reply`), `CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING=true`.
  - Interactive permission cards (`AnswerPermission`), control requests (`interrupt`, `set_model`, `set_permission_mode`, `rewind_files`), inline diffs (`POS`/`NEG`), `Fork` by UUID.
  - **Gap:** in `core/src/pipeline/next.rs:464-467`, a step with `headless = true` does not set `NewAssignment.headless = true` — it launches through PTY with one-shot `-p` and uses neither `spawn_pipes`, nor `feed_pane`, nor `rewind_files`.
- **Native GitHub + Linear in daemon** (`core/src/github/`, `core/src/linear.rs`, `ui/src/components/pr.rs`):
  - Batched GraphQL, `pr_detail`, `mergePullRequest` with `expectedHeadOid`, failed CI log download (`ci_log`), `LINEAR_API_KEY` from `<project>/.env.proto`, ready-made widgets `pr_row`, `pr_bar`, `issue_row`, `linear_row`, `verdict`.
  - **Gap:** polling is pull-driven only (from links in existing sessions); no `list_issues` / `list_prs` by labels and no proactive intake stream.
- **Cost and token parser** (`core/src/activity/{mod.rs, agy.rs}`, `core/src/pipeline/run.rs::step_result`):
  - For Claude, `cost-state` already provides exact `totalCostUSD` and `modelUsage`; for `agy`, per-model tokens are already extracted, but `cost_usd` is hardcoded to `0.0` (no pricing table).
- **Ready-made `Halt` kill switch** (`Request::Halt`, `spawn.rs::refuse_if_halted`, `views/fleet/node.rs`).
- **Workspace `pane_grid` + File browser + `CodeEditor` (with Vim) + Markdown `Preview|Split|Source`** (`views/{terminal,files,files_editor}.rs`).
  - **Gap:** no dedicated built-in **Git/PR Diff Viewer** (main UX gap versus Conductor / Superset / Vibe Kanban).
- **SSH Fleet + `MoveSession` (`git bundle` + 2 MB deflate chunks)** (`core/src/client/moves.rs`).
- **Worktree trust re-verification before a `run` step** (`trust.rs::snapshot_in`, `daemon/src/pipelines/workers.rs::reverify_run_trust`).

### 2.2. Top Gaps Right Now

1. The `protoagent` repo itself still has no `.protoagent/pipelines/` — automation runs via ad-hoc roles `Issue Loop` and `PR Merger` in `.protoagent/roles.json` (`/loop 15m` with `--dangerously-skip-permissions`).
2. Agent heterogeneity in `core/src/agent.rs` is asymmetric: `claude` and `agy` work fully in pipelines; `codex` lacks `headless`, `pipeline_add_dir`, and session ID auto-detection (`DetectKind::None`); `opencode` has `user_prompt = false`.
3. `crates/sys` has no OS sandbox (no Seatbelt / bubblewrap), and `server.rs` has no `ctl.sock` or client role separation (`ERR_DENIED` is reserved in `protocol/src/lib.rs:1158`, but unused).
4. `core/src/pipeline/metrics.rs` metrics are written, but not displayed anywhere in UI/CLI; `needs-me` only sees gates/pauses for already-loaded projects.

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

| Priority | Block | Product Impact | Complexity |
|---|---|---|---|
| **P0** | `A1–A3` (`env`, reliable handoff, cleanup) + `V1–V3` (`tree` + `requires`) | Reliable core without hangs, leaked processes, or stale checks | Low–medium |
| **P0** | `A5` (`ctl.sock` + `sys/src/sandbox.rs`) + `A4` (full trust) | Real secret and permission isolation ("Safe Outputs") | Medium |
| **P0** | `V4` (`verdict`) + dogfood `.protoagent/pipelines/{issue,pr-merge}.toml` | Live factory on `protoagent` itself, retiring ad-hoc `/loop` | Low |
| **P1** | Wiring headless steps with `spawn_pipes` + `feed_pane` + Human Takeover | Biggest UX leap (90% of code already written!) | Medium |
| **P1** | `AgentCaps` parity (`codex`, `opencode`, `pricing.rs`) + `parallel_group` | Killer feature: cross-model pipelines and parallel review council | Medium |
| **P1** | Built-in Run/PR Diff Viewer + Proof-of-Work PR | Closes top UX gap; review a PR in 30 seconds | Medium |
| **P1** | "Init Factory" presets + UI metrics + fleet-wide `NeedItem` (`O4`) | 2-minute onboarding + controllable Mission Control | Low–medium |
| **P2** | `triggers.toml` (GitHub + Linear) + `Refinery` + `StepCache` | 24/7 autonomous factory without merge conflicts | Medium |
| **P2–P3** | Fleet steps (`node = "..."`) + Holdout tests (`B8`) + `Retro` loop | Unique moat: distributed self-tuning factory | Medium–high |

### Recommended First Vertical Slice
1. Close `A1–A3`, `V1–V3` in `core::pipeline` and `daemon::pipelines`.
2. Wire `spawn_pipes` + `feed_pane` + "Take over in terminal" for headless pipeline steps.
3. Implement `ctl.sock` + `crates/sys/src/sandbox.rs` (`A5`) and `verdict = true` (`V4`).
4. Add `.protoagent/pipelines/issue.toml` and `pr-merge.toml` to this repository and run the first 10 real tickets.
5. Using collected metrics (`runs --stats`), layer on `AgentCaps` parity + `parallel_group`, `Diff Viewer`, and `triggers.toml` + `Refinery`.

---

## 6. Non-Goals (What We Won't Build)

1. **No visual drag-and-drop graph builder** — TOML + presets + `Edit TOML` + static `pipeline_graph`.
2. **No rewriting `run.json` into an arbitrary DAG (`v: 2`)** — `parallel_group` + child runs (`Run.parent`) + serial `Refinery` are enough for now.
3. **No container runner in core** — OS sandbox in `crates/sys/src/sandbox.rs`; Docker remains a choice for a specific `steps/gate.sh`.
4. **No ACP right now** — cheaper and more reliable to extend the existing `stream-json` support to `codex` / `opencode`.

---

## 7. Open Decisions (Revisit Point)

When returning to this topic, three decisions need approval (then promote to `FACTORY.md` v0.4 and cut issues):
1. **P1 order after P0:** what comes first — wiring `spawn_pipes`/`feed_pane` + Takeover, cross-model support (`codex` + `parallel_group`), or the built-in `Diff Viewer`?
2. **`triggers.toml` format:** keep trigger rules in a separate `.protoagent/triggers.toml` file or as a `[trigger]` section directly inside `.protoagent/pipelines/<name>.toml`?
3. **Linux/macOS sandbox (`O0`):** whether to require `bwrap` (package requirement vs fallback warning) and how to handle macOS Keychain access for Claude login vs `gh` token.
