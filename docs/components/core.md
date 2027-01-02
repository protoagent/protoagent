# Component: `core` — assignments, profiles, detectors, extraction

Milestone: M2
Dependencies: protocol (synchronous client), serde/serde_json, toml, rusqlite (bundled, behind the
`sqlite` feature), regex, libc; index locking — `std::fs::File::lock`

The `sqlite` feature (enabled by default; daemon and ui enable it explicitly, CLI builds with
`default-features = false` and does not compile SQLite: CLI never calls functions behind the feature,
all reads of these stores happen in the daemon and UI): reading opencode stores (`detect/opencode.rs`)
and agy (`conversation_summaries.db` in `detect/agy.rs`). Without it, detect for `DetectKind::Sqlite`/`Agy`
degrades explicitly: `discover`/`delete_session` (opencode) return an error, other calls return
an empty result and a single warning on stderr; `agy_subagents`/`agy_summary_text`/export return empty,
`agy_snapshot_db` performs a simple file copy.

## Purpose

A library with no tokio dependencies (runs in CLI, daemon, and UI, tested synchronously):
stores (assignments/index/recents/project), agent profiles, session id detectors,
artifact extraction, resource accounting, budgets, daemon client helpers.

Node modules (alongside the daemon): `paths`, `store`, `project` (what the daemon serves to clients via `projects` / `project`), `project_config` (project-scoped 5-category agent configuration scanner with bounded recursive multi-file skill bundles, pure `resolve_role_refs` / `resolve_pipeline_refs` cross-reference resolver that also sees user-home skills/hooks, `IntegrationStatus` registry, atomic `0600` `.env.proto` updater `set_project_secret`, plus node-level `InstalledClient`, `NodeAgentConfig`, `probe_installed_clients`, and `scan_node_config`), `backend` (static `&'static dyn AgentBackend` sub-trait facade per `AgentKind`: `CliAdapter`, `ConversationStore`, `MoveBundle`, `TranscriptAdapter`, `HeadlessProtocol`, `HookAdapter`), `profiles`, `detect`, `extract`, `stats`, `budgets`, `roles`, `menu`, `github`, `pipeline` (pipelines contract: spec, `run.json`, pure state machine `next`, trust, triggers spec, metrics — pipeline.md), `time`.
Client modules (`client::`, talk to the daemon over a socket): `daemon`, `nodes`, `tunnel`. Node modules do not depend on `client::` (see `lib.rs`).

## Stores

| Entity | Path | Format (frozen v1) |
|---|---|---|
| Assignment | `<dir>/.protoagent/assignments/<id>.json` | `Assignment` (`store.rs`): id, name, agent, agent_session_id, workdir, status `created\|running`, adhoc, args, prompt, worktree, branch, mem_max, role, run (which run's step), title, timestamps |
| Artifacts | `<dir>/.protoagent/assignments/<id>.extracted.json` | `{kind,text,url,first_seen,last_seen,count,hyper}`, cap 500 by last_seen |
| Stats | `<dir>/.protoagent/assignments/<id>.stats.json` | `runs: [{started, finished, exit_code, peak_mem_kb, out_bytes, cpu_ms, reason}]`, cap 50 |
| Project | `<dir>/.protoagent/project.json` | `{name, description}` |
| Roles | `<dir>/.protoagent/roles.json` | `roles.rs` |
| Pipelines | `<dir>/.protoagent/pipelines/*.toml` | spec, pipeline.md |
| Triggers | `<dir>/.protoagent/triggers.toml` | see "Triggers" below |
| Runs | `<dir>/.protoagent/runs/<run>/run.json` (+ step `handoff-<step>.md`) | `"v": 1`, written only by the daemon engine; pipeline.md |
| Git | `<dir>/.protoagent/.gitignore` | written once (`store::ensure_gitignore`): `assignments/`, `runs/`, `worktrees/` — local; `project.json`, `roles.json`, `pipelines/`, `steps/`, `agents.d/` — tracked in git |
| Recents | `~/.protoagent/recent.json` | cap 20, dedup by path |
| General | `$HOME` (assignments — `~/.protoagent/assignments`); when `PROTOAGENT_HOME` is non-standard — `<home>/general` | same schema |
| Nodes (M6) | `~/.protoagent/nodes.json` | `{version: 2, nodes: [{id, host, socket}]}` (`client/nodes.rs`): ssh host and absolute path to the node daemon socket, no secrets; flock on `nodes.lock`. Written by `protoagent node add/rm/rename` and UI, read by tunnel; see `fleet.md` |

Home is `PROTOAGENT_HOME` or `~/.protoagent`, permissions 0700 (`paths::ensure_home`: holds logs
and socket).

Invariants: path validation (canonicalize/is_dir/has `.protoagent`), id = 8 hex, names
are unique within a folder (daemon appends ` (2)`, via `unique_name`); writes use three atomic
tiers in `paths.rs`: `atomic_write_nosync` (tmp + rename, no `fsync`, for derived hot-path
metadata such as `.log.dropped`), `atomic_write` (tmp + file `fsync` + rename), and
`atomic_write_durable` (tmp + file `fsync` + rename + parent-dir `fsync`, for critical
crash-recovery state such as `sessions.json`, `turn_recovery.json`, assignments, `run.json`,
`runs.json`, trust records, `nodes.json`, and holdout manifests). There is no global index of
assignments — their list is read from project folders. An unparseable JSON state file is not
overwritten — it is moved aside to `<file>.bad` (`read_json_or_set_aside`). Only the daemon writes
assignment files; clients read `Store` and mutate via `core::client::daemon`.

## Agent profiles (TOML, layers)

```
builtin (in binary: claude, agy, codex, opencode, gemini, kimi, cursor, cline, vibe, goose, copilot, auggie, qwen, pi, shell, sh)
  ← ~/.protoagent/agents.d/*.toml
  ← <dir>/.protoagent/agents.d/*.toml
```

```rust
struct Profile {
  name: String, description: String,
  launch: String, resume: String, fork: String, // templates: {session_id}, {workdir}
  env: BTreeMap<String,String>, shell: Option<String>,
  detect: DetectCfg,                       // kind: DetectKind {Sqlite|FileGlob|Agy|Codex|None}, db, dir
  budgets: Budgets,                        // memory_max/memory_high: Option<String> ("none" = track without limit), pids_max
  extract: ExtractCfg,                     // enabled, extra regexes {regex,label}
}
```

Domain capabilities of CLI agent families (prompt passing method, permission flags,
`--model`/`--effort` support, headless, OSC 7501) are centralized in `agent.rs` (`AgentKind` / `AgentCaps`).
Per-agent implementations (CLI command formatting/validation/env, conversation store discovery and
move bundles, transcript/activity/storage adapters, headless NDJSON event/feed/step-result parsing,
and hook placeholder expansion) live behind static zero-allocation `&'static dyn AgentBackend`
sub-traits in `backend/` (`claude`, `agy`, `codex`, `opencode`, `generic`).

`agy` — Antigravity CLI (`launch = "agy"`, `resume = "agy --resume {session_id}"`, `AGY_CLI_OSC7501=on`,
detect `agy` via `conversation_summaries.db`). `codex` — OpenAI Codex CLI (`launch = "codex"`,
`resume = "codex resume {session_id}"`, detect `codex` via rollout JSONL files under
`$CODEX_HOME/sessions` or `~/.codex/sessions`, ids like `--last` are rejected; first prompt goes
after flags and `--`; effort is passed as `-c model_reasoning_effort=<v>`). `shell` — user's login shell (`exec "${SHELL:-/bin/sh}" -l`, detect `none`, restart
opens a new shell). `sh` — only pipeline command steps (`sh -c`), cannot be picked for a session or
role (`profiles::pickable`).

### PTY `HookAdapter` Matrix (`backend/hooks.rs`)

`HookAdapter` centralizes per-agent hook event allowlists, fail-safe config rendering (`|| true`),
exit-code policies, session-id allowlist validation, and secret redaction for hook logs and turn
messages (`redact_hook_text`, `redact_hook_json`). `TurnEnd` keeps only a redacted closing question
line (or `""` when absent) and `Prompt` keeps only the redacted first line so unused reply text
never enters `Turn`, `[turn]` logs, or legacy `Notify`. Run `protoagent hooks list [--json]` to inspect
all adapters and `protoagent hooks config <agent> [--cmd <command>]` to print a ready-to-merge
config snippet (no daemon required). `all_hook_adapters()` / `hook_adapter_for()` register 7
adapters:

| Agent | Format & Paths | Events | Exit Policy | Subagent ID | Notes |
|---|---|---:|---|:---:|---|
| `claude` | JSON (`.claude/settings.json`, `~/.claude/settings.json`) | 16 | `Exit2Blocks` | yes (`agent_id`) | CLI injects `{hooks}` via `--settings`; `Notification` filters non-allowlisted types when present; `claude_session_id` stays scoped to `UserPromptSubmit`/`Stop` |
| `codex` | TOML (`HooksToml` sources; no hardcoded path) | 14 | `OnFailurePolicy` | yes | 14-event TOML engine (`preModelRequest`…`interrupt`) alongside legacy `{codex_hooks}` `notify` |
| `gemini` | JSON (`.gemini/settings.json`, `~/.gemini/settings.json`) | 11 | `NonZeroExceptOneDenies` | no | Plain-text exit ≠ `0`/`1` (incl. `127`) denies; handles missing `agent_id`; config uses ms timeouts and omits `AfterModel` |
| `qwen` | JSON (`.qwen/settings.json`, `~/.qwen/settings.json`) | 23 | `Exit2Blocks` | yes (`agent_id`) | Claude-compatible payloads with `agent_id` isolation; `Notification` allowlists "answer me" types in matcher and parser; config sets `onFailure: "continue"` |
| `kimi` | TOML (`~/.kimi-code/config.toml` `[[hooks]]`) | 20 | `Exit2Blocks` | no (`agent_name`) | Maps `PermissionResult` deny/reject/cancel and `agent_name` subagent correlation |
| `cursor` | JSON (`.cursor/hooks.json`, `~/.cursor/hooks.json`) | 21 | `Exit2Blocks` | yes (`subagent_id`) | Config sets `failClosed: false`; accepts `conversation_id` / `session_id` on root only |
| `vibe` | TOML (`.vibe/hooks.toml`, `~/.vibe/hooks.toml`) | 9 | `StrictBoolFailClosed` | no (`parent_session_id`) | Config sets `strict = false`; `post_agent` is the sole turn-end owner (ignores `notification` `turn_completed`/`turn_failed`) |
| `cline` | *(skipped)* | — | — | — | Intentionally omitted: `--hooks-dir` / `CLINE_HOOKS_DIR` is unread in upstream Cline `3.0.77` |

Generic/Community ACP built-in profiles (`family = "acp"`, `detect.kind = "none"`,
`enable_fs_callbacks = false`, `enable_terminal_callbacks = false` by default): `cline`
(`cline --acp`, `non_bypass_args = ["--auto-approve", "false"]`, `drops_mcp_servers = true`,
PTY hooks intentionally omitted because `CLINE_HOOKS_DIR` is unread in `3.0.77`), `vibe`
(`vibe-acp`, `handshake_timeout_ms = 15000`, `stdio`/`http` MCP), `goose` (`goose-acp`,
`-32603` + `GOOSE_PROVIDER` auth matcher, `stdio`/`http` MCP), `copilot` (`copilot --acp`,
`_session/steering`, `github.com/copilot` event opt-in), `auggie` (`auggie --acp`), and `qwen`
(`qwen --acp` flag, `qwen.structuredQuestions` client meta). `pi` (`@earendil-works/pi-coding-agent`,
`pi --mode rpc`, `transport = "pi-rpc"`, `family = "acp"`, `enable_fs_callbacks = false`,
`enable_terminal_callbacks = false`, `multiplex` rejected by `SharedServerPool`) uses strict LF-only
framing, resumes stored sessions via `--session <id>` (PTY `resume = "pi --session {session_id}"`)
and verifies `get_state` `sessionId` against `resume_id`, treats `agent_settled` (not `agent_end`) as
the end-of-turn boundary, advertises `has_approval_gate = false`, and maps `extension_ui_request`
dialogs (`confirm`, `select`, `input`, `editor`) to fail-closed `PermissionRequest` /
`ElicitationRequest` replies.

Merge semantics: the home layer replaces a profile with the same name completely (or adds a
new one). The project layer (untrusted repository) cannot override commands of a known
profile — only `Overlay`: budgets (fields are replaced) and extract (patterns are unioned);
it can add a new profile. Layer errors (invalid TOML, unknown `detect.kind`)
do not crash the daemon — the file is skipped + warning.
Validation: `name`, `launch`, and `[detect]` section are required; file-glob requires `dir`,
sqlite requires `db`. No inheritance.
`{session_id}` is substituted only quoted (`shell_quote`). `launch` with
`{session_id}` (claude `--session-id`) = id is assigned by client (`preassigned_id`, UUID v4),
discovery is not needed. Budget "Apply" from UI — `write_project_budget` →
`agents.d/budget-<agent>.toml`.

## Session id detectors (`detect/`)

| Kind | Snapshot | Discover |
|---|---|---|
| FileGlob (claude) | list of `*.jsonl` in `~/.claude/projects/<enc>/` (`CLAUDE_CONFIG_DIR` honored) | new file not in snapshot and not open in another app |
| Sqlite (opencode) | `MAX(time_created)` by directory | id with `time_created > snapshot` (read-only, busy_timeout 5s) |
| Agy (agy) | list of `conversation_id` in `conversation_summaries.db` by `workspace_uris` | new `conversation_id` absent from snapshot and not held by another host (read-only, busy_timeout 2s) |

Discovery: daemon thread (`Manager::spawn_discovery`) polls while the session runs with backoff
(`500ms` < 60s, `2s` < 600s, `5s` thereafter). For `agy`, it prefers exact open-FD ownership
(`presence/<id>.lock` / `conversations/<id>.db`) via `agy_session_id_for_pid` before falling back
to SQLite polling (skipping IDs owned by another live `agy` session).
Runs only if id is unknown and the profile does not assign it (opencode, forks);
resume reuses a known id. A discovered id already used by another session is skipped.
Claude enc rule: `path.replace('/', "-")`.

Also in the module: `session_exists` (whether there is anything to resume — otherwise launch), `list_sessions`
(agent conversation history in a folder, claude titles with mtime cache),
`session_titles` (titles of given conversations by `(cwd, id)`: stat on claude transcript, single
query to opencode — for `titles` in snapshot),
`live_sessions` (process walk via `protoagent_sys`: which conversations are open and in which
app, 2s cache).

## Artifact extraction (`extract.rs`)

```
PTY bytes → OSC 8 hyperlinks (stateful, tail across chunks) → link | pr | issue
          → strip_ansi (custom state machine) → line buffer (cap 4KB)
          → RegexSet: TODO/FIXME with file:line + profile patterns
  → dedup (trim trailing punctuation) → upsert; flush immediately on new artifact,
    otherwise every 5s and on session exit
```

Links are taken only from terminal hyperlinks (OSC 8); bare URLs from text are noise,
discarded (and cleaned from old files on load). PR/issue kind is determined by URL.
Compilation: single `RegexSet`; line length is capped → ReDoS-safe.

`transcript_artifacts` and `Transcript::for_adapter` collect artifacts incrementally through a
client-agnostic `ArtifactSink` driven by each backend's `TranscriptAdapter::new_artifact_parser`
(`TranscriptParser` in `backend/{claude,agy,codex}.rs`), with `artifact_watch_files`,
`subagent_artifact_files`, and `extra_artifact_files` hooks so adding a new client requires no
changes to `extract.rs`, `project.rs`, or the daemon watchdog. `ArtifactSink` owns deduplication,
`git remote` caching (with session `default_cwd` fallback for backends whose transcripts omit per-command
`cwd`, and `AgyTranscript` subagent transcript scanning), final-answer links/files (`file://`,
`/...`, `~/...`), shown images, unified `McpGithubCall` classification (PRs and issues across
Claude, `agy`, and Codex, guarded against non-GitHub issue trackers), shell `gh` / MCP proof
extraction (including `-R`/`--repo` before the subcommand or verb), turn-scoped list/search
output-to-answer correlation (CLI `gh search prs|issues`, `gh pr|issue list|ls|status`, read-only
`gh api` list/search endpoints, and MCP list/search calls, matching both full URLs and `#N` /
`owner/repo#N` refs, capped per turn), and
command-output PR banner recognition (`remote:`, `gh pr create`'s `Creating pull request for ...`
and `already exists:` banners with ANSI/spinner stripping) so PRs surface even when a command line
is truncated or wrapped in a script. `pr_step_from_shell` shares PR `"created"`/`"merged"` step
detection across client activity parsers. The daemon and UI re-parse a transcript only when its
watched file stamps `(mtime, size)` change.

## Session summary (`summary.rs`)

One or two sentences from `claude-haiku-5-5` (or `agy -p --model "Gemini 3.8 Flash (Low)"` for
`agy` sessions and as a fallback if `claude` is unavailable; if CLI fails for `agy` — fallback to
`title`/`preview` from `conversation_summaries.db`) from an Activity feed digest (`digest`: prompts,
edits, PRs, questions, failed commands, first lines of responses; long feed — last ~30 KB).
Due (`due`) when the transcript changed since the last summary and has been quiet for `QUIET` (60 s):
a running agent writes to the transcript every few seconds. Stored in `<id>.summary.json` alongside
the transcript marker (mtime, size), included in `data_files`. `project::summary_jobs` — project assignments
that are due; the project snapshot carries `summaries`. Launch (`make`) — `claude -p` with
`--no-session-persistence`, `--max-turns 1`, `dontAsk` (or `agy -p --output-format json
--disable-slash-commands --print-timeout 30s` followed by cleanup of the auxiliary `conversation_id`),
from a temp directory (project CLAUDE.md and hooks are bypassed). The prompt forbids claiming anything not
in the feed: without this, the model was inventing PR statuses.

## Activity (`activity/`)

`read_for(kind, text)` reads a Claude or `agy` transcript into `Activity`: turns, and the
session's `Usage` (cost, input / output / cache tokens) summed from the last `cost-state` of each
Claude process (a resume keeps the process start and its totals, a fresh process starts from zero)
or from `PLANNER_RESPONSE` token counts for `agy`. A turn: who started it (person, slash command,
background task), the steps that matter — edits with `+N −N` from `toolUseResult.structuredPatch`,
commands with duration and failure, AskUserQuestion / `ask_question` with the answer and wait,
subagents, PRs from `toolUseResult.gitOperation` — the last answer, and its duration (Claude's
`system/turn_duration` when present). Runs of reads (Read/Grep/Glob and shell reads by a word list)
fold into one `Explore` step; subagent lines are skipped. Also read: interruptions, refusals
(`permissionDecision`), skills, WebFetch, edits made by shell commands (`bashEditDiff`), per-turn
tokens (usage once per `message.id`), and Claude's session lines — `system/away_summary` (recap),
`permission-mode`, `pr-link`, `queue-operation`, per-model cost and API / tool time from
`cost-state`, the context of the latest call.
`subagents_for(kind, path)` sums each `<session>/subagents/*.jsonl` with its `.meta.json` (Claude)
or child conversations by `parent_conversation_id` and `/swarm` sibling workers by `group_id` from
`conversation_summaries.db` (preserving `agent_name`) and their
`brain/<child_id>/.system_generated/logs/transcript.jsonl` (`agy`).
`detect::refresh_agy_models` / `load_cached_agy_models` cache deduplicated model families from
`agy models` (`~/.protoagent/cache/agy-models.json`, re-exporting `protoagent_protocol::CatalogModel`
as `AgyModel`), and `detect::agy_custom_agents` discovers custom `--agent <name>` profiles from
`~/.gemini/antigravity-cli/agents/*.md` and `<workdir>/.gemini/agents/*.md`. Backends expose these
via `AgentBackend::{catalog, catalog_stale, refresh_catalog}` and `backend::agent_catalogs` so each
daemon serves its own host's catalogs over `Request::AgentCatalog`.
`project::activity(home, workdir, key)` serves the `activity` request: the assignment's
transcript through its profile's `detect.dir`, re-parsed when its (mtime, size) changes.

## Triggers (`pipeline/triggers.rs`)

`.protoagent/triggers.toml` says which queues start which pipelines. `core` parses, validates and
trusts it; the daemon's `trigger-loop` acts on it (daemon.md, "Triggers").

```toml
[limits]                        # optional, defaults shown
max_concurrent_runs = 2
max_consecutive_failures = 3
# daily_max_usd = 20.0          # no limit when absent

[[trigger]]                     # at least one
id = "ready-issues"             # unique, [a-z0-9-]+
source = "github_issues"        # github_issues | github_prs | linear_issues | cron | local_waves
interval = "2m"                 # >= 30s; required except for cron
label = "ready"                 # optional filter
# dir = ".protoagent/changes"   # local_waves only: project-relative directory of wave packs
pipeline = "feature"
route_by_label = { bug = "fix" }  # item label -> another pipeline
serial = false                  # true: one run of this trigger at a time (Refinery)
claim = "branch"                # none (default) | branch
```

- `linear_issues` also requires `team` (key, "CAN") and `state` (workflow state name); `cron`
  requires `schedule` (`pipeline/cron.rs`): `minute hour day month weekday` in UTC, each a comma list
  of `*`, `n` or `a-b` with an optional `/step`; no names, no `@daily`; `local_waves` accepts an
  optional project-relative `dir` (defaults to `.protoagent/changes`, rejects absolute paths and
  `..` segments) and rejects `dir` on other sources.
- Unknown keys are errors, so a misspelled limit cannot silently mean "no limit". `daily_max_usd`
  must be finite and > 0 and is held as `daily_max_micro_usd`; the other limits must be at least 1.
- `TriggerSpecError` names the trigger. `load` returns `None` when there is no file.
- Trust (`pipeline/trust.rs`): `snapshot_triggers` / `triggers_trusted` / `trust_triggers` compare
  the text byte for byte with the copy in `~/.protoagent/trusted/`. Code that acts on triggers
  parses the text of the trusted snapshot rather than reading the file again. The pipelines a
  trigger names are not in this snapshot: each has its own trust record.
- Preflight (`pipeline/triggers.rs`): `preflight` / `preflight_with_disk` run read-only checks
  shared by `protoagent queue` and the daemon's `IntakeStatus` (`triggers.toml` presence/parse/trust,
  optional `local_waves` presence via shared `no_local_waves_finding()`, target pipeline
  existence/parse/trust using non-mutating `roles::load_readonly`, `.protoagent/PAUSE`, global
  `halted`, `recent.json` membership, and a `low_disk` warning below `LOW_DISK_THRESHOLD_BYTES` =
  2 GiB) and return `PreflightReport` with actionable `IntakeFinding` entries and exact fix commands.
- Queues: `github::list_open_issues` / `list_open_prs` (github.md §4),
  `linear::list_issues_by_state` (the oldest issues, up to 100, with the key from
  `linear::project_key`), and local wave packs (`pipeline/waves.rs`): each pack lives under
  `<dir>/<slug>/` with `wave-<N>.md` (`N >= 1`) and becomes visible only when `queue.json` exists
  (`{v, enqueued_at, priority, paused, from_wave, labels}`). Reads are canonicalized inside `<dir>`
  and size-bounded (`64 KiB` for `queue.json`, `1 MiB` for `wave-<N>.md`). Packs are ordered by
  `(priority, enqueued_at, slug)` and each wave maps to ticket `wave:<slug>/wave-<N>`; a wave starts
  only after every earlier wave (`>= from_wave`) has a `done` run. Pure projection helpers
  `select_wave_run`, `pr_label`, `run_report_presence` (verifying `.protoagent`, `runs`, `<run_id>`,
  and leaf `summary.md`/`retro.md` are non-symlink regular dirs/files), and `project_pack` produce
  enriched `IntakePack` views (per-wave duration, cost, PR link/label, current step, error note on
  failed/paused/aborted runs only, steps, report flags, and pack totals).

## Resources and budgets (`stats.rs`, `budgets.rs`)

- `usage_by_session(sids)`: single pass over pids — `live_sid` per pid, full `proc_info`
  (rusage/io) only for members of requested sessions; sums of RSS/pids/cpu/disk per sid (agent is
  its session leader). `own_scope` + `cgroup_usage`: if a session has its own `run-*.scope` —
  accounting via cgroup (catches processes that escaped via setsid and tmpfs).
- Budget mode (`detect_mode`, once): `Cgroup` (memory+pids and `systemd-run`) →
  wrapper `systemd-run --user --scope -p MemoryMax/MemoryHigh/PIDsMax` (high defaults
  to 0.8·max); `Prlimit` (pids only); `None`.

## Resume engine

Lives in the daemon (`Manager::ensure`, `assignment_open`); core provides clients with `client/daemon.rs`:
`connect_fresh` (start daemon; restart an old build only if nothing is
running → `DaemonBuild::{Current,Updated,Stale}`), `new_assignment`, `open_assignment`,
`update_assignment`, `delete_assignment`; read wrappers `projects`, `project`, `assignments`,
`machine`, `github*`.

`ensure(assignment)`:
1. profile = resolve(agent) by folder layers
2. daemon session running → ok
3. stopped → restart (O_APPEND — history stays intact); resume if `session_exists`, otherwise launch
4. missing → create
5. agent_session_id empty → background discovery → written to assignment

## Tests

- Unit: parse_size/wrap_command.
- Integration (`tests/core_tests.rs`): profile layers and disallowing project override, detect
  kinds, file-glob discovery, CRUD, extraction (classification,
  OSC 8 on chunk boundary, long Cyrillic), claude titles, live_sessions,
  usage/cgroup; `damaged_state.rs` — damaged state file moves aside to `.bad`; `home_perms.rs` — 0700;
  `nodes.rs` — `nodes.json`, names and rename; `pipeline_*.rs` — parsing, fixtures, state machine, metrics.
- `core_tests::live_sessions_sees_parent_claude` runs only inside Claude Code (looks for
  parent `claude` in the process table) and occasionally fails in a full run; passes standalone.

## Perf (targets, unmeasured)

- ANSI-strip: > 500 MB/s per core (state machine; lines < 8 bytes are not scanned).
- Regexes: RegexSet single-pass; budgets: < 2% of a core at 10 MB/s stream.
- SQLite queries: only as needed (create/discovery), not on the hot path.
