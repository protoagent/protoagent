# Pipelines: Usage Guide and Operational Nuances

A practical guide for writing, running, and troubleshooting `protoagent` pipelines after
`pipeline-hardening` (#853). For engine internals and design decisions, see:

- [`components/pipeline.md`](components/pipeline.md) — state machine, trust, Claude worktree trust
- [`components/verification.md`](components/verification.md) — tree fingerprint, `requires`, verdicts, metrics
- [`components/orchestration.md`](components/orchestration.md) — `ctl.sock`, `ClientRole`, OS sandbox

---

## 1. Quickstart Example

Create `.protoagent/pipelines/quick.toml` in your repository:

```toml
name = "quick"
worktree = true

[[step]]
id = "code"
agent = "claude"
sandbox = true
prompt = """
Base commit: {base}.
Implement the task. Write a short summary to {handoff} and run `protoagent handoff`.
"""

[[step]]
id = "test"
sandbox = true
run = "cargo test"
on_fail = "code"

[[step]]
id = "review"
agent = "codex"
sandbox = true
verdict = true
requires = ["test"]
prompt = """
Review git diff against {base}. Summary: {handoff}.
If clean, run `protoagent handoff --verdict ok`.
Otherwise run `protoagent handoff --verdict reject --finding "<file:line issue>"`.
"""
on_fail = "code"

[[step]]
id = "check"
gate = "Tests and review passed. Inspect the branch and approve to finish."
```

Start a run:

```sh
protoagent run quick "add --json flag to status command" --trust
```

You can also start, trust, inspect, approve/reject/skip, pause/resume, retry, replay, and abort
runs directly in the UI **Pipelines** tab. TOML stays the single source of truth: click a step in
the graph to change its client, model, sandbox, verdict, parallel group, join, `on_fail`, or timeout,
and **Save** writes only the changed keys into the file, keeping comments and layout. Steps are
added, removed, and reordered in the TOML itself (in the UI file editor, or by an agent session).
If the file changed on disk after you picked the step, **Save** writes nothing and says so: pick the
step again to load the new file.

A save changes the trusted TOML (§3): a live run of that pipeline pauses before its next step. A run
keeps the pipeline it started with; the edit applies to new runs.

---

## 2. Worktrees and Parallel Runs

- **`worktree = true`** (recommended): each run gets its own branch and sibling worktree
  (`<repo>-wt/<slug>`), leaving your main checkout untouched.
- **`worktree = false`**: runs directly in the main checkout. Starting a second concurrent
  non-worktree run emits a `warning` because runs can overwrite each other's edits.
- **Claude Code trust inheritance:** sibling worktrees (`<repo>-wt/<slug>`) inherit the main
  repository's `hasTrustDialogAccepted: true` entry in Claude Code config. Headless (`-p`) runs
  skip the trust dialog altogether (verified on Claude Code `2.1.353`; details in
  [`components/pipeline.md`](components/pipeline.md)).
- **`agy` trust:** `agy` does not inherit trust, so each new worktree would ask again. For a step in
  the run's worktree the daemon passes `--settings '{"trustedWorkspaces":["<worktree>"]}'`, which
  lasts for that session only; your `settings.json` is not changed. A step with its own `--settings`
  in `args` must list the folder itself. With `worktree = false`, trust the main checkout once by hand.
- **Headless consent:** `headless = true` steps run headless only if the client that starts the run
  allows it. The UI and `protoagent run` enable headless mode by default (pass `--no-headless` to force a PTY terminal; `--headless` is kept as a hidden alias), and runs started by triggers always use the terminal.

---

## 3. Trust Snapshots

The trust snapshot covers **five** inputs:

1. `.protoagent/pipelines/<name>.toml`
2. `.protoagent/steps/*`
3. `.protoagent/agents.d/*.toml`
4. `.protoagent/roles.json` (excluding UI-only `star` and `last_run_at` fields)
5. the directories `holdout_dir` leads to (their paths, not their content)

Trust is re-verified **before every step**, not only at run start. Editing a profile, role,
pipeline TOML, or step script mid-run pauses execution until a human re-approves trust.

---

## 4. Step Environment, `{base}`, `{handoff}`, and Reliable Handoff

Every step receives:

| Variable | Meaning |
|---|---|
| `PROTOAGENT_RUN_DIR` | Run artifact directory (`handoff-*.md`, findings JSON, step outputs) |
| `PROTOAGENT_STEP` | Current step id |
| `PROTOAGENT_ATTEMPT` | 1-based attempt counter for the current step |
| `PROTOAGENT_TASK` | Run task text |
| `PROTOAGENT_BRANCH` | Run branch name (when `worktree = true`) |
| `PROTOAGENT_BASE` | Base commit SHA captured when the run starts |
| `PROTOAGENT_TREE` | Current worktree git tree SHA-1 fingerprint |
| `PROTOAGENT_UNVERIFIED` | Checks the closed steps could not run, one `step: check` per line; empty when none |
| `PROTOAGENT_HOLDOUT_DIR` | Directory of hidden checks, only in the step with `holdout_dir` (§7) |
| `PROTOAGENT_CTL` | Per-session control socket (used automatically by `protoagent handoff`) |

Key behaviors:

- **`{base}`** expands to the run's base commit SHA.
- **`{handoff}`** resolves to the most recent **existing** `handoff-<step>.md` on disk. Steps
  that did not write a handoff file (for example a `test` run step) are skipped automatically.
- **Handoff reliability:** `protoagent handoff` waits up to 5 seconds for daemon ack and exits
  non-zero on failure; on success it prints what the daemon received. A
  handoff that comes too late to count is refused; repeating an accepted success is not. If an agent ends a turn without calling `handoff`, `IdleTrack` triggers
  auto-handoff or sends at most one reminder per turn.
- **Unverified checks:** a step that passes without running some check writes it to
  `$PROTOAGENT_RUN_DIR/unverified-<step>.txt`, one per line. The run screen shows the list at the
  approve gate, and a later step can stop on it (`.protoagent/steps/critical.sh --unverified`).
- **Reopened steps:** when a failed step sends the run back, the sessions of the later agent steps
  are reopened as well. Each gets a message that the files may have changed and that the step has to
  be done again, so a reviewer does not repeat its old verdict. `Retry` does the same.

---

## 5. Tree Fingerprint (`PROTOAGENT_TREE`) and `requires`

The engine computes a deterministic git tree SHA-1 over all tracked and non-ignored untracked
files using a private temporary index (`0700` dir outside the worktree):

- The worktree's real `.git/index` is never modified.
- Files matched by `.gitignore` do not change the fingerprint.
- Empty commits that keep identical file contents preserve the same fingerprint.

When a step sets `requires = ["test", "review"]`:

- Every listed step must be `done` **on the current tree fingerprint**.
- If any tracked or non-ignored untracked file changes after `test` passed, `test` is treated as
  **`stale`** and the dependent step will not start.
- Only an explicit human `skip` can bypass `requires`.

---

## 6. Structured Verdicts (`verdict = true`)

`verdict = true` is valid **only on agent/role steps** (setting it on `run` or `gate` is a parse
error). The step must finish with an explicit `ok` or `reject` verdict (otherwise `no verdict`).

CLI flags:

```sh
# Approve:
protoagent handoff --verdict ok

# Reject with findings:
protoagent handoff --verdict reject \
  --finding "crates/foo/src/lib.rs:42 missing bounds check" \
  --finding "tests: cover empty input"
```

Or via a JSON findings file inside `$PROTOAGENT_RUN_DIR`:

```sh
cat > "$PROTOAGENT_RUN_DIR/findings.json" <<'EOF'
{
  "verdict": "reject",
  "findings": ["crates/foo/src/lib.rs:42 missing bounds check"]
}
EOF
protoagent handoff --findings-file "$PROTOAGENT_RUN_DIR/findings.json"
```

Validation rules:

- `ok` **must not** include any findings.
- `reject` **must** include at least one non-empty finding.
- Limits: max **50** findings, max **2048 bytes** per finding, max **128 KiB** findings file.
- Findings files are read via `File::open` + bounded `Read::take`, use `deny_unknown_fields`,
  and must resolve inside `PROTOAGENT_RUN_DIR` after `canonicalize` (symlink escape rejected).
- If both `--verdict` and JSON `verdict` are supplied, they must match.
- On `reject` with `on_fail`, findings are appended to `{feedback}` for the target step.
- Older daemons without `cap::HANDOFF_VERDICT` are rejected cleanly by the CLI so verdicts are
  never silently dropped.

**No progress.** When a retry via `on_fail` ends in the same failure as the one before it (the same
findings, or a failed command on an unchanged tree), the run pauses instead of looping again.

### Reusing a Pass (`cacheable = true`)

```toml
[[step]]
id = "gate"
run = ".protoagent/steps/gate.sh"
cacheable = true
```

A pass is reused after a return in the same run and by later runs of any pipeline in the project while the tree, base commit, step,
script, role, and model stay the same; History shows `cached · from run <id>`. The task text is not
compared, and neither are tool versions, so do not set it on a review that must judge each task. Details:
[`components/pipeline.md`](components/pipeline.md) §4.3.

---

## 7. OS Sandbox (`sandbox = true`) and Per-Session `ctl.sock`

### Control socket isolation

- Inside a step session, the CLI routes automatically through `PROTOAGENT_CTL` instead of the
  main `daemon.sock`.
- `ClientRole::Step` allows only `handoff` and `notify` for its own session; other requests,
  main-socket step `Handoff`, and `--node` inside a step session return `ERR_DENIED`.

### Platform behavior

- **Linux:** requires `bubblewrap` (`bwrap`). If `bwrap` is missing, `sandbox = true` fails
  explicitly with `NotFound` — there is no unsandboxed fallback.
  - Note: on Linux, `XDG_RUNTIME_DIR` stays in `ENV_ALLOWLIST` because `budgets::wrap_command`
    runs `systemd-run --user --scope` inside the sandbox wrapper. Moving `budgets::wrap_command`
    outside `bwrap` is a planned follow-up.
- **macOS:** uses `/usr/bin/sandbox-exec` (Seatbelt) with canonicalized paths. Keychain remains
  accessible for Claude Code login while blocking `~/.protoagent/gh-token`, `daemon.sock`,
  `nodes/*.sock`, `~/.ssh`, `~/.config/gh`, `~/.aws`, `~/.kube`, `~/.gnupg`, and `~/.docker`.

### Hidden checks (`holdout_dir`)

```toml
[[step]]
id = "acceptance"
run = "sh \"$PROTOAGENT_HOLDOUT_DIR/check.sh\""
holdout_dir = "/srv/checks/my-project"
on_fail = "implement"
```

The step reads the directory and cannot write to it; agent and role steps of the pipeline cannot read
it. All of them then run in the sandbox even without `sandbox = true`. Keep the directory outside the
project: committed files stay readable through git. Do not print the checks, since the output of a
failed step goes to the agent as feedback. Details and limits:
[`components/pipeline.md`](components/pipeline.md) §3.6.

### Steps on another node (`node`)

```toml
[[step]]
id = "ui-shots"
run = "scripts/ui-shots.sh --out shots"
node = "mac-mini"        # id from `protoagent node ls`
```

The step gets the run's worktree with its uncommitted changes, runs on the node with the node's own
profiles, sandbox and keys, and its changes come back. You need:

- a connected node: the UI keeps its tunnel up. Without it the run pauses with
  ``node `mac-mini` tunnel is not connected``: connect and press Retry;
- a checkout with the same `origin` in the node's recent projects;
- the same or a newer protoagent there.

Watch the output and answer permission questions on the node: the step is a run of that project. `.env`,
`.env.local` and `.env.proto` are not sent, so put the keys the step needs on the node. Details:
[`components/fleet.md`](components/fleet.md), "Pipeline steps on another node".

### GitHub token for trusted steps

Keep the `gh` token in a separate file readable only by explicitly trusted `sandbox = false`
steps (such as `pr.sh` or `merge.sh`):

```sh
printf '%s\n' "$YOUR_GH_TOKEN" > ~/.protoagent/gh-token
chmod 600 ~/.protoagent/gh-token
```

### Multi-agent profile support

Sandboxing is profile-driven via `agents.d/*.toml`:

- `sandbox_writable = [...]` — extra writable state directories (relative paths resolve under
  `$HOME`; absolute paths are used as-is).
- `sandbox_env = [...]` — extra host environment variable names allowed through the sanitizer.

Built-in defaults:

| Profile | `sandbox_writable` | `sandbox_env` |
|---|---|---|
| `claude` | `[".claude"]` | `["ANTHROPIC_API_KEY", "CLAUDE_CONFIG_DIR"]` |
| `codex` | `[".codex"]` | `["OPENAI_API_KEY"]` |
| `opencode` | `[".local/share/opencode", ".config/opencode"]` | `[]` |
| `agy` | `[".gemini"]` | `["GEMINI_API_KEY"]` |

For a custom agent profile:

```toml
name = "my-agent"
launch = "my-agent"
sandbox = true
sandbox_writable = [".my-agent"]
sandbox_env = ["MY_AGENT_API_KEY"]

[detect]
kind = "none"
```

---

## 8. Timers, Cleanup, and Crash Recovery

- **Waiting clock pause:** while a step is `waiting` on a human (for example a `gate` or
  permission dialog), step and run clocks pause automatically without double-counting with manual
  `Pause`.
- **Terminal cleanup:** transitioning a run to `Done`, `Failed`, or `Aborted` calls `stop_all()`
  to terminate all live step sessions belonging to that run.
- **Orphan reuse:** if the daemon crashes after creating a step assignment but before recording
  it in `run.json`, `CreateStep` reuses the orphan assignment instead of creating a duplicate.

---

## 9. Parallel Multi-Client Audits (`parallel`, `join`, `model`)

Adjacent steps sharing the same `parallel = "<group>"` run **concurrently** on the same worktree
tree and join before advancing:

```toml
[[step]]
id = "audit-claude"
agent = "claude"
model = "opus"
parallel = "audit"
join = "collect"
sandbox = true
verdict = true

[[step]]
id = "audit-codex"
agent = "codex"
model = "gpt-5.4"
parallel = "audit"
join = "collect"
sandbox = true
verdict = true

[[step]]
id = "synthesize-fix"
agent = "claude"
model = "opus"
sandbox = true
prompt = "Handoffs:\n{handoffs}\n\nFindings:\n{findings}"
```

Key rules:

- **Contiguous groups only:** reusing a closed `parallel` group name later in the pipeline is
  rejected by `spec::parse` (`SpecError::BadParallel`).
- **Read-only workdir for `sandbox = true`:** parallel members automatically receive
  `read_only_workdir = true` (`--ro-bind` on Linux `bwrap`, `deny file-write*` on macOS Seatbelt)
  so they cannot overwrite each other while still writing `handoff-*.md` and `findings.json` to
  `run_dir`.
- **Join policies:** `collect` (default — always advance with merged artifacts), `all_ok`
  (require every member to pass), `majority` (`ok * 2 > total`).
- **Failures and returns:** a member that fails, also one that cannot be started, does not stop the
  others; the join waits for them. `on_fail` of any member applies to the whole group (the last one
  wins), and the return names the first member that failed. `Retry` starts the failed members and
  those that a pause kept from starting.
- **Reminders and restarts:** auto-handoff, idle reminders, pause and daemon restart work for each
  member as for a single step.
- **Fan-in placeholders:** `{handoffs}` lists existing handoff files from the preceding group;
  `{findings}` merges findings in deterministic step order (regardless of completion order).
- **Per-step model override:** `model = "..."` is forwarded through `CliAdapter::model_args`
  (`claude`, `codex`, `opencode`, `agy`); rejected on `run`/`gate` (`SpecError::ModelNotAgent`).
- **Structured findings & consensus:** `findings.json` accepts both plain strings and
  `{ file, line, severity, message }` objects; `cluster_findings` merges entries on the same file
  within `±3` lines and marks multi-client hits as `consensus`.
- **Preflight:** `core::pipeline::preflight::check_pipeline` validates profiles, roles, client
  binaries in `PATH`, and OS sandbox runtime availability, and warns about steps that `max_usd`
  cannot stop (§11). The Step Inspector shows the result for the picked step.

---

## 10. Replay From a Step

A run that is paused or over can run again from any step whose earlier steps are done: pick the
step on the run screen and press **Replay from here**, or name it by its id in the CLI:

```sh
protoagent run replay <run> <step> [feedback]
protoagent run replay f4ecfc2b review "check the error paths too"
```

- The picked step and everything after it start over; earlier steps keep their results. A member of a
  `parallel` group replays the whole group.
- Agent steps get their previous session back with a message to do the step again. Attempts start
  from zero, and the `handoff-<step>.md` files of the replayed steps are deleted first.
- The worktree is left as it is: replay does not undo what the earlier pass changed.
- `max_minutes` and `max_usd` count from the replay. Cost that an earlier pass reports late stays in
  the run's total but does not use up the new `max_usd`.
- The run keeps the pipeline it started with, so a TOML edited since does not apply.
- **Fix selected** in the *Merged findings* card is a replay with feedback: it sends the findings
  that the filter shows and you have not dismissed to the picked agent step, or else to the step the
  run itself would fix them in.
- A daemon without `cap::RUN_REPLAY` refuses with a request to update it.

---

## 11. Cost and `max_usd`

The run header, the graph nodes, and the step panel show what the step sessions reported. A limit
in the pipeline fails the run and stops its sessions once it is exceeded:

```toml
name = "feature"
max_usd = 5.0
```

`max_usd` is a circuit breaker on **reported** cost, not a hard cap:

| Step | When its cost is known |
|---|---|
| Claude, `headless = true` | at the end of every turn |
| Claude in the terminal | only once its session ends, which for most steps is when the run is over |
| codex, `agy`, opencode | never: only tokens are shown, and they do not count |

So a turn in progress can overshoot the limit, and a pipeline of terminal steps is not stopped by
it. Use `headless = true` on the Claude steps the limit should guard; the Step Inspector warns about
every agent step of a pipeline with `max_usd` that the limit cannot stop.
