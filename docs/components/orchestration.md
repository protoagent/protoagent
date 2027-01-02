# Plan: Agent Orchestration and Human Attention

Version: 0.2 (2026-12-20) · Status: O0/O1/O1b/O2 implemented (`pipeline-hardening` Wave 5); O3–O12 planned
Links: [`pipeline.md`](pipeline.md) (pipeline engine), [`../FACTORY.md`](../FACTORY.md) 0.3 (factory,
gaps G1–G19, stages A/B, `pr-merge`), [`../ui/SYSTEM.md`](../ui/SYSTEM.md) §5 (needs-me), [`verification.md`](verification.md)
(fingerprint, `requires`, verdicts — §8).
Basis: code analysis of `origin/main` 90a4ebd (2026-11-07), survey of prior art (§2).

---

## 1. Goal and Scope

Five questions this plan answers:

1. **Pipelines:** how they are created and edited — human, agent, UI.
2. **Agent and session linkage:** how context is passed, who spawns whom, where it is visible.
3. **Graph and loops:** parallel branches, merging, retry until condition, stopping.
4. **Controlling sessions:** an agent that drives other sessions and runs, and the boundaries of its permissions.
5. **Human attention:** what requires my input and when, how it doesn't get lost or overwhelm me.

Cross-cutting principle for all five: **the deterministic engine and exit codes decide; the LLM proposes**.
An agent can write a pipeline, start a run, or give an assessment — but transitions, trust, and irreversible
actions are performed by the engine according to rules, or by a human.

**Non-goals for v0.1:** DAG in the engine (§5.3 — only if data warrants it), visual pipeline
editor, nested supervisors, steps on fleet nodes, opencode in agent steps.

---

## 2. Prior Art: What Is Confirmed

Verified (3 of 3 votes; sources — vendor documentation):

| Axis | Claude Code (agent teams, workflows, SDK) | LangGraph | Temporal | What we adopt |
|---|---|---|---|---|
| Definition | JS script **written by the agent itself**, stored in `.claude/workflows/`, launched by command; script decides the next step | graph in code (`StateGraph`) | workflow in code | agent writes TOML, human trusts, engine executes (§3) |
| Context | prompt at start + tasks + mail; teammate does not receive lead's history; shared worktree, edits overwrite each other | shared typed state, per-channel reducer | — | explicit step artifacts; branch = own worktree (§4) |
| Graph/loop | tasks with dependencies, claimed via file lock; limits: 16 parallel, 1000 agents per run | fan-out via node list, `Send` for dynamic map-reduce; without a reducer, parallel writes error | per-step retry policy, completed steps do not rerun | parallel = multiple runs, explicit merge step; hard limits (§5) |
| Supervisor | lead is fixed, no nested teams; agent message tagged "not from human"; teammate permissions approved by human via lead; **teammate plans auto-approved** (we do not copy this) | — | — | flat hierarchy, origin tag, agent cannot close a human gate (§6) |
| Human | `TaskCompleted`/`TeammateIdle` hooks with exit 2 return a reason; no mid-workflow input | `interrupt()` + checkpoint; on resume the node runs **from scratch** | signal with `request_id`; mismatched id is dropped; durable wait timer with explicit `timeout` | id per attention request, gate timeout with explicit outcome, only risky actions go to human (§7) |

Unconfirmed (no data or single source): Conductor, Claude Squad, Crystal, Vibe Kanban,
Terragon, Factory, OpenHands, Devin, Copilot coding agent, Cursor background agents, Amp, CrewAI,
BMAD, Archon. Sculptor's move away from worktrees in favor of containers was refuted (1-2). The "attention
queue UX" axis is not covered by prior art at all — see §11 item 1.

Sources: code.claude.com/docs/en/{agent-teams,workflows,agent-sdk/overview};
docs.langchain.com/oss/python/langgraph/graph-api; docs.temporal.io/ai-cookbook/human-in-the-loop-python;
temporal.io/blog/temporal-langgraph-plugin-durable-execution.

---

## 3. Creating and Editing Pipelines

**Existing:** TOML `.protoagent/pipelines/<name>.toml`, `spec::parse` with per-step errors, snapshot
of the pipeline and roles in the run, trust — byte-for-byte copy of TOML and `steps/` (`pipeline/trust.rs`).
No editor exists anywhere.

**Decision:** TOML remains the single source of truth. Three editing paths, one acceptance mechanism:

| Who edits | How | Acceptance |
|---|---|---|
| human | editor, `$EDITOR` from UI | `RunStart` requires trust if the file changed (exists) |
| agent | normal file edit; "pipeline author" role template with format contract | same trust; agent cannot grant trust (O3) |
| UI | no visual editor; `parse` errors, graph view, **diff against trusted copy** on trust prompt | "Trust" button available to human only |

Needed:
- `protoagent pipelines check <file>` — `parse` + validation of `run` script paths, outputs
  `SpecError`. The agent runs it itself before handoff; this is its "gate" when authoring a pipeline.
- Diff in the trust dialog: the human approves the change, not the whole file.
- A4 (FACTORY): the trust snapshot includes `agents.d` profiles and role args. Without this, an
  agent-authored pipeline is a trust bypass (G11).

We are not building a visual editor: prior art where confirmed defines workflows in code, and an agent
writes TOML faster than a human drags arrows.

---

## 4. Linking Agents and Sessions

**Existing:** file handoff `handoff-<step>.md` + `protoagent handoff` with durable ack; substitutions
`{task}`, `{handoff}`, `{feedback}`, `{run_dir}` are paths; step-to-run link is only
`Assignment.run`; `fork_from` on `AssignmentNew`/`Ensure` (Claude conversation fork) — not used by
pipelines; session env — `PROTOAGENT_SESSION`, `PROTOAGENT_HOME`.

**ACP/RPC foundation (Wave 0A):** `protoagent_protocol::events` defines `TokenUsage`
  (`UsageScope`), `TurnErrorKind`, `PermissionScope`, and `SessionCapabilities`; `crates/core/src/acp.rs`
  adds `AcpProfileCfg::intents` (`ModelIntentMap`) and `drops_mcp_servers` for upcoming pipeline
  cost tracking, error reactions, permission policy, and cross-agent handoffs (Wave 0B+).

**AI pipeline governors & error reactions (Wave 3B):**
- **Concurrency governor:** optional `max_concurrent_agents` in pipeline TOML (`Pipeline`) and
  `<home>/config.toml` (top-level or `[pipeline]`, rejecting `0`); the stricter limit caps active
  local agent steps (`StepState::Running` and in-flight `OpenStep`, never `Done`) via a FIFO wait
  queue without throttling shell, gate, or remote steps.
- **MCP transport fail-fast:** `required_mcp_transports` (allowlist: `stdio`, `http`, `sse`) is
  validated at preflight and `run_start` (failing before creating `run_dir` when a primary or
  `fallback_agent` profile has `drops_mcp_servers` or omits a required transport), and again
  post-`initialize` inside `AcpDriver` (`mcpCapabilities`, blocking with `ProtocolFatal`).
- **Portable model/effort intents:** optional `model_intent` (`fast` | `balanced` | `deep`) and
  `effort` (`low` | `medium` | `high` | `max`) resolve via `AcpProfileCfg::intents` without
  overriding explicit `--model`/`--effort`/`-c model_reasoning_effort=` flags.
- **`TurnErrorKind` reactions (headless steps):** `RateLimit` retries up to 3 times with bounded
  backoff (`retry_after`) before pausing; `ProviderOverloaded` switches to `fallback_agent` or
  `fallback_model` (in-place `SetModel` when alive, fresh restart when stopped) or pauses;
  `ContextOverflow` triggers `session/compact` when supported, else writes `context-<step>.md`
  (`PortableHandoff`) and restarts fresh; `LoopAborted`, `BudgetExceeded`, `Auth`, and
  `ProtocolFatal` pause immediately bypassing `on_fail`; `ToolFailure` follows `on_fail`.
- **Cross-agent `PortableHandoff` & deliverables:** `context = "handoff:<step>"` (with optional
  `handoff_max_bytes`, default 16 KiB) writes `portable-handoff-<step>.md` from canonical logs
  (stripping `ThoughtDelta`) and overrides `{handoff}`. `verdict.rs` / `HandoffVerdict` accept
  optional validated `deliverables` (up to 32 entries) alongside `ok`/`reject` + findings.

**Decisions:**
1. **Context is passed via artifacts, not history.** The handoff file remains the primary channel
   (as in Claude Code agent teams: a teammate does not inherit the lead's history). Conversation fork is
   a step option, not the default: `context = "fork:<step id>"` for "continue the same train of thought"
   cases (single-author review-fix). New optional TOML field.
2. **Session lineage.** `Assignment.parent: Option<String>` (`serde(default)`, like `run`):
   who spawned it — a run, a step, a supervisor, or a human. UI renders a tree in the inspector;
   `ls --tree` in the CLI. This underpins §6 (origin-based permissions) and §7 reports.
3. **Step environment** — A1 (FACTORY): `PROTOAGENT_RUN_DIR/STEP/ATTEMPT/TASK/BRANCH`.
4. **Isolation:** parallel branches — always separate worktrees. Shared checkout for two live
   runs — warning (A10). Lesson from agent teams: a shared workspace overwrites edits.

---

## 5. Graph and Loops

**Existing:** linear state machine (`Run.cursor: usize`), loop only via `on_fail` →
`go_back` with feedback; limits `max_attempts`, `timeout`, `max_minutes`; `next` is pure and
idempotent, `run.json` has a single writer thread.

### 5.1. Loops — already exist, missing stop conditions

A "work until check passes" loop = agent step + run step with `on_fail`. No new construct is
needed. Stop conditions beyond those limits:
- **cost cap** — `max_usd` per run (B5, waits on cost tracking B4);
- **no-progress cap** — return feedback matches the previous one → pause instead of another attempt
  (B6, done: `pipeline.md` §5);
- **global fuse** — limit on live sessions per daemon (like 1000 agents per run in
  Claude Code workflows), so a supervisor (§6) cannot spawn runs endlessly.

### 5.2. Parallelism — multiple runs + merge step

Fan-out without changing the engine: a step (or supervisor) starts N `protoagent run` runs, each
in its own worktree. Fan-in — a run step `protoagent runs wait <id>...`: waits for all to finish, exits 0
if all are `Done`. Merging results — a follow-up agent step whose `{task}` receives the children's
handoffs and branches. This is LangGraph's "reducer", just explicit and modeled as a step.

Needed: `RunStart{parent_run}` and `Run.parent` (run lineage), CLI `runs wait`,
per-run child limit.

Weak spot (red-team): merging N branches is the hardest part, and this plan does not solve it. Children
start from HEAD, edit overlapping files, and the merge step hits conflicts. Until verified manually
(O8), fan-out is only for tasks touching disjoint files; waiting for children in a run step requires a
`timeout` higher than the default 30 minutes.

### 5.3. DAG in the engine — deferred

Cost (from code): `cursor` → set of active steps, rewrite `cur()` branches in `next.rs`,
`tick`, `render_prompt` for multiple predecessors, a gate holds a branch's clock, `run.json` → `"v": 2`,
UI graph no longer single-row. Do this only if after 5.2 child runs prove painful (UI, accounting,
pausing the whole group). Then: `needs = [...]` on a step, merge as an explicit step, no conditionals in TOML.

---

## 6. Controlling Sessions (Supervisor)

**Existing:** no dedicated mechanism; any session via CLI can call `new`, `run`, `runs`,
`run approve|skip|…`, `handoff`; via protocol — `Input`, `Screen`, `Stop`, `GithubMerge`.
The daemon **does not distinguish** human from agent (G10): `Hello.auth` is ignored, peer credentials
are not read. Raw `Input` does not check `idle && !waiting`, and `\r` during `waiting` approves a permission dialog.

**Model:** a supervisor is an ordinary agent session with role `supervisor`, with no special daemon code.
It drives others solely via the CLI. The hierarchy is flat: a supervisor does not spawn supervisors.

### 6.1. Client identity: per-session socket + sandbox (O1, O1b)

Decision 2026-11-07. Pid-based provenance (peer pid → walking ppid) is rejected: an agent under the same uid
bypasses it via `--node B`, `ssh B protoagent …`, `ssh localhost`, double `fork` + `setsid`,
or direct connection to `~/.protoagent/nodes/<id>.sock` — on the node the socket peer is `sshd`
(`client/tunnel.rs`, `ssh -N -L`). A separate uid or container for agents is rejected: it breaks the
workflow (worktree permissions, user's Claude login, launch privileges).

**Per-session socket (O1).** The daemon opens a dedicated socket `<session_dir>/ctl.sock` for each agent
and step session and passes its path in `PROTOAGENT_CTL`. Client identity is determined by the socket
connected to, not pid. The allowed request set on that socket is fixed by the session's role:
- step: `Handoff`, `Notify` for its own step;
- supervisor: plus `new`, `run`, `runs`, `screen`, `send`, `stop`/`abort` for its children (§6.2).

The daemon's main socket is the human channel: UI, terminal CLI, `shell` profile, remote UI over
tunnel. Fleet and `shell` work as before. When `PROTOAGENT_CTL` is set, the CLI connects to it.

**Sandbox (O1b).** O1 alone protects against mistakes by an honest agent, not a compromised one
(prompt injection): the main socket and ssh are still reachable. Therefore agent sessions run in an
OS sandbox — Seatbelt (`sandbox-exec`) on macOS, bubblewrap on Linux:
- read and `connect` denied for `~/.protoagent/` (except own `run_dir` and `ctl.sock`),
  `~/.ssh`, `SSH_AUTH_SOCK`, `~/.config/gh`, and cloud credentials;
- allowed: run worktree, `run_dir`, build caches (`~/.cargo`, `~/.npm`, etc. — list
  in profile), outbound TCP (model API, package registries);
- environment — allowlist (`PATH`, `HOME`, `LANG`, model key, `PROTOAGENT_CTL`), without
  `GH_TOKEN` or cloud env vars (G18).

One mechanism closes: fleet bypass (no keys or tunnel socket), G10 (no main socket),
G18 (no secrets). Sandboxing is a profile property: `sandbox = true` on `claude`, `opencode`,
and run steps (a gate runs agent-written tests: that is untrusted code too); `sandbox = false`
on `shell` and explicitly marked trusted steps (`pr.sh`, which needs a GitHub token).
Agent profiles in `agents.d/*.toml` declare their own extra writable state directories via
`sandbox_writable = [...]` (relative paths resolve under `$HOME`; absolute paths are used as-is)
and extra host env vars via `sandbox_env = [...]`, so any agent client (`claude`, `codex`,
`opencode`, `agy`, or custom profiles) works under `sandbox = true` without daemon code changes.

### 6.2. Origin-based permissions (O2)

| Action | Human | Step session | Supervisor |
|---|---|---|---|
| `handoff` for own step | — | yes | yes |
| `new`, `run`, `runs`, `screen` | yes | no | yes (limits §5.1) |
| `send` to another session | yes | no | only when `idle && !waiting`, text tagged "from agent <id>" |
| `run approve/reject/skip`, trust, `RunStart{trust}` | yes | no | no |
| `Stop`/`abort` own children | yes | no | yes |
| `GithubMerge`, `rm` | yes | no | no |

Origin tag on `Input` (as in agent teams: "message from another session") — both in session history
and prepended to the text, so the receiving agent does not mistake it for a human.

### 6.3. What the supervisor provides

Manages the ticket queue, fans out work into runs (§5.2), monitors `runs`, answers children's
non-permission questions (`send`), and compiles a report (§7.3). Gates and trust — no.

---

## 7. Human Attention

**Existing:** needs-me = `waiting ∪ error ∪ (ready and unviewed)`; run gate → Waiting,
pause → Error; desktop notifications on session transitions. **Defects** (in code):
- engine's `Action::Notify` does nothing: a gate has no session, waiting on an inactive
  session returns `false` — falls back to `eprintln`;
- runs arrive in the UI only inside snapshots of a **loaded** project: a gate on an unopened project
  is invisible to needs-me (`views/rail.rs:32-34`);
- no notifications for gates and pauses;
- time in `waiting` counts toward step timeout (G7).

### 7.1. Attention request as a first-class object (O4)

`NeedItem { id, origin, kind: Gate|Pause|Permission|Question|Review, run?, session?, since,
deadline?, risk }`. Each daemon holds its node's list across all projects (rather than the UI deriving it
from snapshots of loaded projects) and pushes it over `Watch`; the UI merges node lists into one queue.
Human responses carry `id`; responses for a stale id are rejected (Temporal `request_id`) —
protection against stale clicks and spoofed approvals.

### 7.2. Fewer requests, clearer ordering

- **Only risky actions go to the human:** gates are placed on critical paths (`critical.sh`, FACTORY
  §5.2), not after every step.
- **Wait timeout with explicit outcome** on a gate (`gate_timeout`, result `timeout` → pause or
  abort per step field), with the step clock paused while waiting (A6).
- **Ordering:** blocking run gate > permission prompt > agent question > error/pause > ready
  for review; ties broken by age.
- **Notifications:** gate and pause — immediately; `ready` — batched, at most once per N minutes.

### 7.3. Report instead of babysitting

`protoagent report [--since 12h]`: runs (done/failed/paused), PRs, cost (after B4), what is
waiting on me, with `id` to reply. For the UI — the same report as a "while you were away" screen.
The supervisor writes its summary there as an artifact as well.

---

## 8. Verification and Feedback

[`verification.md`](verification.md) v0.2 gives the engine verification primitives. Here is how they
integrate into orchestration and form the feedback loop that makes pipelines more reliable.

### 8.1. What we take from verification.md

| Primitive | Role in orchestration |
|---|---|
| P1 tree fingerprint, P2 `requires` | "verified" is bound to content; a step won't start on a stale check. Also works for branch merging (§5.2): merge step changes the tree → gate is stale → re-run |
| P3 verdict `ok`/`reject` + findings | structured feedback from a reviewer agent; findings go to the author via `go_back` |
| P4 review context | reviewer sees `{task}` and `{base}`, not the author's reasoning |
| P5 policy, P6 pipeline by label | rules and ticket classes belong to the project, not the engine |
| P7 ticket → PR → merge → revert | the one metric an agent cannot game |
| P8 commit status, `.protoagent/PAUSE` | signal without dead CI; emergency stop surfaces to attention (§7) |

### 8.2. Agreed 2026-11-07

1. **Client identity.** A5 = per-session `ctl.sock` + sandbox (§6.1), aligned across all three docs.
   Verdict arrives via the step's `ctl.sock`, daemon identifies the step from the socket (O1); spoofing
   from another session is blocked by the sandbox (O1b). V4 depends on A2 and A5 = O1, O1b.
2. **Merge is the v1 target.** The `pr-merge` pipeline (FACTORY §5.3) checks any PR and merges if all
   pass: `gate`, `policy`, `review` verdict, `critical` fresh by fingerprint (`requires`),
   `--match-head-commit`. `merge.sh` is a trusted unsandboxed step (needs token);
   `GithubMerge` is forbidden to the supervisor (§6.2). The `Issue Loop` role that merges directly is retired (B11).
3. **Review is a verdict step** (`verdict = true`) in `issue` and `pr-merge`; `handoff --blocked`
   remains for "cannot continue", not for evaluation.

### 8.3. Feedback loop

```
runs ──▶ run.json (prefixed reasons, verdicts, stale, skips) ──▶ runs --stats
  ▲                                                                   │
  │  human trusts diff (§3)  ◀── TOML/steps edit proposal ◀── retro step
```

- **Signals from agents:** review verdicts and findings (P3), `handoff --blocked` with reason,
  gate and policy failures with reason.
- **Signals from humans:** `skip`, gate `reject`, post-agent edits.
- **Signals from reality:** reverts and reopens (P7/V8), cost (B4).
- **Retro (O12):** `retro` role — an agent step or manual run over `runs --stats` for a period.
  Writes a proposal: an edit to TOML, `steps/*.sh`, a role prompt, or `CLAUDE.md`, with the metric
  it is expected to move. The proposal goes through `pipelines check` and human diff trust;
  the agent cannot grant trust itself (O2). After N runs, compare the metric before and after.
- **What we do not do:** retro does not propose engine changes (V1–V6) — those are made by a human
  (verification §5).

## 9. Stages

Each item is a separate issue, branch, PR, `./scripts/ci.sh`. A/B references are FACTORY §7 stages.

| # | What | Depends on | Test |
|---|---|---|---|
| O0 | Sandbox policy & verification: Linux `bwrap` required (explicit error if missing, no fallback); macOS Seatbelt allows Keychain while `gh` token lives in `~/.protoagent/gh-token` (`0600`) | **done** (Wave 5) |
| O1 | Per-session `<home>/ctl/<session>.sock`, `PROTOAGENT_CTL`, dynamic `tokio::sync::mpsc` registration (`server/ctl.rs`), CLI routes through `PROTOAGENT_CTL` | **done** (Wave 5) |
| O1b | Session sandbox (`crates/sys/src/sandbox.rs`), `sandbox: Option<bool>` on `Profile`/`Step`/`Assignment`, secret-free env allowlist | **done** (Wave 5) |
| O2 | Role-scoped permissions (`ClientRole::Human` vs `Step`): `Approve`/`Skip`/`RunStart(trust)`/`GithubMerge`/`Watch`/`Attach`/foreign `Handoff` return `ERR_DENIED` on `ctl.sock`; step `Handoff` denied on main socket | **done** (Wave 5) |
| O3 | `pipelines check`; diff in trust dialog; A4 | A4 | broken TOML → `SpecError` with step; role edit invalidates trust |
| O4 | `NeedItem` in daemon, fleet-wide, with id; engine Notify writes to it; reply by id | — | gate on unloaded project is visible; stale id rejected |
| O5 | Notifications and ordering §7.2; `gate_timeout` | O4, A6 | gate → notification; expired → outcome `timeout` |
| O6 | `Assignment.parent`, `Run.parent`, tree in inspector, `ls --tree` | — | run sessions appear underneath it |
| O7 | CLI `send` with guard and tag, `screen`, `new --prompt --role` | O2 | `send` while `waiting` → denied |
| O8 | `runs wait`, child and live-session limits | O6 | 3 child runs → wait exits after all complete |
| O9 | `supervisor` role and template; manual verification on 3 tickets | O2, O7, O8 | — |
| O10 | `report` CLI + screen | O4, B4 | — |
| O11 | `context = "fork:<step>"` | A1 | step continues the specified step's conversation |
| O12 | `retro` role: `runs --stats` over a period → pipeline edit proposal with target metric | V6, O3 | — |

Order: O0 → O1 → O2 → O1b (this is the main factory blocker: no B7 without O1b) → O4 → O5; O3 in parallel; O6 → O7 → O8 →
O9; O10 after B4. Verification: V1 → V2 → V3 do not wait on O-stages (yield `stale` without LLM); V4 (verdicts) — after O1 and O1b; O12 — after V6. DAG (§5.3) — decide after O9 based on experience.

---

## 10. Risks

| Risk | Mitigation |
|---|---|
| Agent approves gate via `--node`, `ssh`, or direct `connect` to main socket | sandbox (O1b): no sockets, keys, or `SSH_AUTH_SOCK`; before O1b run factory supervised only |
| Sandbox breaks agent work (caches, git, Claude login) | O0 before code; profile expands by allowlist rather than opening everything |
| Seatbelt (`sandbox-exec`) marked deprecated by Apple | works on current macOS; if removed — container for agents (currently rejected, §6.1) |
| Supervisor spawns runs and burns money | limits on children, live sessions, `max_usd` (B5) |
| Human drowns in notifications | only risky actions go to human; `ready` batched; report instead of babysitting |
| Agent edits its own pipeline and trust | only `Human` grants trust (O2); snapshot includes profiles and roles (O3) |
| Conversation fork carries erroneous context forward | fork is opt-in, default is fresh session with artifacts |

## 11. Open Questions

1. How did the closest local peers (Conductor, Claude Squad, Crystal, Vibe Kanban) design their
   inbox, review, and branch merging? The 2026-11-07 research yielded no confirmed data — a survey of
   2025–2026 peers and takeaways for `protoagent` were added to [`../research/code-factory.md`](../research/code-factory.md) (§1, §4).
2. Non-interactive steps via `claude -p --output-format stream-json` instead of PTY: cheaper and
   more structured, but the step stops being a live session you can attach to. Is it worth it?
   Format breakdown and alternatives: `research/structured-output.md`.
3. Is supervisor a session role (this plan) or an engine mode (deterministic code)? The plan picks
   a session; revisit after O9.
4. Where is the boundary of "risky" for gates: `critical.sh` only, or also a risk class on the ticket
   (FACTORY §9 item 3)?
5. ~~macOS Keychain vs `gh` token~~ Decided (`pipeline-hardening` Wave 5): keep the `gh` token in a
   dedicated separate file (`~/.protoagent/gh-token`, mode `0600`), exposed only to trusted
   unsandboxed steps (`sandbox = false`, e.g. `pr.sh`/`merge.sh`). Seatbelt keeps Keychain reachable
   for Claude Code login while explicitly denying `~/.protoagent/gh-token`. On Linux, `bwrap` is
   mandatory for `sandbox = true` and fails explicitly if missing (no unsandboxed fallback).
