# Project Map (for Agents and Humans)

Entry point: read this file, then [`ARCHITECTURE.md`](ARCHITECTURE.md) (development rules).
Beyond that, open only the document and files needed for your task.
Docs in `docs/` are authoritative over the code: if you change behavior, update the doc in the same PR.

## What It Is

A native application (Rust, Linux + macOS) for managing CLI agent sessions (Claude Code,
opencode): the daemon owns PTY sessions, and clients (iced window, CLI) are views over a unix socket.
On top of that sit step pipelines (agent → check → human decision) and the "factory" plan (ticket → PR → merge).

## Crates

| Crate | Binary | Role | Doc |
|---|---|---|---|
| `crates/protocol` | — | wire protocol v2: framing, `enum Request`, `events` (`CanonicalEnvelope`), blocking client | `components/protocol.md` |
| `crates/core` | — | stores, profiles, session id detection, extraction, budgets, pipelines (pure logic), GitHub, daemon/node client | `components/core.md` |
| `crates/daemon` | `protoagentd` | session supervisor: PTY, registry, reaper/watchdog, server, pipeline engine | `components/daemon.md` |
| `crates/cli` | `protoagent` | clap client for scripts and terminal attach | `components/cli.md` |
| `crates/sys` | — | all OS-specific code (`linux.rs`, `macos.rs`, `sandbox.rs`) | `components/macos.md` |
| `crates/ui` | `protoagent-ui` | iced dashboard + GPU terminal | `components/ui.md`, `components/terminal.md` |

Dependency direction: `sys` ← `protocol` ← `core` ← {`daemon`, `cli`, `ui`}. Clients do not
depend on `daemon`.

## Where Code Lives

**core** (`crates/core/src/`)
- `store.rs` — assignment files, index, recents; `project.rs` — project snapshot for clients
- `agent.rs` — CLI agent families (`AgentKind`) and their domain capabilities (`AgentCaps`)
- `backend/` — static `&'static dyn AgentBackend` facade and sub-traits (`CliAdapter`, `ConversationStore`, `MoveBundle`, `TranscriptAdapter`, `HeadlessProtocol`, `HookAdapter`) per agent family (`claude`, `agy`, `codex`, `opencode`, `acp`, `generic`) plus per-agent PTY hook adapters, strict allowlists, config renderers, and redaction (`hooks`)
- `acp.rs` — minimal pre-spawn ACP profile config (`AcpProfileCfg`), unconditional defensive normalizers, and turn-level `LoadReconciler`
- `driver/` — Sans-I/O headless session driver trait (`SessionDriver`), `DriverError`, shared primitives (`common.rs`: `LineSplitter`, `RpcCorrelationTable`, `DeltaCoalescer`, `TurnFingerprinter`, `BlobSpillPolicy`), `AcpDriver` (`acp.rs`), `CodexAppServerDriver` (`codex_rpc.rs`), `PiRpcDriver` (`pi_rpc.rs`), and TDD-safe `LoopDetector` / `TurnErrorKind` classifier (`guard.rs`)
- `pricing.rs` — model pricing catalog (`PricingCatalog`, `PricingRate`), inclusive-input subtraction, and scope-aware `UsageAggregator` for canonical `TokenUsage`
- `policy.rs` — allowlist-first semantic `PermissionPolicy` / `PolicyVerdict` reusing `activity::read_only`
- `handoff.rs` — cross-agent `PortableHandoff` builder with `max_bytes` priority truncation and raw `ThoughtDelta` stripping
- `profiles.rs` — agent profiles (TOML, layers); `roles.rs` — project roles (`roles.json`); `project_config/` (`mod`, `cache`, `scan`, `edit`) — 5-category agent configuration scanner, multi-file skill bundles, reference resolver, and write-only `.env.proto` integrations
- `detect/` — agent session id detection, history and live sessions (`claude`, `agy`, `codex`, `opencode`, `live`); `extract/` (`mod`, `pty`, `transcript`, `merge`) — artifacts from output (ANSI-strip + regex + OSC 8/9/99/777/7501)
- `activity/` — Claude, `agy`, and Codex transcripts by turns and notable steps (Activity tab), plus `pricing.rs` (model token pricing estimates); `summary.rs` — session summaries
- `budgets.rs` — cgroups/prlimit; `stats.rs` — resource accounting; `time.rs`, `paths.rs`, `menu.rs`
- `pipeline/` — `spec.rs` (pipeline TOML), `run.rs` (`run.json`, step spend), `unverified.rs` (checks a step did not run), `next.rs` (pure transition
  function, parallel fan-out/fan-in), `tree.rs` (worktree content fingerprint), `trust.rs`
  (command/profile/role trust, `triggers.toml` trust), `triggers.rs` (`triggers.toml` spec), `waves.rs` (local wave queue), `cron.rs` (cron schedules), `cache.rs` (results of `cacheable` steps reused across runs), `verdict.rs` (validated review verdicts & consensus clustering),
  `preflight.rs` (pre-run profile/binary/sandbox checks), `metrics.rs`
- `github/` — `auth`, `query` (batched GraphQL + cache), `status`, `poller`, `queue` (oldest open issues / PRs of a repository), `actions` (merge, CI log), `target`
- `favicon.rs` — site icons for link rows (cache `~/.protoagent/favicons/`)
- `feed.rs` — headless session feed: stream-json lines and canonical ACP events (`feed/acp.rs`, `Feed::apply_event`, mixed-transport `Feed::apply_for`) → `Item` (messages, tool calls, permission questions, plans, elicitations, auth prompts, end of turn); single function for live stream and re-read log
- `linear.rs` — Linear issue status from artifact links, and a team's issues by workflow state (key — `LINEAR_API_KEY` in `<project>/.env.proto`)
- `client/` — `daemon.rs` (connecting to an up-to-date daemon), `nodes.rs` (`nodes.json`), `tunnel.rs` (SSH tunnel), `moves.rs` (moving a session between nodes, package upload / download)

**daemon** (`crates/daemon/src/`)
- `server.rs` — connections and requests; `server/event_loop.rs` — `tokio` Unix socket server (owned reader + prioritized two-lane writer tasks); `server/worker_pool.rs` — bounded dual-lane (`rpc-fast` / `rpc-io`) blocking RPC pool with `oneshot` replies and `RuntimeMetrics`; `server/ctl.rs` — per-session `ctl.sock` listeners (`tokio::sync::mpsc`) and `ClientRole`; `server/dispatch.rs` — control request routing by domain (sessions, fs, assignments, projects, GitHub/Linear, pipelines, moves): each handler answers its own `Request` variants and returns others; `fs.rs` — file helpers for the file browser and project picker (`read_chunk`, `list_files`, `write_fs_file`, `find_files`, `search_files`, `replace_in_files`, `git_file_diff`, `git_repo_status`, `git_revert_file`, `list_dirs`, `create_project`, …); `registry.rs` — session registry (lock order in `Registry` doc comment; `Session` lock order checked in debug via `lock_order.rs`); `turn.rs` — busy / idle / waiting: single state owner, `SessionInfo` is its projection; `hooks.rs` — agent hook JSON → `turn.rs` events; `holdout.rs` — which `holdout_dir` directories a step session may use, kept in the daemon home
- `manager/` — `mod.rs` (create/ensure/fork/stop), `spawn.rs`, `reader.rs` (sharded `out-mux-<k>` PTY/pipe readers → log/screen/hub), `watchdog.rs` (subreaper, metrics)
- `assignments.rs` — sole writer of assignment files; `pipelines/` — pipeline engine (`engine`, `workers`; `transport` — where a step runs: here or on a fleet node; `received` — steps other nodes sent here; `report` — texts a step left); `triggers.rs` — `trigger-loop`: ticket / PR / cron intake, limits, Refinery; `moves.rs` — session move (bundle, unpack); `summarizer.rs` — session summary queue
- `hub.rs` — subscriber fanout; `blobs.rs` — crash-consistent per-session `BlobStore` (`<logs_dir>/<session>.blobs/`, `512 MiB` stopped-only GC); `fs_workers.rs` — isolated `"blob-io"` thread and `"fs-callbacks"` pool with strict allowlist `FsPathPolicy`; `host_callbacks.rs` — non-blocking ACP `terminal/*` `TerminalManager` on `out-mux-<k>` (`SandboxedCommand` + `setpgid(0, 0)`, `8`-terminal cap, `4 MiB` output ring, unified `reaper`/`ExitsState` exit delivery); `channel.rs` — `SessionChannel::{DedicatedPipe, MultiplexedPeer}` transport abstraction (`2 MiB` user soft limit, `2 MiB` RPC reserve, `30 s` stall timeout; opt-in `SharedServerPool`/`SharedServerHandle` keyed by `MultiplexKey`, `"s{seq}:{id}"` JSON-RPC ID remapping, single-handshake `initialize` caching with timeout/detach retirement & serialized `initialized`, permanent root routes + 1024-entry child LRU, bounded unbound notification buffer, sole-peer or actively draining `8 MiB`/`6 MiB` backpressure with `1 s` multi-peer / `30 s` sole-peer stall eviction & `16 MiB` hard per-peer cap, off-shard `"stderr-mux"` stderr logs with retirement cleanup, `DrainingExit`, `ExitsState` crash fanout, `IDLE_SERVER_TTL = 60 s` process-group shutdown); `driver_runtime.rs` — single-owner ACP/RPC `DriverRuntime` on `out-mux-<k>`, priority-separated `DriverMailbox`, bounded pending spill FIFO, and zero-alloc redacted `WireRing`; `input.rs` — per-session input queue (`reserve_up_to`, `stalled_since`) multiplexed on the shared `input-mux` writer thread; `log.rs` — rotating log; `screen.rs` — screen mirror; `pty.rs` (PTY or headless session pipes)

**ui** (`crates/ui/src/`)
- `main.rs`, `app/` — `App::handle` by domain (`sessions` + `sessions/` (`moving` — move to another node, `spawn` — create, adopt, ensure), `nav`, `prs`, `runs`, `roles`, `runs/task` (`TaskMsg` — task composer of the Pipelines tab), `config` (`ConfigUi`/`ConfigMsg` — Config tab, skill bundles, templates, write-only `.env.proto` secrets), `fleet` + `fleet/` (`state`, `handlers` + `handlers/` (`node`, `new_session`, `projects`, `dialog`) — `FleetMsg` by dialog, `queries`, `new_project`), `files` + `files/` (`state`, `handler` — `FilesMsg`, `helpers`, `editor` + `editor/` (`tabs`, `load`, `edit`, `disk`, `view` — `EditorMsg` handlers by area) — editor tabs, preview tabs, auto-reload and Markdown preview, `diff` — line-by-line conflict and Git diff, `lsp` — optional local LSP servers, `validate` — live JSON/JSONC/TOML/YAML diagnostics and formatting, `tests`), `keys` (`KeysUi` — key table, rebinding, held modifiers) + `keys/dispatch` (keypress → action), `launch` (`LaunchUi` — agent and launch settings), `panes`, `term` + `term/` (`feed_compose`, `feed_control`, `feed_cards` — feed messages; `clipboard`, `requests`), `subscription`, `ui_state` …)
- `views/` — screens (`home`, `project` + `project/config` (Variant B `Config` tab, skill bundles, R2 entity pills) + `project/runs` (runs in the sessions table), `rail`, `files` + `files/` (`chrome`, `listing`, `menu`, `search`), `files_editor` + `files_editor/` (`tabs`, `toolbar`, `body`, `status`), `inspector/`, `prs`, `run` + `run/task` (task composer), `prompt` (`/command` and `@file` completion shared by the feed and task composers), `queue` + `queue/state` (`QueueMsg`, `QueueUi`, handler), `settings`, `fleet` + `fleet/` (`node`, `dialogs`, `new_session`, `projects`), `terminal`); `views/adapt.rs` — data → view models (no iced)
- `files_model.rs` — pure file browser model (no iced): LRU directory cache, load generations, sort/filter, multi-select, flat tree, Miller-column chain, and syntax / binary / relative Markdown path utilities
- `diff_model.rs` — pure diff model (no iced): unified/split pairing, word-level emphasis, `git diff` parsing, and line diff computation (reused by headless feed and file editor)
- `pipeline_studio.rs` — pure Pipeline Studio view model (no iced): creation presets (`1B`), step Client/Model/Role/Skill & broken-ref pills and step edits written to the TOML (`2B`), and merged parallel-audit findings with consensus filtering and triage (`3B`)
- `components/` — B4 library (StateMark, SessionRow, PrRow, PipelineGraph, `diff` — shared Unified/Split diff renderer with syntax highlighting and word-level emphasis, `markdown` + `markdown/` (`highlight`, `parse`, `render`) — GFM renderer with tables, interactive checkboxes, outline, diff blocks, SVG images, and `syntect`/`two-face` highlighting, primitives, text — labels, `fit`, `count` "N file/files")
- `theme.rs` — design-system tokens; `scroll.rs` — fractional wheel/trackpad scroll accumulator (`ScrollAccum`); `model.rs` — B4 state model; `keys_table.rs` + `keys_table/` (`action` — actions and contexts, `chord` — chords, `keymap` — active table and config) — key table
- `daemon.rs` — the only place where UI opens a connection to the daemon (`Daemon::for_node`)
- `termw.rs` + `termw/` (`metrics`, `shared`, `widget`, `gpu` + `gpu/` (`encode`, `atlas`, `pipeline`), `frame`, `boxdraw`, `input`, `color`, `prof`), `termworker.rs` — terminal; `workspace.rs` + `workspace/` (`ops` — open/move/close/layout, `persist` — ui.json) — tabs × panes; `strip.rs` — tab strip geometry (name widths, pixel scrolling on overflow); `app/windows.rs` — OS windows (main and group windows, `iced::daemon`); `arrange.rs` — group layout commands (presets, equal sizes, focus, and moving tabs)
- `views/feed/` (`mod`, `acp_cards`, `ext` — bidirectional `ExtCardRenderer` registry (`qwen/a2ui`, `vibe/review`, `_auggie/enhancePrompt`) + `FallbackExtCard` + `ExtCommand`, `items` — messages, `tool`, `permission` — question cards, `explore`, `init` — models and commands from `initialize`, `composer` — input bar, `diff`, `highlight`, `markdown`) — Claude/ACP headless session feed instead of a terminal: messages, tool calls with diffs, permission cards (Allow / Always / Deny → `AnswerPermission` / `PermissionDecision::SelectOption`), input bar, turn Stop (`interrupt` via `Control`); data comes from `TermShared::feed` (`core::feed`) over the same output stream
- `app/pr_viewer.rs` + `app/pr_viewer/` (`browse`, `review`, `agent`), `views/pr_viewer.rs` + `views/pr_viewer/` (`chrome`, `overview`, `files`, `checks`, `commits`) — built-in PR Viewer: tab `:pr:<owner>/<repo>#<n>` in `Workspace` (diff, discussion, CI, review actions); spec — `components/pr-viewer.md`
- `modal.rs` + `modal/` (`session`, `project`, `launch`) — modals: bodies per screen, role drawer, and session launch
- `persist.rs` — `ui.json`; `ids.rs` — typed keys `NodeId`/`ProjectKey`/`SessionKey`
- `examples/b4/` — component gallery

**Tests**: `crates/*/tests/`; isolation invariants — `crates/daemon/tests/inv_*.rs`; fixtures — `crates/core/tests/fixtures`.

## Docs by Topic

| Topic | Doc |
|---|---|
| Installation and quick start | `../README.md` |
| Vision, principles, specification, data formats, milestones | `PLAN.md` |
| Ideas backlog (unscheduled) | `IDEAS.md` |
| Development rules (summary) | `ARCHITECTURE.md` |
| Development workflow (tracks, skills, checks) | `WORKFLOW.md` |
| Factory (plan) | `FACTORY.md` |
| Protocol, daemon, core, CLI | `components/{protocol,daemon,core,cli}.md` |
| UI: code architecture | `components/ui.md` |
| UI: screens and spec | `ui/SPEC.md` |
| UI: design system (mandatory for code) | `ui/SYSTEM.md`, reference `ui/mockup/b4.html` (`ui/mockup/README.md`) |
| UI: iced rules, redesign decisions | `ui/REDESIGN.md` |
| Terminal and its GPU renderer | `components/terminal.md`, `components/terminal-render.md` |
| Keys | `components/keys.md` |
| Remote nodes (fleet), pipeline steps on a node | `components/fleet.md`, `ui/FLEET-DESIGN.md` |
| macOS, `sys` crate | `components/macos.md` |
| GitHub | `components/github.md`, `components/pr-viewer.md` |
| Pipelines (usage & nuances) | `PIPELINES.md` |
| Pipelines (engine internals) | `components/pipeline.md` |
| Built-in agent skill & CLI ergonomics (plan) | `components/agent-skill.md` |
| Verification, orchestration (plans) | `components/verification.md`, `components/orchestration.md` |
| Research (signals, UI, output) | `research/agent-signals.md` (signals & hooks), `research/context-permissions.md` (scoped permissions), `research/structured-output.md` (structured JSON output), `research/acp-cli-matrix.md` (ACP/RPC/hooks matrix across 13 CLIs), `research/cli-agents/{agy,auggie,cline,codex,copilot,cursor,gemini,goose,kimi,opencode,pi,qwen,vibe}.md` (per-agent deep dossiers), `research/ghostty-1.4-render.md` (GPU renderer), `research/feed-text-selection.md` (feed text selection), `research/ux-product-pass-plan.md` (unified B5 visual craft, UX polish & curated themes roadmap) |
| Research (architecture & factory) | `research/core-architecture-plan.md` (core architecture & tokio/v3/driver strengthening plan), `research/competitor-architecture-research.md` (competitor & systems-architecture benchmark research), `research/remote-node-delegation.md` (remote subagent delegation), `research/code-factory.md` (code factory & multi-agent workflows), `research/scalability-and-extensibility-audit.md` (extensibility, scalability & perf audit), `research/protocol-v3-feature-plan.md` (Protocol v3 Option 1 implementation plan), `research/acp-integration-plan.md` (13-agent ACP & RPC integration plan) |

## Commands

```sh
./scripts/arch-check.sh              # architectural invariants (no Rust build)
./scripts/ci.sh                      # fmt, arch-check, build, clippy -D warnings, test, build without sqlite, heavy invariants
cargo test --workspace               # quick run (heavy invariants #[ignore])
./scripts/ci-linux.sh                # same steps on Linux in Docker (from macOS)
scripts/ui-shots.sh --out /tmp/a     # screen screenshots; --compare /tmp/a — pixel diff
./scripts/install.sh                 # release build and install
cargo machete --with-metadata        # unused dependencies (deps-audit.yml weekly)
cargo deny check                     # licenses, advisories, duplicate versions, sources (deny.toml; needs network)
```

`cargo machete --with-metadata` and `cargo deny check` are not part of pull-request CI: advisory checks pull the RustSec
database from the network, and a new advisory would break unrelated PRs without code changes. Both run weekly (Monday
06:00 UTC) and on manual dispatch via `.github/workflows/deps-audit.yml`, or manually (`cargo install cargo-machete --locked`,
`cargo install cargo-deny --locked`).

GitHub Actions (`.github/workflows/ci.yml`) runs `fmt`, `arch-check`, `clippy --all-targets`, `cargo nextest run --workspace` + `cargo test --workspace --doc`, as well as clippy `protoagent-core --no-default-features` and `cargo nextest run -p protoagent-cli` (build without `sqlite`) on Linux (with `mold` when `cc -fuse-ld=mold` succeeds) and macOS (`CARGO_INCREMENTAL=0` on both).
