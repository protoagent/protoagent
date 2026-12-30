# Handoff & Output Templates

Concise templates for `/product` outputs. Keep every section tight, honest, and evidence-backed.
Talk to the owner in **Russian**; write GitHub Issue drafts and repository doc updates in
**English only**.

## Calibrated 5/5 Anchor Rubric (for `health` / `benchmark`)

Use these anchors so scores stay honest and comparable across runs — never inflate toward `4/5`:

| Dimension | What a true `5/5` looks like |
|---|---|
| 1. TTFV & Onboarding | Cold install → first project → live agent session in <60s; every empty state and missing prerequisite teaches a single obvious next action; zero doc-reading required. |
| 2. Parallelism & Attention | At 10–15 concurrent sessions, operator spots every `waiting`/`error`/`ready` item in <2s via 3-tier compression; near-zero false alarms and risk-tiered permission fatigue control. |
| 3. Flow Continuity & Recovery | End-to-end worktree → diff → PR → CI → merge → cleanup loop in one window with minimal hops; ghost failures/stalls caught early; attributed errors + 1-click recovery/rollback. |
| 4. Surface Cohesion (UI/CLI/Keys) | Single consistent vocabulary (`project`, `assignment`, `role`, `run`, `node`) across UI, CLI, and docs; high keyboard coverage via `Ctrl+P` and `?`; actionable CLI errors. |
| 5. Scope Discipline (Anti-Bloat) | Every tab, button, modal, toggle, and flag pays rent; progressive disclosure hides power-user complexity from defaults; zero redundant concepts or IDE sprawl. |
| 6. Competitive Differentiation | Moat features (persistent daemon, native Rust/wgpu speed, multi-agent neutrality, SSH fleet & live move, pipelines) are unmistakable in the first 5 minutes and beat alternatives cleanly. |

## 1. Product Health Scorecard (`health` / `benchmark`)

```markdown
## Product Health Scorecard — YYYY-MM-DD

**Plain-prose thesis (3–5 sentences):** <biggest strength, biggest bottleneck hurting users today,
what should be simplified/cut, and the single highest-leverage focus.>

**Evidence inspected:** `crates/ui/tests/snapshots/....png`, `README.md`, `CHANGELOG.md`, `docs/...`,
CLI surface, `gh issue list` / `gh pr list`.  
**Not covered by snapshots:** <e.g., wgpu terminal shader, History tab, narrow windows, live macOS,
cold install>.

| Dimension | Score (1–5) | Signal | Evidence | Highest-Leverage Move |
|---|---|---|---|---|
| 1. TTFV & Onboarding | _/5 | … | … | … |
| 2. Parallelism & Attention | _/5 | … | … | … |
| 3. Flow Continuity & Recovery | _/5 | … | … | … |
| 4. Surface Cohesion (UI/CLI/Keys) | _/5 | … | … | … |
| 5. Scope Discipline (Anti-Bloat) | _/5 | … | … | … |
| 6. Competitive Differentiation | _/5 | … | … | … |

### Competitor Reality Check (with dated sources, or mark `[UNVALIDATED HYPOTHESIS]`)
- **Where we clearly win:** …
- **Table-stakes gaps hurting adoption:** …
- **Noise to ignore (not our moat):** …

### Top 3 Leverage Opportunities
1. … *(Route: `/design` | `/epic-spec` | Track A)*
2. …
3. …

### Top 3 Bloat / Complexity Risks
1. … *(Simplify/Cut: …)*
2. …
3. …

### Unvalidated Hypotheses
- `[UNVALIDATED HYPOTHESIS]` …
```

## 2. UX Audit Report (`audit [area]`)

```markdown
## UX Audit: <area> — YYYY-MM-DD

**Plain-prose thesis (3–5 sentences):** <core friction, root cause, and smallest fix.>

**Journey(s):** J_  
**Evidence inspected:** `crates/ui/tests/snapshots/....png`, `docs/...`, `protoagent ... --help`  
**Not covered by snapshots:** (e.g., wgpu terminal shader, History tab, narrow windows, macOS)

| ID | Severity | Category | Finding & Evidence | Proposed Fix | Owner |
|---|---|---|---|---|---|
| P0-1 | P0 Blocker | `[UX/product]` | … | … | `/epic-spec` / `/rust-engineer` |
| P1-1 | P1 High Friction | `[visual -> /design]` | … | … | `/design` |
| P2-1 | P2 Polish | `[UX/product]` | … | … | Track A (issue) |

**Recommendation (start here):** …
```

## 3. Feature Evaluation / Anti-Bloat Gate (`triage` / `evaluate <idea>`)

```markdown
## Idea Evaluation: <name>

**Plain-prose thesis (3–5 sentences):** <real user pain, minimal mechanism, and what can be
deleted/reused instead of added.>

- **Scope Posture:** **`Expand` (10-star wedge)** / **`Hold`** / **`Contract` (simplify)** / **`Cut`**
- **JTBD:** When ___, I want to ___, so I can ___.
- **Frequency × Pain:** (daily/weekly/rare) × (blocker/friction/nice-to-have)
- **Moat Fit:** Reinforces / Neutral / Distracts from protoagent's core strengths
- **Moving Parts Justification:** Reuses (`project`/`assignment`/`role`/`run`/`node`) or adds a new
  concept? Why is the simpler alternative insufficient?
- **Smallest Lovable MVP:** …
- **Red-Team / Skeptic Pass (3 failure modes):**
  1. …
  2. …
  3. …
- **Unvalidated Hypotheses:** `[UNVALIDATED HYPOTHESIS]` …
- **Verdict:** **`Build Now`** / **`Simplify`** / **`Defer`** / **`Reject`** — <one-line reason>
- **Next step:** (route to `/design`, `/epic-spec`, `docs/IDEAS.md`, or drop)
```

## 4. Handoff Briefs (`brief <topic>`)

### A. Handoff to `/design` (English task)
```markdown
/design <one-line problem statement>
- Journey & screen(s): <Jx>, `<snapshot>.png`
- User pain (evidence): <what fails today>
- UX goal (before → after): <measurable improvement in clarity/steps>
- Must preserve / Non-goals: <existing flows or SYSTEM.md rules>
- Red-Team check (what could go wrong): <1–3 risks>
- Acceptance criteria: <empty / normal / error / narrow-window / keyboard states>
```

### B. Handoff to `/epic-spec`
```markdown
/epic-spec <slug>
- Plain-prose thesis: <who hurts, minimal mechanism, what is reused/cut>
- Scope / Non-goals: <explicit cut line>
- Red-Team risks (3): <failure modes to design out>
- UX acceptance criteria:
  - Empty state: …
  - Happy path: …
  - Error / offline / stale-daemon recovery: …
  - Keyboard & CLI parity: …
- Affected surfaces: <UI / CLI / daemon / protocol>
```

### C. GitHub Issue Draft (English only — confirm with owner before `gh issue create`)
```markdown
**Title:** <type>(<scope>): <concise problem or outcome>

## Problem
<observable user pain with concrete evidence (snapshot, CLI output, or doc path)>

## Proposed Outcome
<what the user should be able to do — without over-specifying implementation>

## Non-goals
- <explicitly out of scope>

## Acceptance Criteria
- [ ] <observable happy-path behavior>
- [ ] <error / recovery / empty state>
- [ ] <keyboard / CLI expectation, if applicable>
```

## 5. Drift Report (`drift` — `intended-vs-implemented`)

```markdown
## Intended-vs-Implemented Drift — YYYY-MM-DD

**Plain-prose thesis (3–5 sentences):** <biggest gap between what protoagent promises and what
users hit, plus biggest shipped strength currently hidden.>

### A. Over-Promised or High-Friction Gaps
| Promise / Doc Source | What Actually Happens (Evidence) | Gap Impact | Route |
|---|---|---|---|
| `README.md` / `docs/...` | `<snapshot>.png` / CLI output | P0 / P1 / P2 | `/design` / `/epic-spec` / doc fix |

### B. Under-Surfaced Strengths (Shipped but Hidden)
| Shipped Capability (Evidence) | Why Users Miss It | Cheapest Fix |
|---|---|---|
| `CHANGELOG.md` / `<snapshot>.png` | Not in README / buried in UI / CLI mismatch | … |
```
