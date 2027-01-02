# Feature Wave Shared Playbook

Shared operational instructions for `.protoagent/pipelines/feature-wave.toml` and
`.protoagent/pipelines/feature-wave-draft.toml`.
Template variables (`{task}`, `{feedback}`, `{handoff}`, `{run_dir}`, `{base}`) and `<base_sha>`
are supplied by each step prompt (`feature-wave-draft.toml` reads `BASE_SHA` from
`{run_dir}/stack-run.env` when present and otherwise uses `{base}`; `feature-wave.toml` uses
`{base}` directly).

## Implement

Follow `/rust-engineer`, `CLAUDE.md`, and `docs/ARCHITECTURE.md`.

### Scope
- Implement the smallest complete change with tests and updated docs.
- Do not commit or push.

### Feedback Rounds
When `{feedback}` is provided:
- Read both auditors' `handoff-audit-*.md` files and their Fix Blueprints.
- Reconcile and apply all reported issues in a single pass instead of re-auditing from scratch.
- Adopt concrete Fix Recipes / surgical snippets directly and port auditor repro probes into
  permanent regression tests.
- If two findings overlap or point to a deeper root-cause invariant, fix the root-cause invariant
  cleanly rather than layering boolean flags or band-aids on top of a broken loop or state machine.

### Pre-Handoff Checklist
- **Timeout/error cleanup:** verify pending flags, queued work, and partial-turn recovery on every
  timeout and error path.
- **State latches:** check every latch (`auth_blocked`, `*_in_flight`, `Failed`, pending maps) for
  both activation and recovery/reset paths (no one-way deadlocks, no silent drops on RPC saturation,
  no stale cross-turn correlation).
- **Ordering barriers:** check multi-in-flight barrier/FIFO ordering (including overflow-triggering
  items and `Turn` barriers).
- **Live wiring & I/O isolation:** verify production callers pass live state (not `None`/empty) and
  check off-shard diagnostic flushes (zero blocking fs I/O on hot shards).
- **Wire shapes & real tests:** verify outbound and inbound wire shapes against real schemas,
  dossiers, and fixtures (never invent permissive mock shapes); test burst ordering, error recovery,
  and transport-error paths with real components/drivers (not only mocks); verify each new
  regression test fails without its fix.
- **Security, policy, approval, or parser code:**
  - Default to strict allowlists (reject or `AskHuman` on anything not explicitly allowlisted).
  - Validate request `cwd`/`workdir`/`workingDirectory` against workspace bounds.
  - Fail closed on escalation fields.
  - Surface every command/argv and escalation field (`grantRoot`, `networkApprovalContext`,
    `additionalPermissions`, `writeStdin`, `url`, `serverName`, scope) in human-visible
    titles/messages.
  - Redact string values, `{name|key, value}` pairs, and sensitive user answers in wire logs.
  - Probe edge-case bypasses before handoff.

### Adversarial Self-Audit & Checks
Before running `protoagent handoff`:
1. Perform a brief adversarial self-audit of `git diff <base_sha>` against every criterion above.
2. Run:
   - `./scripts/arch-check.sh`
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`

### Output Files
- **`{run_dir}/handoff-implement.md`:** summarize what changed, what was verified, and any closed
  `contract.json` criteria.
- **`{run_dir}/unverified-implement.txt`:** write each check that could not run here (a skipped
  test, another OS) on its own line, rewritten on every round; omit the file when everything ran.
- **`{run_dir}/pr.md` (in English):** line 1 is a conventional commit title (`feat(ui): ...`; keep
  the task's own if it has one), then a blank line and the description: what changed, behaviour to
  know about, changes outside the task, what was and was not verified. Describe the final state:
  rewrite it on every round, with no round history and no notes about the run.

## Audit

Follow `/rust-engineer`, `CLAUDE.md`, and `docs/ARCHITECTURE.md`.
Do not modify repository files; write concise notes only to `{run_dir}/handoff-audit-<auditor>.md`.

### Two-Pass Review
Review `git diff <base_sha>` against `{task}` and `{handoff}`:
- **Pass 1 (Spec & Scope):** task/contract solved, no scope creep, affected docs updated, no dead
  code.
- **Pass 2 (Invariants & Lessons):**
  - lock order and `turn.rs` single owner
  - protocol wire tests / `is_unknown_request` / `serde(default)`
  - non-lock `unwrap()`
  - `unsafe` soundness (not just comment presence)
  - timeout/error state cleanup
  - stream-order barriers around buffers/coalescers (including multi-in-flight out-of-order
    completion and `Turn` barriers)
  - overflow-triggering item loss
  - cross-layer state synchronization on I/O or transport errors (no orphaned state when one layer
    resets)
  - string-value and `{name|key, value}` secret redaction
  - dead-code GC/policy wiring (verify production callers pass live state, not `None`/empty)
  - off-shard diagnostic flushes (zero blocking fs I/O on hot shards)
  - regression tests (verify they actually reproduce the bug)
  - real component/driver integration paths (not just mock tests)
  - UI tokens/snapshots

### Testing & Behavioral Probing
- Run targeted tests and edge-case probes rather than only reading the diff.
- **`audit-agy`:** run at least one behavioral probe in a scratch copy or stub CLI test for new
  protocol/runtime/UI paths — not only build or diff checks — and record the probe command and
  outcome in `{run_dir}/handoff-audit-agy.md`.
- **Read-only worktree fallback:** if `cargo test` fails with a read-only filesystem on `target/`,
  run tests with `CARGO_TARGET_DIR=/tmp/pa-audit-target` or probe in a scratch copy under `/tmp` —
  never skip probing.

### Strict Rejection Bar
Never downgrade data loss, event reordering, secret leakage, blocking I/O on hot paths, security
policy bypasses, or unimplemented spec/doc requirements to a non-blocking note — every such issue
MUST be a `--verdict reject --finding`.

### Actionable Fix Blueprints
Keep `implement` as the single writer (parallel auditors must not rely on auto-applied patches that
can conflict or skip combined compilation). For every blocking finding in
`{run_dir}/handoff-audit-<auditor>.md`, include:
1. **Location:** exact `path:symbol` (and line range).
2. **Broken invariant / root cause:** concise explanation of what fails and why.
3. **Fix recipe:**
   - For surgical fixes (`<= 20` lines), provide a minimal concrete code snippet or pseudo-diff
     (`before -> after`).
   - For larger or multi-file state-machine fixes (`> 20` lines), specify the exact invariant,
     signature/state transitions, and caller updates rather than a fragile full-file patch.
4. **Repro test (when available):** paste any scratch repro probe or minimal failing test body so
   `implement` can port it directly.

Keep each `--finding "..."` CLI flag self-contained and dense:
`<file:symbol> — <broken invariant>; fix: <concise recipe> (details in handoff-audit-<auditor>.md)`.

Finish with `protoagent handoff --verdict ok` or `protoagent handoff --verdict reject --finding "..."`.
