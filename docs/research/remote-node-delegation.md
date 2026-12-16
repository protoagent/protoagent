# Task delegation and launching subagents on another node

## Goal

Allow an agent working in one `protoagent` session (e.g. on a laptop) to natively delegate a task/plan to another connected `protoagent` node (e.g. a powerful Linux server): spawn a headless session there, pass a prompt/plan, track status, and retrieve the final result.

## What already exists in the codebase

- `crates/protocol` — wire protocol v2 (`Request` / `Response`) and client.
- `crates/core/src/client/` — `nodes.rs` (`nodes.json`), `tunnel.rs` (SSH tunnel), `daemon.rs`, `moves.rs`.
- `crates/daemon` — `hub.rs`, `manager/spawn.rs` (spawning headless sessions), `turn.rs` (`busy` / `idle` / `waiting` state), `server/dispatch.rs`.
- `crates/cli` — `protoagent` CLI client.
- `crates/core/src/feed.rs` — headless session stream parser.

## Interfaces (two complementary layers)

### 1. CLI command `protoagent delegate` (base layer)

Works from any agent capable of running terminal commands, as well as from scripts and pipelines:

```sh
protoagent delegate \
  --node <node-name> \
  --project <path-or-key> \
  --agent <claude|agy|opencode> \
  --prompt-file <path/to/plan.md> \
  [--worktree <branch>] \
  [--wait] \
  [--json]
```

Behavior:
- Connects to the target node via existing `crates/core/src/client/` (`nodes.json` + SSH tunnel if needed).
- Creates a headless session (`CreateSession` / `spawn`) in the specified project (optionally in a new git worktree).
- Sends the initial prompt (from `--prompt` or `--prompt-file` / stdin).
- Without `--wait`: immediately prints `session_id` (and JSON with `--json`).
- With `--wait`: subscribes to session events (`turn.rs` / `feed`), waits for transition to `idle` or exit, and outputs the agent's final response and exit code.

Helper subcommands:
- `protoagent nodes` — list of connected nodes, their status, and projects.
- `protoagent status --node <node> --session <id>` — current session state (`busy` / `idle` / `waiting`), latest summary/response.
- `protoagent send --node <node> --session <id> --prompt ...` — send a follow-up message/clarification to a remote session.

### 2. Built-in MCP server `protoagent mcp` (native layer for agents)

A lightweight stdio MCP server inside `crates/cli` (`protoagent mcp` subcommand) that can be automatically wired into headless sessions (`agy`, `claude`, `codex`):

MCP tools:
- `list_nodes()` — list available nodes, projects, and supported agents.
- `spawn_remote_session(node, project, agent, prompt, worktree?)` — launches a remote session and returns `{ node, session_id }`.
- `get_session_status(node, session_id)` — turn status (`busy` / `idle` / `waiting`), step count, latest response or permission request.
- `send_to_session(node, session_id, message)` — send a follow-up/clarification to the session.
- `wait_session(node, session_id, timeout_sec?)` — wait for the current turn to finish and return the final response text.

### 3. UI display (`crates/ui`)

- A delegated session immediately appears on the target node in the session list and opens in normal `feed` mode.
- Optional: `parent_session: Option<(NodeId, SessionKey)>` metadata in `SessionInfo` so the UI can show a "delegated from session X" link and jump between parent and child sessions in one click.

## Phased implementation plan

1. **Phase 1 — CLI (`crates/cli`)**:
   - Implement `protoagent nodes`, `protoagent delegate`, `protoagent status`, `protoagent send` on top of `crates/core/src/client/`.
   - Support `--prompt-file` / stdin (so long plans can be passed without escaping issues) and `--json`.
2. **Phase 2 — Protocol and metadata (`crates/protocol`, `crates/daemon`)**:
   - If needed, add an optional `parent: Option<SessionRef>` field to session creation and `SessionInfo`.
   - Ensure `wait` accurately tracks turn completion (`turn.rs`) and returns the final `Item::Text` from `feed`.
3. **Phase 3 — MCP server (`crates/cli`)**:
   - Add the `protoagent mcp` subcommand (JSON-RPC 2.0 over stdio) on top of the same client functions as the CLI.
   - Add an auto-attach MCP server option to agent profiles (`crates/core/src/profiles.rs`).
4. **Phase 4 — UI (`crates/ui`)**:
   - Show a badge/link to the parent/child delegated session in `feed` and the inspector.

## Validation

- Unit tests for CLI argument parsing and MCP JSON-RPC framing.
- Integration test with a local `protoagentd`: `delegate --wait` → verify session creation, prompt delivery, and response retrieval.
- Checks:
  ```sh
  cargo fmt --check
  cargo clippy --all-targets --all-features
  cargo test --workspace
  ```
