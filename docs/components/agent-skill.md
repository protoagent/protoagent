# Plan: Built-in `protoagent` Agent Skill & CLI Ergonomics (TUI + Feed)

Version: 0.1 (2026-12-20) · Status: plan, no code yet
Links: [`pipeline.md`](pipeline.md), [`cli.md`](cli.md), [`core.md`](core.md), [`daemon.md`](daemon.md), [`ui.md`](ui.md), [`orchestration.md`](orchestration.md)
Basis: `main` at `bd246e5c` (`v0.8.22`) — `crates/protocol/src/agent.rs`, `crates/core/src/{agent,lib,project,project_config,roles}.rs`, `crates/core/src/backend/`, `crates/core/src/client/daemon.rs`, `crates/daemon/src/manager/{mod,spawn}.rs`, `crates/daemon/src/pipelines/mod.rs`, `crates/daemon/src/server/dispatch.rs`, `crates/cli/src/main.rs`, `crates/ui/src/views/feed/{init,composer}.rs`, `crates/ui/src/app/term/feed_compose.rs`, `crates/ui/src/views/fleet/agents.rs`.

---

## 1. Problem & Goal

Today a user working inside an arbitrary project can manage sessions, roles, and pipelines with `protoagent`, but agents running inside those sessions receive no structured knowledge about `protoagent`'s schemas or workflow:

- `protoagent` has no built-in schema/docs command (`docs`), no CLI wrapper for roles (`role ls|save|rm`, even though `Request::RoleSave` and `Request::RoleDelete` already exist in the daemon), and no embedded agent skill.
- Only `PROTOAGENT_SESSION` and `PROTOAGENT_HOME` are injected into spawned sessions (`crates/daemon/src/manager/spawn.rs`).
- When a user asks an agent in TUI or Feed mode *"create a protoagent pipeline using roles X and Y"*, the agent guesses TOML/JSON shapes and, after writing `.protoagent/pipelines/*.toml`, the UI does not refresh until its fallback safety reload.

**Goal:** Inside an active session of any project (in both **TUI** and **Feed/headless** modes, locally or over remote SSH fleet nodes), let the user ask their agent to create or edit `protoagent` pipelines, roles, step scripts, or use `protoagent` CLI features—and have the agent produce validated config that immediately appears in the UI, without silently touching the user's home agent configs.

---

## 2. Design Principles & Non-Goals

1. **Zero silent writes outside `$PROTOAGENT_HOME`.**
   `protoagent` must **never** automatically create, edit, or delete files under `~/.claude/`, `~/.gemini/`, `~/.codex/`, or `~/.agents/`. All auto-materialized runtime assets live strictly inside `$PROTOAGENT_HOME/runtime/`. Installing into external agent directories is strictly explicit opt-in (`protoagent skill install` or an explicit UI button).
2. **Approach C — one umbrella `protoagent` skill + self-documenting CLI.**
   Ship a single compact `SKILL.md` (progressive disclosure: only short metadata enters the context until invoked) backed by `protoagent docs`, `protoagent role`, and `protoagent pipelines`.
   - *Rejected: `--append-system-prompt`* — burns tokens in every session, unsupported by `agy`, does not show up in the `/` autocomplete menu.
   - *Rejected: built-in MCP server* — tool schemas bloat context in every session, weakens the human/agent trust boundary (`pipeline.md` G10), and hides the clean file-edit diffs that Feed and `git diff` already render.
3. **`acceptEdits`-friendly with an explicit trust boundary.**
   Editing `.protoagent/pipelines/*.toml` and `.protoagent/steps/*.sh` flows naturally under `acceptEdits`. Safe read-only commands (`protoagent docs`, `protoagent pipelines`, `protoagent role ls`) are listed in `SKILL.md` frontmatter `allowed-tools`. Mutations (`role save`, `run --trust`) stay gated, and `SKILL.md` explicitly forbids running `protoagent run ... --trust` without the user's direct request.
4. **Unified TUI + Feed + remote SSH fleet support.**
   Session injection happens in `build_command` (`crates/daemon/src/manager/spawn.rs`), shared by TUI and headless Feed. Client-side Feed expansion avoids local client filesystem paths so remote nodes work identically.
5. **CLI stays SQLite-free.**
   All new code in `crates/core` used by `protoagent-cli` must compile cleanly under `cargo clippy -p protoagent-core --no-default-features`.
6. **English only** for code, comments, embedded `SKILL.md`, `protoagent docs` output, and docs (`CLAUDE.md`).

**Non-goals:**
- Automatic installation into `~/.claude/`, `~/.gemini/`, `~/.codex/`, or `~/.agents/`.
- A built-in MCP server.
- Conditionals/DAGs or new TOML fields in pipeline specs.
- Changing auxiliary helper invocations in `crates/core/src/summary.rs`.

---

## 3. Verified Agent Capabilities (Live Probes 2026-12-20)

Probed against installed `claude` (2.1.310) and `agy` binaries before writing this plan:

| Agent | Per-session injection without touching `$HOME` | Findings |
|---|---|---|
| **Claude Code** (TUI + Feed) | `--plugin-dir <dir>` | Tested live with `-p --input-format stream-json --output-format stream-json --verbose --replay-user-messages --include-partial-messages --permission-prompt-tool stdio --plugin-dir /tmp/...`: loads `.claude-plugin/plugin.json` + `skills/protoagent/SKILL.md` with zero writes to `~/.claude/`. `initialize.commands` returns `{"name": "protoagent:protoagent", "description": "(protoagent) ...", "argumentHint": "", "aliases": ["protoagent"]}`. |
| **Antigravity CLI (`agy`)** (TUI + Feed) | None for skill registration (`--add-dir` does **not** load skills) | No `--plugin-dir` or `--append-system-prompt`. Tested live: `agy --input-format stream-json --output-format stream-json --add-dir /tmp/...` emits `init` with keys `["cwd", "tools", "permission_mode"]` only (no `skills` or `slash_commands`, though `crates/core/src/feed/agy.rs` already parses them). Global skills live in `~/.gemini/config/skills/` (per `agy-customizations`). Dual-manifest plugin directory (`plugin.json` with `"version"` + `.claude-plugin/plugin.json` + `skills/protoagent/SKILL.md`) passes `agy plugin validate --strict --json` with `skills: 1`, 0 errors, 0 warnings. |
| **Codex / OpenCode** (TUI) | None | Opt-in via `protoagent skill install` or explicit `protoagent docs` calls. |

**Repo discrepancies found during verification:**
- `crates/core/src/project.rs::scan_claude_context` scans `~/.gemini/antigravity-cli`, missing `~/.gemini/config`.
- `crates/core/src/project_config/scan.rs::scan_user_skills` scans `~/.gemini/antigravity-cli/skills` and `~/.gemini/antigravity-cli/builtin/skills`, missing `~/.gemini/config/skills`.
- `crates/ui/src/views/feed/init.rs::commands` reads only `c["name"]` and ignores `aliases`, so Claude's plugin skill currently renders as `/protoagent:protoagent` instead of `/protoagent`.

---

## 4. Architecture Overview

Three small layers reuse existing `protoagent` boundaries:

1. **CLI foundation (`crates/core`, `crates/cli`, `crates/daemon`):**
   - `protoagent docs [topic]` — authoritative compact reference baked into the binary.
   - `protoagent role ls|save|rm` — CLI wrapper over existing daemon RPCs (`Project`, `RoleSave`, `RoleDelete`).
   - `protoagent pipelines` — existing validator, plus daemon-side `projects_changed()` so the UI reflects new/edited pipelines immediately.
   - `protoagent skill print|path|status|install|uninstall` — inspect and explicitly manage opt-in installation for agents without `--plugin-dir`.
2. **Single embedded dual-manifest plugin bundle (`$PROTOAGENT_HOME/runtime/plugin/`):**
   - Valid simultaneously for `claude --plugin-dir` and `agy plugin install` / `agy plugin validate --strict`.
   - Materialized atomically and idempotently under `$PROTOAGENT_HOME/runtime/plugin/` using a `.version` marker.
3. **Agent-appropriate delivery:**
   - **Claude (TUI + Feed):** per-session `--plugin-dir $PROTOAGENT_HOME/runtime/plugin` (zero-touch, works on local and remote nodes).
   - **Agy (Feed):** zero-touch `/protoagent` entry in the `protoagent-ui` composer with client-side prompt expansion referencing `protoagent skill print` / `protoagent docs`, plus `--add-dir $PROTOAGENT_HOME/runtime/plugin` for read access if reading files locally.
   - **Agy (TUI & free-form requests):** explicit opt-in via `protoagent skill install --agent agy` (or an explicit button in the UI) delegating to `agy plugin install <path>` / `agy plugin uninstall protoagent`.

### Capability Matrix

| Scenario | Claude | Agy (no opt-in) | Agy (after explicit `agy plugin install`) |
|---|---|---|---|
| **TUI:** free-form *"create a protoagent pipeline..."* | Works out of the box (`--plugin-dir`) | Only if user mentions `protoagent docs` | Works out of the box |
| **Feed:** free-form *"create a protoagent pipeline..."* | Works out of the box (`--plugin-dir`) | Use `/protoagent ...` (composer expansion) | Works out of the box |
| **Feed:** `/protoagent ...` from `/` autocomplete | Works out of the box (native + `aliases` fix) | Works out of the box (UI composer) | Works out of the box |
| Writes to `~/.claude/` or `~/.gemini/` without asking | Never | Never | Only on explicit user action via `agy plugin install` |

---

## 5. Phased Implementation Plan

### Phase 1: Embedded Skill, Docs & Plugin Bundle (`crates/core`)

- Add `crates/core/src/skill.rs` and export `pub mod skill;` from `crates/core/src/lib.rs` (node-side, zero `client` dependency, zero `sqlite` dependency).
- Keep static Markdown assets under `crates/core/assets/skill/` embedded via `include_str!`:
  - `SKILL.md` (~80–120 lines, English only)
  - Optional split docs files for `protoagent docs <topic>` (or `const` blocks in `skill.rs`)
- Bundle layout written to `runtime_plugin_dir(home)` = `<home>/runtime/plugin`:
  ```text
  $PROTOAGENT_HOME/runtime/plugin/
  ├── plugin.json                  # {"name":"protoagent","version":"<CARGO_PKG_VERSION>"}
  ├── .claude-plugin/plugin.json   # {"name":"protoagent","version":"<CARGO_PKG_VERSION>","description":"..."}
  ├── skills/protoagent/SKILL.md   # single umbrella skill
  └── .version                     # package version + content hash for idempotent sync
  ```
- **Contents of `SKILL.md`:**
  - Frontmatter:
    - `name: protoagent`
    - `description`: concise trigger covering creating/editing `protoagent` pipelines, roles, step scripts, agent profiles, and using `protoagent` CLI commands.
    - `allowed-tools: Bash(protoagent docs:*), Bash(protoagent pipelines:*), Bash(protoagent role ls:*)`
  - Core reference:
    - `.protoagent/` layout and `.gitignore` (what to commit: `project.json`, `roles.json`, `pipelines/`, `steps/`, `agents.d/`; what stays local: `assignments/`, `runs/`, `worktrees/`).
    - `pipelines/<name>.toml` schema: `name`, `description`, `worktree`, `max_minutes`, `[[step]]` (`id` matching `[a-z0-9-]+`, exactly one of `role` / `agent` / `run` / `gate`, `timeout`, `on_fail` referencing only earlier steps, `max_attempts`, `headless` for Claude/Agy).
    - Prompt substitutions (`{task}`, `{handoff}`, `{feedback}`, `{run_dir}`), `protoagent handoff` contract, idempotent `run` steps, and `agy` note (`--mode auto` or `--dangerously-skip-permissions` so `agy` can invoke `protoagent handoff`).
    - Compact `roles.json` / `protoagent role` summary.
  - Mandatory 5-step workflow:
    1. Check for `.protoagent/` (offer or run `protoagent init` if missing).
    2. Inspect existing roles (`protoagent role ls --json`); add or update needed roles via `protoagent role save`.
    3. Write `.protoagent/pipelines/<name>.toml` (and idempotent `.protoagent/steps/*.sh` scripts if needed).
    4. Run `protoagent pipelines` and fix any validation errors.
    5. Summarize the step graph and print `protoagent run <name> "<task>" --trust`; **do not** run `--trust` without explicit user confirmation.
  - Pointer to `protoagent docs <topic>` for deeper topics (`overview`, `pipelines`, `roles`, `profiles`, `cli`).
- **Functions in `crates/core/src/skill.rs`:**
  - `pub fn skill_md() -> &'static str`
  - `pub fn docs_topics() -> &'static [&'static str]`
  - `pub fn docs_text(topic: Option<&str>) -> Option<&'static str>` (`overview` default; `pipelines`, `roles`, `profiles`, `cli`)
  - `pub fn runtime_plugin_dir(home: &Path) -> PathBuf`
  - `pub fn sync_runtime_plugin(home: &Path) -> anyhow::Result<PathBuf>` (compares `.version`, writes files atomically via `crate::paths::atomic_write`, skips writes when already current)
  - `pub fn managed_skill_text() -> String` (prepends `<!-- generated-by: protoagent -->` marker for opt-in standalone `SKILL.md` installs)
  - `pub fn is_managed_skill(text: &str) -> bool`
- **CI drift-guard tests (`crates/core/tests/skill.rs`):**
  - Parse every TOML pipeline example extracted from `SKILL.md` and `docs_text(Some("pipelines"))` with `pipeline::spec::parse` (against the example roles).
  - Deserialize the JSON role example with `serde_json::from_str::<roles::Role>`.
  - Test `sync_runtime_plugin` in a temp dir: creates all expected files, both `plugin.json` manifests are valid JSON containing `"version"`, second call is a no-op, stale `.version` triggers refresh.
  - Verify `protoagent-core --no-default-features` compiles cleanly.

### Phase 2: CLI Commands & Immediate UI Refresh (`crates/cli`, `crates/daemon`)

No new wire protocol `Request` variants are required: `Request::Project`, `Request::RoleSave`, `Request::RoleDelete`, and `Request::Pipelines` already exist in `crates/protocol/src/lib.rs`, and `role_save` / `role_delete` / `project` already exist in `crates/core/src/client/daemon.rs`.

- **`protoagent docs [topic]` (`crates/cli/src/main.rs`):**
  - Local command (no daemon spawn, excluded from `--node` like `Init`/`Notify`).
  - Prints `overview` when omitted, or the requested topic. Unknown topic exits 1 with available topics on stderr.
- **`protoagent role <ls|save|rm>` (`crates/cli/src/main.rs`):**
  - Supports global `--workdir` and `--node`.
  - `role ls [--json]` — reads roles via `core::client::daemon::project(&mut conn, &wd, false)?.roles`.
  - `role save --name <name> --agent <agent> [--id <id>] [--prompt <text>] [--arg <v> ...] [--worktree] [--mem-max <limit>] [--update] [--json-stdin]` — validates `roles::mem_ok`, rejects duplicate `name` when `--id` is omitted unless `--update` is passed (because `roles::save` keys on `id`), calls `core::client::daemon::role_save`, prints JSON `{"id", "name"}`.
  - `role rm <id|name>` — looks up the role by `id` or `name` (errors on ambiguity or missing), calls `core::client::daemon::role_delete`.
  - `RoleSave` / `RoleDelete` in `crates/daemon/src/server/dispatch.rs` already call `manager.reg.projects_changed()`, so the UI refreshes immediately.
- **Immediate UI refresh on `Request::Pipelines` (`crates/daemon/src/server/dispatch.rs`, `crates/daemon/src/pipelines/mod.rs`):**
  - Track a lightweight `(mtime, size)` or serialized hash of `.protoagent/pipelines/` (or call `manager.reg.projects_changed()` when the parsed result changed from the last check) inside `pipelines()`. When an agent validates a newly written TOML via `protoagent pipelines`, the UI displays it right away instead of waiting for the 30 s safety reload.
- **`protoagent skill <print|path|status|install|uninstall>` (`crates/cli/src/main.rs`):**
  - `skill print` — prints `skill_md()`.
  - `skill path` — calls `sync_runtime_plugin(&home)` and prints the path.
  - `skill status [--json]` — reports status per agent: `claude` (`session-injected via --plugin-dir`), `agy` (checks `agy plugin list --json` for `protoagent`), `codex` / `claude-global` (checks marker-managed `SKILL.md` presence).
  - `skill install --agent <agy|codex|claude>` (explicit opt-in only, never auto-invoked):
    - `agy`: materializes runtime plugin, checks `agy` exists on `PATH`, runs `agy plugin install <path>`.
    - `codex` / `claude`: writes `managed_skill_text()` to the agent's user-level `skills/protoagent/SKILL.md`; refuses to overwrite an existing file lacking the `generated-by: protoagent` marker.
  - `skill uninstall --agent <agy|codex|claude>`:
    - `agy`: runs `agy plugin uninstall protoagent`.
    - `codex` / `claude`: removes the file only if `is_managed_skill` is true (never deletes unmanaged user files).
- **CLI integration tests (`crates/cli/tests/cli.rs`):**
  - Cover `docs` (default, valid topic, unknown topic exit 1), `role ls` / `save` / duplicate-name rejection / `--update` / `rm`, and `skill print` / `path` / `status`.

### Phase 3: Per-Session Wiring in Daemon (`crates/protocol`, `crates/core`, `crates/daemon`)

- Add capability flag to `AgentCaps` in `crates/protocol/src/agent.rs`:
  - `supports_plugin_dir: bool` (`true` for `CLAUDE_CAPS`, `false` for all others).
  - Reuse existing `pipeline_add_dir` (or add a dedicated `skill_add_dir: bool` if semantics diverge) for `agy`'s read-only `--add-dir <runtime/plugin>`.
- Note: check `scripts/arch-check.sh` and `crates/protocol/src/agent.rs` tests after adding the field.
- In `Manager::new` (`crates/daemon/src/manager/mod.rs`), call `protoagent_core::skill::sync_runtime_plugin(&home)` best-effort: log a `dwarn!` on error and never fail daemon startup.
- In `build_command` (`crates/daemon/src/manager/spawn.rs`):
  - Add `plugin_dir: Option<&Path>` parameter (pass `None` in existing pure unit tests and add dedicated unit tests for `Some(dir)`).
  - Apply **only to user sessions** (`assignment.is_some_and(|a| a.run.is_empty()) || assignment.is_none()`) by default (see §8 Open Decisions):
    - If `kind.caps().supports_plugin_dir`: append `--plugin-dir <shell_quote(dir)>` **after** `cmd_suffix_for(...)` so variadic flags never precede Claude's positional prompt (or verify both orderings live; see §6).
    - Else if `kind == AgentKind::Agy` (read-only access so Feed expansion can read `SKILL.md` without permission prompts, while writing zero files to `~/.gemini/`): append `--add-dir <shell_quote(dir)>`.
  - Confirm `crates/core/src/summary.rs` bypasses `build_command` and remains untouched.

### Phase 4: Feed Composer, Skill Discovery & Opt-in UI (`crates/core`, `crates/ui`)

- **Collapse `protoagent:protoagent` → `protoagent` (`crates/ui/src/views/feed/init.rs`):**
  - In `commands(init: &Value)`: when `c["name"]` is `<ns>:<name>` and `c["aliases"]` contains `<name>`, prefer `<name>` if not already present (add a unit test in `crates/ui/src/views/feed/mod.rs`).
- **Scan `~/.gemini/config/` for global `agy` skills:**
  - `crates/core/src/project.rs::scan_claude_context`: include `home_p.join(".gemini").join("config")`.
  - `crates/core/src/project_config/scan.rs::scan_user_skills`: include `home.join(".gemini/config/skills")` alongside existing `antigravity-cli/skills` paths.
- **Zero-touch `/protoagent` in Feed composer (`crates/ui/src/views/feed/composer.rs`):**
  - In `candidates()`: when `pane.commands` and `feed_cmds` are empty (e.g., `agy`, whose `init` does not yet emit `skills`), include skills/commands from `ProjectSnapshot.commands`.
  - Always ensure a fallback `SlashCmd { name: "protoagent", description: "Create or manage protoagent pipelines and roles", argument_hint: "[request]" }` exists if no command named `protoagent` (or `protoagent:protoagent`) is already present.
- **Client-side `/protoagent` expansion for agents without native skill loading (`crates/ui/src/app/term/feed_compose.rs`):**
  - In `TermMsg::FeedSend(session)`: if the trimmed draft starts with standalone token `/protoagent` (exact `"/protoagent"` or `"/protoagent <rest>"`) **and** the session did not natively advertise `protoagent` (nor `protoagent:protoagent`) in `t.commands` / `feed.slash_commands`:
    - Expand `send_text` to a short instruction referencing CLI commands rather than a local filesystem path (works identically locally and on remote SSH nodes):
      ```text
      Run `protoagent skill print` (and `protoagent docs <topic>` as needed) and follow it for this request:

      <rest>
      ```
    - Pass the **expanded `send_text`** (not the raw draft) as `queued_label`—or update `echoed()` matching—so `t.queued` clears cleanly when the agent echoes `Item::User`.
  - For Claude (native `--plugin-dir`), send `/protoagent ...` untouched.
- **Optional opt-in UI controls (separate follow-up commit inside Phase 4 or PR 2):**
  - Add a compact "Built-in skill" row in the Node `Agents` tab (`crates/ui/src/views/fleet/agents.rs`) for `claude` (*Active per-session via `--plugin-dir`*) and `agy` (*Installed / Not installed* + explicit **Install plugin** / **Uninstall** buttons invoking `agy plugin install <runtime/plugin>` / `agy plugin uninstall protoagent` on the target node).
  - Optional *"New with agent"* button on the Pipelines screen opening a session with an initial prompt referencing `protoagent skill print` / `protoagent docs`.
  - Per `CLAUDE.md`, if any UI change alters snapshot baselines, delete the affected PNGs under `crates/ui/tests/snapshots/`, re-record them, and inspect them visually before committing.

### Phase 5: Documentation Updates (Same PR as Code)

Update the authoritative component docs when implementing:
- `docs/components/cli.md` — `docs`, `role`, `skill` commands.
- `docs/components/core.md` — `skill.rs`, `~/.gemini/config/` scan paths.
- `docs/components/daemon.md` — `sync_runtime_plugin`, `--plugin-dir` / `--add-dir` wiring, `projects_changed()` on `Pipelines`.
- `docs/components/pipeline.md` — brief note on authoring pipelines via the `protoagent` skill and `protoagent docs`.
- `docs/components/ui.md` — `init.rs` alias handling, composer fallback `/protoagent` expansion, Node `Agents` opt-in control (if added).

---

## 6. Pitfalls & Edge Cases

1. **Claude flag ordering (`pipeline.md` §12 #6):** variadic flags (`--add-dir`, and potentially `--plugin-dir`) placed before Claude's positional prompt break argument parsing. Append `--plugin-dir <dir>` **after** `cmd_suffix_for(...)`, and verify live with a positional prompt.
2. **`FeedSend` `t.queued` mismatch:** `echoed(&f.feed().items, q, *at)` in `feed_compose.rs` compares the queued label against echoed `Item::User`. If `/protoagent` is expanded on send while `queued_label` keeps the unexpanded draft, the queued pill never clears.
3. **Remote SSH fleet nodes:** a client-local `$PROTOAGENT_HOME/runtime/plugin/...` path may not exist on a remote node. Expanding `/protoagent` to reference `protoagent skill print` / `protoagent docs` avoids client-path coupling entirely.
4. **Duplicate role names in `protoagent role save`:** `core::roles::save` matches existing entries only by `id` (`crates/core/src/roles.rs`). The CLI must check for an existing role with the same `name` when `--id` is omitted and require `--update` or `--id`.
5. **No-sqlite CLI build:** `crates/core/src/skill.rs` must not touch `rusqlite` or anything gated on `#[cfg(feature = "sqlite")]`.
6. **Missing `agy` or unmanaged `SKILL.md`:** `skill install/uninstall` must fail loudly if `agy` is absent on `PATH`, and must never overwrite or delete a user-authored `SKILL.md` that lacks the `<!-- generated-by: protoagent -->` marker.
7. **Architecture check:** run `./scripts/arch-check.sh` alongside tests; keep node-side modules free of `core::client` imports (`crates/core/src/lib.rs`).

---

## 7. Verification Plan

1. **Full CI suite:**
   ```sh
   ./scripts/ci.sh
   ```
   (Covers `fmt`, `arch-check`, build, `clippy --all-targets -D warnings`, `cargo test --workspace`, `protoagent-core --no-default-features`, `cargo test -p protoagent-cli`, and heavy invariants.)
2. **Validate generated plugin bundle with `agy`:**
   ```sh
   agy plugin validate "$(protoagent skill path)" --strict --json
   ```
   Expect: 0 errors, 0 warnings, `"skills": 1`.
3. **Live Claude check (TUI + Feed):**
   - Confirm `~/.claude/` has no new files written by `protoagent`.
   - Confirm `initialize.commands` contains `protoagent` and Feed `/` autocomplete shows `/protoagent` (not `/protoagent:protoagent`).
   - Verify launching Claude with a positional prompt **and** `--plugin-dir` parses the prompt properly.
   - In a temp project, ask *"create a protoagent pipeline with roles planner and coder"*: confirm roles are saved via `protoagent role save`, `.protoagent/pipelines/*.toml` is written, `protoagent pipelines` validates cleanly, and the pipeline appears in the UI immediately.
4. **Live Agy check (TUI + Feed):**
   - **Without opt-in:** confirm `~/.gemini/` is untouched; in Feed, send `/protoagent create a pipeline...`, verify expansion runs `protoagent skill print` / `docs`, the queued pill clears after echo, and the pipeline validates.
   - **With explicit `protoagent skill install --agent agy`:** confirm `agy plugin list --json` lists `protoagent`, free-form TUI/Feed requests trigger the skill without `/protoagent`, and `protoagent skill uninstall --agent agy` cleanly removes it.
5. **Remote SSH node check (if available):** confirm the remote `protoagentd` materializes its own `$PROTOAGENT_HOME/runtime/plugin` and Feed `/protoagent` expansion works without relying on local client paths.

---

## 8. Open Decisions

1. **Step sessions (`!a.run.is_empty()`):** default plan injects `--plugin-dir` / `--add-dir` into **user sessions only**, keeping pipeline step sessions minimal (`retro` steps can still run `protoagent docs`). Revisit if step sessions benefit from the full skill.
2. **UI opt-in placement:** confirm whether the optional `agy` Install/Uninstall button belongs solely on the Node `Agents` tab (`crates/ui/src/views/fleet/agents.rs`), or also in the empty state of the Pipelines screen.
