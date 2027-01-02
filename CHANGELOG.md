# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.8.32] - 2027-01-02

### Highlights
- **Full 13-agent ACP, Codex App-Server, Pi RPC & PTY hook ecosystem:** single-owner ACP driver runtime and deadlock-free pipe channel ([#963](https://github.com/protoagent/protoagent/pull/963)), crash-consistent `BlobStore` and split async I/O pools with `WireRing` ([#972](https://github.com/protoagent/protoagent/pull/972)), First-Class ACP profiles and `NeedItem` inbox ([#989](https://github.com/protoagent/protoagent/pull/989)), Sans-I/O `CodexAppServerDriver` ([#995](https://github.com/protoagent/protoagent/pull/995)), non-blocking ACP terminal host callbacks ([#1000](https://github.com/protoagent/protoagent/pull/1000)), Generic ACP built-in profiles and `MoveSession` `PortableHandoff` fallback ([#1003](https://github.com/protoagent/protoagent/pull/1003)), opt-in `MultiplexedPeer` shared servers ([#1004](https://github.com/protoagent/protoagent/pull/1004)), `PiRpcDriver` with rich `ExtCardRenderer` widgets ([#1005](https://github.com/protoagent/protoagent/pull/1005)), and PTY `HookAdapter`s for Gemini, Qwen, Kimi, Cursor, Vibe, and Codex ([#1006](https://github.com/protoagent/protoagent/pull/1006)).
- **Daemon `tokio` network edge & hot-path I/O overhaul:** replace the legacy `mio` event loop with a prioritized two-lane `tokio` Unix socket server and stable `Health::runtime` metrics ([#1007](https://github.com/protoagent/protoagent/pull/1007), [#1014](https://github.com/protoagent/protoagent/pull/1014)), eliminate hot-path `fsync`s, decouple `Registry::persist()` from `projects_changed()`, debounce turn-end persistence, and flush logs and wire rings cleanly on `SIGTERM` ([#1017](https://github.com/protoagent/protoagent/pull/1017)).
- **AI pipeline governors, `TurnErrorKind` reactions & local wave queue:** add `local_waves` triggers and `protoagent queue` CLI with `waiting` status ([#999](https://github.com/protoagent/protoagent/pull/999), [#1010](https://github.com/protoagent/protoagent/pull/1010)), plus `max_concurrent_agents`, `required_mcp_transports`, portable `model_intent`/`effort`, `TurnErrorKind` recovery reactions, `PortableHandoff`, and verdict `deliverables` ([#1002](https://github.com/protoagent/protoagent/pull/1002)).
- **UI polish, unified macOS titlebar & offline fleet parking:** Calm ACP feed cards ([#977](https://github.com/protoagent/protoagent/pull/977)), unified macOS header with traffic lights and double-click zoom ([#976](https://github.com/protoagent/protoagent/pull/976), [#978](https://github.com/protoagent/protoagent/pull/978)), offline fleet node/tab parking with manual reconnect ([#982](https://github.com/protoagent/protoagent/pull/982)–[#984](https://github.com/protoagent/protoagent/pull/984)), unique tab icons, PR viewer zoom, configurable `close_session`, and fractional wheel scrolling ([#965](https://github.com/protoagent/protoagent/pull/965), [#966](https://github.com/protoagent/protoagent/pull/966), [#971](https://github.com/protoagent/protoagent/pull/971), [#986](https://github.com/protoagent/protoagent/pull/986), [#988](https://github.com/protoagent/protoagent/pull/988)).

### Upgrade Notes
- Restart your local daemon (`protoagent daemon --restart`) and update remote SSH nodes (`curl -fsSL https://protoagent.app/install.sh | sh -s -- --node`) to pick up the `tokio` Unix server and `Health::runtime` metrics (`#1014`), hot-path `fsync` and `SIGTERM` flush improvements (`#1017`), `Request::FlushWireRing` (`#972`), ACP/Codex/Pi/multiplexed drivers (`#963`, `#995`, `#1000`, `#1003`–`#1005`), PTY hook adapters (`#1006`), and AI pipeline governors (`#1002`).

### Added
- **ACP runtime & I/O foundation:** single-owner `DriverRuntime` and deadlock-free pipe channel ([#963](https://github.com/protoagent/protoagent/pull/963)); crash-consistent `BlobStore`, split `blob-io`/`fs-callbacks` pools, redacted `WireRing`, and `Request::FlushWireRing` ([#972](https://github.com/protoagent/protoagent/pull/972)); non-blocking ACP terminal host callbacks ([#1000](https://github.com/protoagent/protoagent/pull/1000)); opt-in `MultiplexedPeer` `SharedServerHandle` for shared ACP/RPC servers ([#1004](https://github.com/protoagent/protoagent/pull/1004)).
- **Agent drivers, profiles & hooks:** First-Class ACP profiles, feed strategy, `NeedItem` inbox, and preflight checks ([#989](https://github.com/protoagent/protoagent/pull/989)); Sans-I/O `CodexAppServerDriver` ([#927](https://github.com/protoagent/protoagent/issues/927), [#995](https://github.com/protoagent/protoagent/pull/995)); Generic ACP built-in profiles (`cline`, `vibe`, `goose`, `copilot`, `auggie`, `qwen`) and `MoveSession` `PortableHandoff` fallback ([#1003](https://github.com/protoagent/protoagent/pull/1003)); `PiRpcDriver` and rich `ExtCardRenderer` widgets (`qwen/a2ui`, `vibe/review`, `_auggie/enhancePrompt`) ([#1005](https://github.com/protoagent/protoagent/pull/1005)); PTY `HookAdapter`s for Gemini, Qwen, Kimi, Cursor, Vibe, and Codex with `protoagent hooks list|config` ([#1006](https://github.com/protoagent/protoagent/pull/1006)).
- **Pipelines & CLI:** `local_waves` trigger source and `protoagent queue add|ls|pause|resume|rm` ([#999](https://github.com/protoagent/protoagent/pull/999)); `waiting` wave status in `protoagent queue ls` ([#1010](https://github.com/protoagent/protoagent/pull/1010)); concurrency governor (`max_concurrent_agents`), `required_mcp_transports`, portable `model_intent`/`effort`, `TurnErrorKind` reactions, `PortableHandoff`, and verdict `deliverables` ([#1002](https://github.com/protoagent/protoagent/pull/1002)).
- **UI & Fleet:** ACP feed cards (Calm layout + minimal Plan rail) ([#977](https://github.com/protoagent/protoagent/pull/977)); unique workspace tab icons and unified titles ([#965](https://github.com/protoagent/protoagent/pull/965)); per-tab zoom inside the built-in PR viewer ([#966](https://github.com/protoagent/protoagent/pull/966)); loop periodicity badge in rail session rows ([#971](https://github.com/protoagent/protoagent/pull/971)); configurable `close_session` shortcut and palette command ([#986](https://github.com/protoagent/protoagent/pull/986)); park offline fleet nodes and tabs until manual reconnect, move Connect to the node screen header, and dim offline nodes in the New session Where bar ([#982](https://github.com/protoagent/protoagent/pull/982), [#983](https://github.com/protoagent/protoagent/pull/983), [#984](https://github.com/protoagent/protoagent/pull/984)).

### Performance & Scalability
- Replace `mio` `event_loop` with a prioritized two-lane `tokio` Unix socket server (`high`/`normal` lanes, `CtlHub`, dual-lane `WorkerPool` metrics, and stable `Health::runtime` metrics) after dropping the legacy blocking server and enforcing `await_holding_lock` / `await_holding_invalid_type` lints ([#1007](https://github.com/protoagent/protoagent/pull/1007), [#1014](https://github.com/protoagent/protoagent/pull/1014)).
- Eliminate hot-path `fsync`s with tiered atomic writes (`atomic_write_nosync` / `atomic_write_durable`), decouple `Registry::persist()` from `projects_changed()`, debounce turn-end persistence (`2 s`), and flush logs and wire rings on `SIGTERM` ([#1017](https://github.com/protoagent/protoagent/pull/1017)).

### Changed
- Unify macOS titlebar with traffic lights, use an icon-only header brand, and add header double-click zoom ([#976](https://github.com/protoagent/protoagent/pull/976), [#978](https://github.com/protoagent/protoagent/pull/978)).
- Merge project History tab into Sessions with a sub-tab filter ([#967](https://github.com/protoagent/protoagent/pull/967)).
- Sync `README.md` and CLI reference docs with shipped features ([#969](https://github.com/protoagent/protoagent/pull/969)), add `/product` and `/wave-run` skills ([#968](https://github.com/protoagent/protoagent/pull/968), [#985](https://github.com/protoagent/protoagent/pull/985)), and extract the shared `feature-wave` playbook with auditor Fix Blueprints ([#1013](https://github.com/protoagent/protoagent/pull/1013)).

### Stability & Bug Fixes
- Preserve `protoagent.app` inode on macOS upgrades so Dock bookmarks remain valid ([#994](https://github.com/protoagent/protoagent/pull/994)).
- Prevent UI hang on SSH tunnel shutdown and unify SSH keepalives ([#979](https://github.com/protoagent/protoagent/pull/979)).
- Evaluate `PermissionPolicy` for headless Claude `can_use_tool` prompts in bypass/unattended runs ([#1008](https://github.com/protoagent/protoagent/pull/1008)), honor bypass flag in ACP `PermissionPolicy` ([#993](https://github.com/protoagent/protoagent/pull/993)), and extract `agy` PascalCase `CommandLine` in `PermissionPolicy` ([#997](https://github.com/protoagent/protoagent/pull/997)).
- Skip non-running sessions in `Manager::flush_wire_rings` ([#1009](https://github.com/protoagent/protoagent/pull/1009)).
- Cancel pending ACP requests on auth error, estimate zero-cost step and `agy` feed spend via `PricingCatalog` ([#992](https://github.com/protoagent/protoagent/pull/992)), and refetch post-exit step tail ([#964](https://github.com/protoagent/protoagent/pull/964)).
- Accumulate fractional terminal and zoom wheel scroll deltas ([#988](https://github.com/protoagent/protoagent/pull/988)), keep project tab title and icon when unfocused ([#970](https://github.com/protoagent/protoagent/pull/970)), fix fleet PR routing, Today recovery actions, and empty PR Inspector ([#974](https://github.com/protoagent/protoagent/pull/974)), and gate the ACP usage pill on feed items ([#977](https://github.com/protoagent/protoagent/pull/977)).
- Fix macOS snapshot header-height gating and `host_callbacks` `sandbox-exec` test assertions ([#981](https://github.com/protoagent/protoagent/pull/981), [#1011](https://github.com/protoagent/protoagent/pull/1011)).

## [0.8.31] - 2026-12-30

### Highlights
- **ACP Wave 0a & 0b foundation:** frozen wire contract, Sans-I/O driver, and feed consumer ([#947](https://github.com/protoagent/protoagent/pull/947)), plus AI control plane primitives and a 13-CLI conformance suite ([#953](https://github.com/protoagent/protoagent/pull/953)).
- **Pipeline execution upgrades:** enable headless mode by default for runs and steps ([#940](https://github.com/protoagent/protoagent/pull/940)), run steps on remote fleet nodes with `Step.node` ([#939](https://github.com/protoagent/protoagent/pull/939)), drive every member of a parallel group ([#942](https://github.com/protoagent/protoagent/pull/942)), and offer context-aware recovery actions when paused ([#956](https://github.com/protoagent/protoagent/pull/956)).
- **Headless feed & UI polish:** Conductor-style timeline, turn footer, and scroll minimap ([#951](https://github.com/protoagent/protoagent/pull/951)), subagent status cards ([#943](https://github.com/protoagent/protoagent/pull/943)), 1-click client icon launcher ([#945](https://github.com/protoagent/protoagent/pull/945)), redesigned terminal pane header ([#958](https://github.com/protoagent/protoagent/pull/958)), per-window/per-tab zoom (`Ctrl +/-/0` and `Ctrl+wheel`) ([#960](https://github.com/protoagent/protoagent/pull/960)), and MRU tab return with repo header in PR viewer ([#959](https://github.com/protoagent/protoagent/pull/959)).

### Upgrade Notes
- Restart your local daemon (`protoagent daemon --restart`) and update remote SSH nodes (`curl -fsSL https://protoagent.app/install.sh | sh -s -- --node`) to enable `Step.node` fleet pipeline execution (`#939`), headless-by-default pipelines (`#940`), and parallel group engine fixes (`#942`).

### Added
- **ACP Wave 0a & 0b:** frozen wire contract, Sans-I/O driver, and feed consumer ([#947](https://github.com/protoagent/protoagent/pull/947)); AI control plane primitives and 13-CLI conformance suite ([#953](https://github.com/protoagent/protoagent/pull/953)).
- Run pipeline steps on fleet nodes with `Step.node` ([#939](https://github.com/protoagent/protoagent/pull/939)).
- Enable headless mode by default for pipeline runs and steps ([#940](https://github.com/protoagent/protoagent/pull/940)).
- Show subagent status card in the headless feed ([#943](https://github.com/protoagent/protoagent/pull/943)).
- Add 1-click client icon launcher in the project bar and rail ([#945](https://github.com/protoagent/protoagent/pull/945)).
- Show pipeline run title and icon on pipeline tabs ([#955](https://github.com/protoagent/protoagent/pull/955)) and lead run summary with PR link, changes, and artifacts ([#957](https://github.com/protoagent/protoagent/pull/957)).
- Show repository in PR header and return to MRU tab on close ([#959](https://github.com/protoagent/protoagent/pull/959)).
- Add per-window and per-tab zoom with `Ctrl +/-/0` and `Ctrl+wheel` ([#960](https://github.com/protoagent/protoagent/pull/960)).

### Changed
- Polish headless feed with Conductor-style timeline, turn footer, and scroll minimap ([#951](https://github.com/protoagent/protoagent/pull/951)).
- Redesign terminal pane header with 28px mark, origin chips, and tag accent ([#958](https://github.com/protoagent/protoagent/pull/958)).
- Add `feature-wave-draft` pipeline and `run-epic-stack` runner ([#934](https://github.com/protoagent/protoagent/pull/934)), continuous all-waves stacked Draft PR mode in `epic-spec` ([#935](https://github.com/protoagent/protoagent/pull/935)), and hardened `feature-wave` implement/audit prompts ([#948](https://github.com/protoagent/protoagent/pull/948)).

### Stability & Bug Fixes
- Import the login shell environment on Linux too ([#933](https://github.com/protoagent/protoagent/pull/933)).
- Count only working `agy` subagents as active ([#937](https://github.com/protoagent/protoagent/pull/937)) and trust the run worktree in `agy` pipeline steps ([#938](https://github.com/protoagent/protoagent/pull/938)).
- Run Claude retro sessions in auto permission mode ([#941](https://github.com/protoagent/protoagent/pull/941)).
- Drive every member of a parallel group, not only the first ([#942](https://github.com/protoagent/protoagent/pull/942)).
- Offer context-aware recovery actions when a pipeline run is paused ([#956](https://github.com/protoagent/protoagent/pull/956)).
- Strip `stream-json` from feedback, fix attempt count and retro sources ([#950](https://github.com/protoagent/protoagent/pull/950)).
- Highlight filesystem paths as file mentions instead of slash commands ([#946](https://github.com/protoagent/protoagent/pull/946)) and use an SVG icon for the feed substep indicator to fix macOS snapshot drift ([#949](https://github.com/protoagent/protoagent/pull/949)).
- Prevent text overflow in pipeline graph nodes and merged findings ([#952](https://github.com/protoagent/protoagent/pull/952)) and add responsive `w::split_bar` to prevent step toolbar overflow ([#954](https://github.com/protoagent/protoagent/pull/954)).
- Display requested reviewers in the PR viewer sidebar ([#961](https://github.com/protoagent/protoagent/pull/961)).

## [0.8.30] - 2026-12-29

### Highlights
- **Code Factory pipelines — hidden holdout checks, triggers, step cache & rounds:** run hidden holdout checks isolated by the OS sandbox (`bwrap` / Seatbelt) ([#922](https://github.com/protoagent/protoagent/pull/922)), auto-start runs from ticket and PR queues via `triggers.toml` ([#919](https://github.com/protoagent/protoagent/pull/919), [#923](https://github.com/protoagent/protoagent/pull/923)), cache unchanged steps with no-progress pause ([#920](https://github.com/protoagent/protoagent/pull/920)), and track ticket links, model pricing, unverified checks, late handoff errors, and cost per round ([#914](https://github.com/protoagent/protoagent/pull/914), [#930](https://github.com/protoagent/protoagent/pull/930)).
- **Redesigned Run Screen, inline Pipelines & GitHub-style PR viewer:** unified single-window Run screen with redesigned `PipelineGraph` ([#917](https://github.com/protoagent/protoagent/pull/917)), inline run view inside the Pipelines tab ([#916](https://github.com/protoagent/protoagent/pull/916)), live headless `Feed | Raw` preview ([#921](https://github.com/protoagent/protoagent/pull/921)), auto-growing task composer with `/` and `@` autocomplete ([#907](https://github.com/protoagent/protoagent/pull/907)), run cleanup/summary/retro tabs ([#882](https://github.com/protoagent/protoagent/pull/882)), and a GitHub-layout PR viewer with cached circular avatars ([#883](https://github.com/protoagent/protoagent/pull/883), [#884](https://github.com/protoagent/protoagent/pull/884)).
- **Major daemon & UI performance and scalability overhaul:** switch binary entrypoints to `mimalloc` ([#904](https://github.com/protoagent/protoagent/pull/904)), shard PTY/pipe readers across a bounded out-mux pool ([#906](https://github.com/protoagent/protoagent/pull/906)), multiplex session input writes ([#900](https://github.com/protoagent/protoagent/pull/900)) and headless stderr pipes ([#892](https://github.com/protoagent/protoagent/pull/892)), use zero-copy event-loop writes ([#890](https://github.com/protoagent/protoagent/pull/890)), offload feed markdown parsing ([#889](https://github.com/protoagent/protoagent/pull/889)), and back off unfocused UI ticks from 2s to 30s ([#905](https://github.com/protoagent/protoagent/pull/905)).
- **Unified `AgentBackend` & modularized core/protocol:** centralize transcript, watchdog, storage, and dispatch behind `AgentBackend` and `AgentUiSpec` ([#894](https://github.com/protoagent/protoagent/pull/894), [#896](https://github.com/protoagent/protoagent/pull/896), [#897](https://github.com/protoagent/protoagent/pull/897), [#899](https://github.com/protoagent/protoagent/pull/899)), and split `crates/core` and `crates/protocol` monoliths into focused modules ([#902](https://github.com/protoagent/protoagent/pull/902)).

### Upgrade Notes
- Restart your local daemon (`protoagent daemon --restart`) and update remote SSH nodes (`curl -fsSL https://protoagent.app/install.sh | sh -s -- --node`) to pick up OS-sandboxed holdout checks (`#922`), the `triggers.toml` trigger loop (`#923`), `RunLink` / ticket-links RPC (`#914`), sharded I/O muxes (`#900`, `#906`), and `mimalloc` (`#904`).

### Added
- **Hidden holdout checks isolated by the OS sandbox:** run hidden holdout checks via `PROTOAGENT_HOLDOUT_DIR` isolated from agent steps by `bwrap`/Seatbelt ([#922](https://github.com/protoagent/protoagent/pull/922)).
- **Ticket & PR queue triggers:** define `triggers.toml` specs, trust snapshots, and queue queries in `core`, and start pipeline runs automatically via a daemon trigger loop ([#919](https://github.com/protoagent/protoagent/pull/919), [#923](https://github.com/protoagent/protoagent/pull/923)).
- **Opt-in step cache & no-progress pause:** skip unchanged pipeline steps with opt-in caching and pause runs that make no progress ([#920](https://github.com/protoagent/protoagent/pull/920)).
- **Code Factory tracking & rounds:** add `Run.ticket`/`links`, `RunLink` RPC, model pricing, and `runs --stats` ([#914](https://github.com/protoagent/protoagent/pull/914)); add unverified checks (`PROTOAGENT_UNVERIFIED`), caching on returns, late handoff error reporting, and cost per round ([#930](https://github.com/protoagent/protoagent/pull/930)).
- **Pipeline Studio v2 follow-ups:** Step Inspector save conflict guard (`pipeline_mtimes`), `max_usd` preflight warning, replay budget tracking (`replay_stale`), and `protoagent run replay <run> <step> [feedback]` CLI command ([#885](https://github.com/protoagent/protoagent/pull/885)).
- **Pipeline run UI & task composer:** add run cleanup, summary/retro tabs, and pipeline deletion ([#882](https://github.com/protoagent/protoagent/pull/882)); upgrade Pipelines task input to an auto-growing composer with `/` and `@` autocomplete ([#907](https://github.com/protoagent/protoagent/pull/907)); render pipeline runs inline inside the project Pipelines tab ([#916](https://github.com/protoagent/protoagent/pull/916)); redesign `PipelineGraph` and unify the single-window run screen ([#917](https://github.com/protoagent/protoagent/pull/917)); add live headless feed preview with `Feed | Raw` toggle ([#921](https://github.com/protoagent/protoagent/pull/921)); allow deleting paused/active runs and remove breadcrumb run switcher ([#924](https://github.com/protoagent/protoagent/pull/924)).
- **GitHub PR viewer & avatars:** redesign PR view to match GitHub layout with collapsible sidebar ([#883](https://github.com/protoagent/protoagent/pull/883)) and fetch/cache circular GitHub avatars with initials fallback ([#884](https://github.com/protoagent/protoagent/pull/884)).
- **Terminal scrollback setting:** add scrollback lines control in Terminal settings ([#893](https://github.com/protoagent/protoagent/pull/893)).

### Performance & Scalability
- Use `mimalloc` as the global allocator in `daemon` and `ui` binary entrypoints ([#904](https://github.com/protoagent/protoagent/pull/904)).
- Shard PTY/pipe readers across a bounded out-mux pool ([#906](https://github.com/protoagent/protoagent/pull/906)), multiplex session input writes on a shared input-mux thread ([#900](https://github.com/protoagent/protoagent/pull/900)), and multiplex headless stderr pipes while auto-detaching idle PTY tabs ([#892](https://github.com/protoagent/protoagent/pull/892)).
- Apply scalability audit fixes, zero-copy `event_loop` writes, user-home config caching, and idle reaper backoff ([#888](https://github.com/protoagent/protoagent/pull/888), [#890](https://github.com/protoagent/protoagent/pull/890)).
- Offload feed markdown parsing, bound `daemon_watch`, share `Arc<SessionInfo>` in `WatchClient`, isolate feed cards with `lazy` and streaming tail, bound `termworker`/fleet/moving channels, wire `Prefs::scrollback` to `TermShared`, and back off unfocused `DaemonMsg::Tick` from 2s to 30s ([#889](https://github.com/protoagent/protoagent/pull/889), [#891](https://github.com/protoagent/protoagent/pull/891), [#895](https://github.com/protoagent/protoagent/pull/895), [#898](https://github.com/protoagent/protoagent/pull/898), [#905](https://github.com/protoagent/protoagent/pull/905)).

### Changed
- Redesign the New session dialog with unified split layout, CPU/RAM in the Where bar, path truncation, and greyed-out uninstalled agents per node ([#881](https://github.com/protoagent/protoagent/pull/881), [#908](https://github.com/protoagent/protoagent/pull/908)).
- Unify transcript, watchdog, storage, and client-name dispatch behind `AgentBackend`, centralize UI metadata in `AgentUiSpec`, isolate remaining `AgentKind` branches behind caps and UI spec, modularize `core`/`protocol` monoliths, add `CardRenderCtx`, and clean up `dead_code` allows ([#894](https://github.com/protoagent/protoagent/pull/894), [#896](https://github.com/protoagent/protoagent/pull/896), [#897](https://github.com/protoagent/protoagent/pull/897), [#899](https://github.com/protoagent/protoagent/pull/899), [#902](https://github.com/protoagent/protoagent/pull/902)).
- Generate wave task files and offer `feature-wave` pipeline launch in `epic-spec` ([#903](https://github.com/protoagent/protoagent/pull/903)), and run parallel `claude` + `agy` audit in `feature-wave` ([#925](https://github.com/protoagent/protoagent/pull/925)).

### Stability & Bug Fixes
- Do not classify own commented PRs as `Reviewed` ([#870](https://github.com/protoagent/protoagent/pull/870)).
- Enrich run summary with PR/diff stats and run retro in background ([#886](https://github.com/protoagent/protoagent/pull/886)), load `run_files` over daemon for remote nodes and bypass retro prompts ([#887](https://github.com/protoagent/protoagent/pull/887)), and grant retro run-scoped permissions while cleaning up feed output ([#913](https://github.com/protoagent/protoagent/pull/913)).
- Include failed step output in pipeline feedback ([#909](https://github.com/protoagent/protoagent/pull/909)), give pipeline PRs real titles, descriptions, and authors ([#911](https://github.com/protoagent/protoagent/pull/911)), and tell reopened steps that a new round began ([#926](https://github.com/protoagent/protoagent/pull/926)).
- Render project Config inline as a `ProjectTab` ([#915](https://github.com/protoagent/protoagent/pull/915)).
- Traverse `agy` subagent trees recursively ([#918](https://github.com/protoagent/protoagent/pull/918)).
- Stabilize tests in `sys` and `daemon`: isolate session in `session_members_match_the_full_walk` ([#901](https://github.com/protoagent/protoagent/pull/901)) and wait for reader shard counters instead of racing them ([#910](https://github.com/protoagent/protoagent/pull/910)).

## [0.8.29] - 2026-12-24

### Highlights
- **Pipeline Studio v2 & Step Replay (`cap::RUN_REPLAY`):** master-detail pipeline studio with a 2D parallel step graph, findings editor, clickable step inspector, live cost meter, and `Request::RunReplay` to re-run a paused or finished pipeline from any step with targeted feedback.
- **Redesigned New-Session dialog:** unified omni-input with live row selection, node bar, quick options, and accurate agent availability indicators.
- **Workspace tabs for Projects & Runs + collapsible pipeline grouping:** project and pipeline run views now open as first-class workspace tabs, and pipeline step sessions group cleanly under collapsible run rows in the rail and history.
- **Non-blocking daemon session input:** bounded per-session input queues and non-blocking client writes prevent a deaf or stalled PTY from blocking the daemon event loop or attached clients.

### Upgrade Notes
- Restart your local daemon (`protoagent daemon --restart`) and update remote SSH nodes (`curl -fsSL https://protoagent.app/install.sh | sh -s -- --node`) to enable `cap::RUN_REPLAY` (Pipeline Studio v2 step replay), non-blocking bounded session input queues (`#871`), and deferred CR submit for interactive PTY pipeline steps (`#874`).

### Added
- **Pipeline Studio v2:** master-detail layout, 2D parallel graph, findings editor, step inspector, cost meter, and `Request::RunReplay` (`cap::RUN_REPLAY`) for replaying paused/finished runs from a chosen step with feedback ([#877](https://github.com/protoagent/protoagent/pull/877)).
- Open project and pipeline run views as first-class workspace tabs and reuse `open_tool_tab` on run deletion ([#873](https://github.com/protoagent/protoagent/pull/873)).
- Group pipeline step sessions under collapsible run rows in the rail and session history ([#875](https://github.com/protoagent/protoagent/pull/875)).

### Changed
- Redesign the new-session dialog with an omni-input, node bar, quick options, improved omni-query parsing, live-row selection, agent availability checks, and updated key hints ([#879](https://github.com/protoagent/protoagent/pull/879)).
- Record Apple M1 alt-screen terminal rendering benchmark results in `docs/components/terminal-render.md` ([#317](https://github.com/protoagent/protoagent/issues/317), [#876](https://github.com/protoagent/protoagent/pull/876)).
- Add a GitHub Actions `ci-retry` workflow that automatically reruns jobs which never acquired a hosted runner ([#872](https://github.com/protoagent/protoagent/pull/872)).

### Stability & Bug Fixes
- Never block the daemon event loop or attached clients on a session that stops reading its PTY input: bound per-session input queues in memory, cap per-client loop share, and make attached client writes non-blocking ([#871](https://github.com/protoagent/protoagent/pull/871)).
- Clear superseded queued messages in the headless feed and add an idempotent dismiss button ([#869](https://github.com/protoagent/protoagent/pull/869)).
- Defer CR submit for interactive PTY pipeline steps so prompts are not lost during TUI startup ([#874](https://github.com/protoagent/protoagent/pull/874)).
- Run sandboxed pipeline `implement`/`review` steps cleanly (`bypassPermissions`, conditional prompt blocks, worktree shell preservation) and derive concise English PR titles in `.protoagent/steps/pr.sh` ([#878](https://github.com/protoagent/protoagent/pull/878)).

## [0.8.28] - 2026-12-22

### Highlights
- **Pipeline Studio — Create preset panel, Step Inspector & Merged Findings:** create `.protoagent/pipelines/<name>.toml` directly from the Pipelines screen (`+ New`) with starter presets and live graph preview, click any step node to inspect pills and cached preflight warnings, and triage rejecting verdicts on the Run screen via the **Merged findings** panel (`All`/`Consensus`/per-client filters, attribution badges, run-scoped `Dismiss`, and `base -> tree` SHA badge).
- **GitHub list/search & MCP PR/issue artifact extraction:** PRs and issues returned by `gh search`, `gh pr|issue list|status`, read-only `gh api`, and GitHub MCP tools are now harvested and correlated into the Inspector's Artifacts tab across Claude Code, `agy` (including subagent transcripts), and Codex.
- **Colored header app icon & inline restart error reporting:** replaced the monochrome brand badge in the top header with the full-color ProtoAgent icon, and routed `SessionMsg::Restart` failures into the inline terminal pane header error banner.

### Upgrade Notes
- Restart your local daemon (`protoagent daemon --restart`) and update remote SSH nodes (`curl -fsSL https://protoagent.app/install.sh | sh -s -- --node`) to pick up daemon-side transcript `default_cwd` propagation and `agy` subagent artifact watching (`#864`).

### Added
- Wire interactive Pipeline Studio `1B` preset creator (`+ New`, 4 starter presets, live `pipeline_graph` preview, daemon `WriteFile` save + refresh, including creating a project's first pipeline) and `2B` clickable Step Inspector with entity/broken-ref pills and off-`view()` cached `preflight` warnings ([#862](https://github.com/protoagent/protoagent/pull/862)).
- Wire `3B` **Merged findings** panel into the pipeline run view with `All`/`Consensus`/per-client filter chips, attribution and consensus badges, run-scoped `Dismiss` triage, and short `base -> tree` SHA header badge ([#863](https://github.com/protoagent/protoagent/pull/863)).

### Changed
- Use the official colored `icon.png` (22×22) in the top header via a shared `views::app_icon()` cached handle, update `packaging/brand/README.md`, and refresh affected UI snapshot baselines ([#865](https://github.com/protoagent/protoagent/pull/865)).
- Trim dev/test build artifact sizes by setting `debug = "line-tables-only"` in `[profile.dev]` and `debug = 0` for third-party dependencies in `[profile.dev.package."*"]` ([#866](https://github.com/protoagent/protoagent/pull/866)).

### Stability & Bug Fixes
- Extract GitHub CLI list/search (`gh search`, `gh pr|issue list|status`, read-only `gh api`) and GitHub MCP PR/issue artifacts via turn-scoped output-to-answer correlation (`TurnGhListing`, `McpGithubCall`, `GhListScope`) across Claude Code, `agy` (including subagents), and Codex, and propagate session `default_cwd` through daemon transcript polling ([#864](https://github.com/protoagent/protoagent/pull/864)).
- Clear stale `resume_err` on `SessionMsg::Restart` and surface restart failures inline in the terminal pane header via `TermMsg::ResumeErr` ([#867](https://github.com/protoagent/protoagent/pull/867)).

## [0.8.27] - 2026-12-22

### Highlights
- **Parallel multi-client pipelines (`parallel` / `join` / `model`):** contiguous agent steps sharing a `parallel` group now run concurrently on a read-only workdir (`bwrap --ro-bind` on Linux, Seatbelt `deny file-write*` on macOS), support per-step `model` overrides across Claude, Codex, OpenCode, and Agy, and join via `collect`, `all_ok`, or `majority` before passing aggregated `{handoffs}` and `{findings}` to downstream steps.
- **Structured findings & consensus clustering:** `findings.json` now accepts structured `Finding` objects (`file`, `line`, `severity`, `message`) alongside plain strings, clusters overlapping findings across clients within ±3 lines (`consensus: true`), and pairs with synchronous `preflight::check_pipeline` validation.
- **Pipeline Studio view models & built-in dogfooding pipelines:** added pure UI view models for pipeline creation presets (including `ParallelAuditAndFix`), entity/broken-ref pills, compact step badges (`model`, `stale`, `ok`/`rej(N)`), and triaged merged findings, plus live `.protoagent/pipelines/` workflows for `feature-wave`, `issue`, and `pr-merge`.

### Upgrade Notes
- Restart your local daemon (`protoagent daemon --restart`) and update remote SSH nodes (`curl -fsSL https://protoagent.app/install.sh | sh -s -- --node`) to enable parallel step fan-out/fan-in, read-only workdir sandboxing for parallel groups, and per-step `model` flag forwarding.

### Added
- **Parallel fan-out/fan-in, `Step.model`, structured findings & preflight:**
  - `Step.parallel` (contiguous group validation), `JoinPolicy::{Collect, AllOk, Majority}`, `Step.model` with `CliAdapter::model_args` (`claude`, `codex`, `opencode`, `agy`), join barrier & deterministic `{handoffs}`/`{findings}` aggregation in `core::pipeline::next`, and hardened group `Retry`/`Skip`/`Pause`/worktree-mutation lifecycle handling.
  - `SandboxPolicy::read_only_workdir` (`bwrap --ro-bind` on Linux, Seatbelt `deny file-write*` on macOS) and `sandbox_runtime_available()`, wired into daemon step spawning and live multi-member polling.
  - Structured `Finding` / `RawFinding` parsing, deterministic ±3-line `cluster_findings`, and synchronous `core::pipeline::preflight::check_pipeline`.
  - Pure UI Pipeline Studio view models (`crates/ui/src/pipeline_studio.rs`), `NodeView` extensions, compact optional step badges in `components/pipeline.rs`, and updated documentation across `docs/PIPELINES.md` and `docs/components/{pipeline,verification,ui}.md` ([#859](https://github.com/protoagent/protoagent/pull/859)).
- Add native project pipelines and step scripts in `.protoagent/pipelines/` and `.protoagent/steps/` for `feature-wave` (`implement` -> `gate` -> `review` -> `approve` -> `pr`), `issue`, and `pr-merge` with a critical-path guardrail gate (`critical.sh`) ([#857](https://github.com/protoagent/protoagent/pull/857), [#858](https://github.com/protoagent/protoagent/pull/858)).

## [0.8.26] - 2026-12-21

### Highlights
- **Pipeline hardening — OS sandboxing & per-session `ctl.sock`:** agent step sessions now talk to the daemon through a per-session control socket (`PROTOAGENT_CTL`) with `ClientRole` / `ERR_DENIED` enforcement, and profiles/steps can opt into strict OS sandboxing (`bwrap` on Linux without silent fallback, Seatbelt on macOS with profile-driven writable paths and env allowlists).
- **Structured verdicts & worktree tree freshness (`requires`):** agent/role steps can require structured `ok`/`reject` verdicts (`protoagent handoff --verdict`, `--finding`, `--findings-file`, `cap::HANDOFF_VERDICT`), deterministic worktree tree fingerprinting (`PROTOAGENT_TREE`) tracks changes across steps, and `Step.requires` enforces fresh upstream verification before starting or reopening downstream steps.
- **Reliable handoffs, trust snapshots & verification metrics:** `protoagent handoff` now waits for durable on-disk ack (exiting non-zero on failure), idle auto-handoff / reminder tracking prevents stuck turns, trust snapshots cover `agents.d/*.toml` and `roles.json` before every step, terminal transitions stop stray sessions cleanly, and pipeline metrics track verdicts, staleness, skips, and prefix-grouped failures.

### Upgrade Notes
- Restart your local daemon (`protoagent daemon --restart`) and update remote SSH nodes (`curl -fsSL https://protoagent.app/install.sh | sh -s -- --node`) to enable `cap::HANDOFF_VERDICT`, per-session `ctl.sock` role enforcement, OS sandboxing, and trust snapshot verification.
- On Linux, profiles or pipeline steps configured with `sandbox = true` require `bwrap` (`bubblewrap`) on `PATH` (there is no silent unsandboxed fallback); existing unsandboxed defaults remain unchanged.

### Added
- **Pipeline hardening (Waves 1–6):**
  - Step environment variables (`PROTOAGENT_RUN_DIR`, `PROTOAGENT_STEP`, `PROTOAGENT_ATTEMPT`, `PROTOAGENT_TASK`, `PROTOAGENT_BRANCH`, `PROTOAGENT_BASE`, `PROTOAGENT_TREE`), `Assignment.step`, `Run.base`, `{base}` substitution, and disk-backed `{handoff}` file resolution.
  - Reliable `protoagent handoff` (5 s ack + non-zero exit on error), `IdleTrack` auto-handoff and bounded turn reminders, `stop_all()` on terminal run outcomes, waiting clock pause without double-counting with `Pause`, orphan assignment reuse, and concurrent non-worktree run warnings.
  - `Step.requires` and `Step.verdict` parsing/enforcement, deterministic worktree content fingerprinting (`core::pipeline::tree::fingerprint`), and trust snapshot coverage of `agents.d/*.toml` and `roles.json` (re-verified before every step).
  - Per-session `ctl.sock` (`PROTOAGENT_CTL`) with `ClientRole` / `ERR_DENIED` on the `mio` event loop, main-socket step `Handoff`/`--node` denial, and profile-driven OS sandboxing (`crates/sys/src/sandbox.rs`: `SandboxPolicy`, `sanitize_env`, `env_clear()`, Linux `bwrap`, macOS Seatbelt isolating `~/.protoagent/gh-token`).
  - Structured verdicts (`--verdict`, `--finding`, `--findings-file`, `cap::HANDOFF_VERDICT`, strict schema/size/`run_dir` validation) and verification metrics (`verdicts`, `stale`, `skips`, prefix-grouped `failures`) ([#853](https://github.com/protoagent/protoagent/pull/853)).
- Add a practical pipeline usage and nuances guide in `docs/PIPELINES.md` covering quickstart TOML, worktrees and Claude Code trust inheritance, trust snapshots, reliable handoffs, tree fingerprints and `requires`, structured verdicts, OS sandboxing / `ctl.sock`, and timer/recovery semantics ([#854](https://github.com/protoagent/protoagent/pull/854)).

## [0.8.25] - 2026-12-21

### Highlights
- **Synced TUI geometry on attach and resize:** eliminated corrupted/shifted frames in differential TUI renderers (such as Claude Code / Ink) by emitting `AttachEvent::Size` before snapshot/tail output, deferring unfocused pane resizes without mutating local grid geometry, and deferring skipped `TailEnd` redraws until focus.
- **Deleted-worktree artifact remapping & clear file errors:** clicking file artifacts from sessions whose temporary worktree was removed now remaps cleanly to the main project checkout, and daemon responses preserve full OS error causes instead of truncating to `stat <path>`.
- **Inline session resume error banner:** failed session resumes (e.g., when an agent conversation is already open elsewhere) now show an inline error bar in the terminal pane header and clear automatically once resume succeeds or the session runs again.

### Upgrade Notes
- Restart your local daemon (`protoagent daemon --restart`) and update remote SSH nodes (`curl -fsSL https://protoagent.app/install.sh | sh -s -- --node`) to apply the daemon-side `AttachEvent::Size`-before-tail ordering fix, deleted-worktree artifact filtering, and full OS error cause reporting. UI-side fallbacks and inline resume error banners work immediately.

### Stability & Bug Fixes
- Keep TUI geometry and snapshot cursor in sync across attach, reconnect, and unfocused resizes: emit `AttachEvent::Size` before snapshot/tail chunks in both daemon server paths, defer unfocused `TermShared::fit()` resizes without mutating `dim`, and defer skipped `TailEnd` SIGWINCH ping-pong redraws until focus ([#851](https://github.com/protoagent/protoagent/pull/851)).
- Remap file artifacts from deleted nested/sibling/explicit worktrees back to the main project checkout in `core` and UI editor loads, preserve full `anyhow` error chains (`{e:#}`) in daemon `error_response()`, and route remote `EditorMsg::OpenExternal` through the tab's own node ([#850](https://github.com/protoagent/protoagent/pull/850)).
- Surface `ensure_unless_failed` resume errors via `TermMsg::ResumeErr` in an inline `components::err_bar` under `pane_head`, preserve the banner across `TailEnd`/`Exited`, and clear it on successful resume or external restart across initial, `Recheck`, and `Timeout` worker exits ([#849](https://github.com/protoagent/protoagent/pull/849)).

## [0.8.24] - 2026-12-21

### Highlights
- **Unified Markdown typography (`Geist` Italic & calm slate links):** embedded `Geist` italic and semibold-italic faces (Latin + Cyrillic) for prose emphasis and preview tabs, introduced desaturated slate links with resting/hover underlines, borderless translucent inline code, and `~~strikethrough~~` rendering in the headless feed.
- **Virtualized tab strips & flicker-free tab colour tags:** overflowing terminal tab strips now render only visible tabs using zero-layer `w::tab_box` and generalized `w::clip`, eliminating transparent border seams, multi-node colour leaks, and 1-frame save flicker.
- **In-tab file links:** clicking text `file://` artifacts, Markdown links, or terminal OSC-8 links now opens them directly in the `Files` workspace tab beside your active tab instead of spawning a separate OS window.

### Changed
- Unify Markdown typography across Headless Feed, PR Viewer, and Files Preview with embedded `Geist-Italic`/`Geist-SemiBoldItalic` (plus `GeistUi` symbol merges), unified `MD_LINK`/`MD_LINK_UNDERLINE`/`MD_CODE_BG`/`SELECTION_BG` tokens, and underline/strikethrough drawing in `SelectableRich` ([#844](https://github.com/protoagent/protoagent/pull/844)).

### Performance & Scalability
- Virtualize overflowing terminal tab strips (`strip::Layout::visible`), generalize `w::clip`, replace per-tab `Stack` layers with zero-layer `w::tab_box`, fix 1 px transparent border cutouts in `components::edge`, and scope `RailUi::tab_colors` by `SessionKey` with optimistic/tombstone tracking to prevent cross-node colour leaks and flicker ([#846](https://github.com/protoagent/protoagent/pull/846)).

### Stability & Bug Fixes
- Route text `file://` artifacts, feed Markdown links, and terminal OSC-8 links through a shared `open_url_msg` helper into the main `Files` workspace tab (inserting new inner tabs right after the active tab), drop the legacy `OpenInWindow` path, and fix focus/`return_to` handling when `Files` is already detached in an auxiliary OS window ([#847](https://github.com/protoagent/protoagent/pull/847)).

## [0.8.23] - 2026-12-20

### Highlights
- **Settings & Project Config as workspace tool tabs:** app `Settings` and project `Config` now open as first-class workspace tabs (`:settings` and `:config:<path>`) alongside terminals and files, supporting splits, per-project state isolation, and uniform tab switching.
- **Cleaner skill/file viewer & Markdown editing:** opening a file from Config hides the Explorer sidebar, gives the editor immediate keyboard focus, adds an explicit `Edit` button in Markdown `Preview`, renders YAML frontmatter as a metadata card outside the outline, and adds a `← <Origin>` back button.
- **Crisp clipped tab strips & framed skill trays:** terminal tab strips now clip in a dedicated renderer layer to eliminate scrolled colour-tag bleed and stray clicks, and expanded skill bundle trays sit cleanly inside framed cards.

### Added
- Open app `Settings` (`:settings`) and project `Config` (`:config:<path>`) as first-class ephemeral workspace tool tabs with gear/sliders icons, per-project `ConfigUi` isolation, clean lifecycle handling on close/forget/node removal, and automatic Inspector hiding when only Settings/Config panes are visible ([#840](https://github.com/protoagent/protoagent/pull/840)).

### Stability & Bug Fixes
- Hide the Explorer sidebar when opening skills/files directly from Config, fix immediate keyboard focus in `CodeEditor` (`TextDoc::focus_editor`), add an `Edit` CTA in Markdown `Preview`, render YAML frontmatter as a highlighted metadata card excluded from the headings outline, and add a `← <Origin>` return button in the editor tab strip ([#837](https://github.com/protoagent/protoagent/pull/837)).
- Clip the terminal tab strip inside a dedicated renderer layer (`w::clip_x`) so scrolled colour-tagged tabs never bleed visually or intercept pointer events outside strip bounds while keeping tab context menus unclipped ([#843](https://github.com/protoagent/protoagent/pull/843)).
- Frame expanded skill bundle file trays inside an inset rounded `CANVAS` well with a `LINE` border inside `RAISED` cards across Project `Config` and Node `Agents` ([#842](https://github.com/protoagent/protoagent/pull/842)).

## [0.8.22] - 2026-12-20

### Highlights
- **Node `Agents` config tab (`cap::NODE_CONFIG`):** inspect installed CLI coding-agent binaries, versions, and user-level (`~`) instructions, skill bundles, hooks, settings, MCP servers, and `~/.protoagent/agents.d` profiles on local and remote SSH nodes, while keeping Project `Config` strictly project-scoped.
- **Compact live activity card in Focus View:** consecutive runs of 2+ headless tool calls (including interleaved thinking) now fold into a live 2-zone progress card while running and auto-collapse to a single summary line with diff totals once settled.
- **Colour-tagged terminal tabs & client-agnostic PR/artifact extraction:** terminal tabs now tint with their session's colour tag (with a right-click colour picker), and transcript PR/artifact extraction now works across truncated >2 KB `agy` commands and `gh -R`/`--repo` invocations.

### Upgrade Notes
- Restart your local daemon (`protoagent daemon --restart`) and update remote SSH nodes (`curl -fsSL https://protoagent.app/install.sh | sh -s -- --node`) to enable the new **Node → Agents** config tab (`cap::NODE_CONFIG`) and client-agnostic transcript PR/artifact extraction. Older daemons remain backwards-compatible and show an upgrade notice in the `Agents` tab without falling back to local files.

### Added
- Add a client-first **Node → Agents** tab (`Overview · Agents` on `Screen::Node`) backed by `Request::NodeConfig` / `cap::NODE_CONFIG` with 60 s cached CLI binary probing (`claude`, `agy`, `codex`, `opencode`, `shell`) and user-home (`~`) config scanning; scope Project `Config` to project files only with a `Node config (~) →` footer link ([#835](https://github.com/protoagent/protoagent/pull/835)).
- Fold consecutive runs of 2+ headless feed tool calls into a compact **Live Activity Card** with a static 2 px progress bar and live step ticker while running, auto-collapsing to a single summary line with error badges and `+N −M` diff totals once settled, and expanding inline on click ([#834](https://github.com/protoagent/protoagent/pull/834)).
- Tint terminal tabs across main, split, and detached windows with their session's colour tag (`theme::tab_tag_bg`), add a colour tag picker to the session tab right-click menu, keep tool tabs and pane headers neutral with `WAIT` top lines prioritized, and eliminate the 2 px top-left tab bar notch ([#828](https://github.com/protoagent/protoagent/pull/828)).

### Stability & Bug Fixes
- Make transcript PR and artifact extraction client-agnostic (`ArtifactSink` + backend-owned `TranscriptAdapter` / `TranscriptParser`), recover truncated >2 KB `agy` JSON command strings, support `gh -R`/`--repo` flags and bare `gh pr merge`, and parse push/PR output banners safely while ignoring read-only shell commands ([#831](https://github.com/protoagent/protoagent/pull/831)).
- Remove the unimplemented Jira placeholder from Project `Config → Integrations` so only built-in Linear and custom `.env.proto` keys are displayed ([#832](https://github.com/protoagent/protoagent/pull/832)).

## [0.8.21] - 2026-12-20

### Highlights
- **Agent Config Hub (`Config` tab & entity cross-links):** browse and manage project and user (`~`) instructions, expandable multi-file skill bundles, hooks, MCP/client settings, and write-only `.env.proto` integrations from one place, with clickable entity pills in Roles and Pipelines and one-click `Run` launch.
- **Immediate file & image attachments:** pasted and dropped screenshots/files are now copied off the UI thread immediately so temporary files can be deleted right away, with upload progress and filename/size chips across the composer, notices, and sent message bubbles.
- **Antigravity (`agy`) reliability & delete setting:** fixed headless `agy` sessions staying `Done` while actively running, kept `agy` session discovery alive via open file descriptors with `~/...` and `brain/` image artifact extraction, and added a Settings toggle to disable session delete confirmation.
- **Real-time tab drag reordering & clearer rail presence:** dragging terminal tabs reorders them live without oscillation (with cross-group/rail preview splicing, edge auto-scroll, and `Escape`-to-cancel), and the sidebar rail now clearly highlights both focused and other visible split/window panes regardless of colour tag.

### Upgrade Notes
- Restart your local daemon (`protoagent daemon --restart`) and update remote SSH nodes (`curl -fsSL https://protoagent.app/install.sh | sh -s -- --node`) to enable write-only `.env.proto` integration secret editing (`cap::PROJECT_SECRETS`) and the `agy` headless status/discovery fixes. Older remote daemons remain backwards-compatible and report a clear upgrade prompt if secret editing is invoked.

### Added
- Add **Agent Config Hub** across `core`, `protocol`, `daemon`, and `ui`: project/user (`~`) scanner for instructions, multi-file skill bundles (`SKILL.md`, `scripts/*`, `references/*`, `assets`), hooks, settings/MCP, and `.env.proto` integrations; `Request::SetProjectSecret` (`cap::PROJECT_SECRETS`, atomic `0600`, write-only); `ProjectTab::Config` with template creation and `Run`; and clickable entity pills, cross-links, and Role pickers ([#819](https://github.com/protoagent/protoagent/pull/819)).
- Copy pasted and dropped images/files off the UI thread immediately (inline base64 or owned node paste directory) and show upload progress and attachment chips with filename and byte sizes in the composer, status/event notices, and sent user bubbles across live streams and log replay ([#818](https://github.com/protoagent/protoagent/pull/818)).
- Add **Confirm before deleting a session** toggle in **Settings → General → Sessions** (`Prefs::confirm_delete`, default `true`), allowing one-click assignment deletion while keeping confirmation for irreversible agent conversation deletion ([#821](https://github.com/protoagent/protoagent/pull/821)).
- Reorder terminal tabs in real time during drag with zero-oscillation midpoint geometry, live spliced preview tabs for cross-group and rail-to-strip drags, edge auto-scroll for overflowing strips, and `Escape`-to-cancel restoring original order and preview state ([#824](https://github.com/protoagent/protoagent/pull/824)).
- Highlight both focused and other visible split/auxiliary-window panes in the sidebar rail with distinct left presence pills, borders, and group badges regardless of session colour tag ([#826](https://github.com/protoagent/protoagent/pull/826)).

### Stability & Bug Fixes
- Fix headless `agy` sessions staying in `Done` (`idle = true`) while a turn is running by mapping `step_update` to `HeadlessEvent::TurnStart`, firing `Event::Submit` before PTY/stdin writes in `Session::user_input`, and marking sessions launched with an initial prompt busy immediately ([#820](https://github.com/protoagent/protoagent/pull/820)).
- Keep `agy` session discovery alive past 10 minutes with progressive backoff, resolve exact `agy` conversation ownership via open file descriptors (`presence/<id>.lock` / `conversations/<id>.db`), and extract `~/...` paths and top-level `brain/<id>/` image artifacts ([#822](https://github.com/protoagent/protoagent/pull/822)).

## [0.8.20] - 2026-12-20

### Highlights
- **Non-blocking `mio` daemon event loop:** `protoagentd` now serves 500+ concurrent clients with flat thread count, cancellable background workers, and batched `halt`, eliminating per-connection and per-attach thread leaks.
- **Ultra-lightweight SSH Fleet (`watch_delta`):** remote nodes push only changed sessions and revision counters, dropping idle SSH traffic to a 15-byte keepalive every 5 seconds.
- **True multi-agent parity & per-node model catalogs:** unified `AgentBackend` across Claude Code, Antigravity CLI, Codex, and opencode; every remote node serves its own discovered models, efforts, and custom agents; full Codex watchdog, Activity, and Summary parity.
- **Faster UI & crisp mixed-DPI rendering:** eliminated `O(S^2)`/`O(P^2)` per-frame work, cached feed syntax/diffs, virtualized editor diff overlay, off-thread debounced Markdown preview, per-scale GPU glyph atlases for mixed-DPI setups, and clean LSP lifecycle.
- **Conflict-free multi-client attach:** `interactive`, `read_only`, and `follow` attach modes with atomic terminal resize eliminate resize wars between desktop UI and CLI sessions.

### Architecture & Extensibility
- Move `AgentKind` and `AgentCaps` into `protoagent-protocol` with `Profile::family` resolution and propagate `AgentKind` in `SessionInfo` ([#761](https://github.com/protoagent/protoagent/issues/761), [#791](https://github.com/protoagent/protoagent/pull/791)).
- Consolidate per-agent backend logic behind static `&'static dyn AgentBackend` sub-traits ([#762](https://github.com/protoagent/protoagent/issues/762), [#792](https://github.com/protoagent/protoagent/pull/792)).
- Normalize `ToolKind` in `core::feed` and decouple feed views from agent-specific tool names and branding ([#763](https://github.com/protoagent/protoagent/issues/763), [#793](https://github.com/protoagent/protoagent/pull/793)).
- Add semantic `PermissionDecision` and `SessionControl` protocol requests (`cap::SEMANTIC_CONTROL`) with backwards-compatible fallback for older daemons ([#764](https://github.com/protoagent/protoagent/issues/764), [#794](https://github.com/protoagent/protoagent/pull/794)).
- Serve per-node `AgentCatalog` (models, efforts, custom agents) from the daemon for remote fleet parity (`cap::AGENT_CATALOG`) ([#765](https://github.com/protoagent/protoagent/issues/765), [#795](https://github.com/protoagent/protoagent/pull/795)).
- Move daemon socket serving to a non-blocking `mio` event loop with a cancellable RPC `WorkerPool` and batched `halt` ([#775](https://github.com/protoagent/protoagent/issues/775), [#804](https://github.com/protoagent/protoagent/pull/804)).
- Add incremental `watch_delta` streaming (`cap::WATCH_DELTA`) with pushed `health_rev`, `machine_rev`, `github_rev`, and `linear_rev` counters ([#776](https://github.com/protoagent/protoagent/issues/776), [#805](https://github.com/protoagent/protoagent/pull/805)).
- Add `AttachMode` (`interactive`, `read_only`, `follow`), initial `AttachEvent::Size`, atomic `Session::resize`, and multi-client resize conflict fixes ([#771](https://github.com/protoagent/protoagent/issues/771), [#801](https://github.com/protoagent/protoagent/pull/801)).
- Document the full-workspace scalability, performance, and extensibility audit in `docs/research/scalability-and-extensibility-audit.md` ([#777](https://github.com/protoagent/protoagent/pull/777)).

### Performance & Scalability
- Eliminate cross-profile Codex walks and duplicate I/O in `ProjectSnapshot` ([#756](https://github.com/protoagent/protoagent/issues/756), [#786](https://github.com/protoagent/protoagent/pull/786)).
- Optimize core agent parsers (`agy::probe`, incremental `Activity` and `LoopScan`, `Transcript::update`, `Feed` index, and `Extractor` regex cache) ([#766](https://github.com/protoagent/protoagent/issues/766), [#796](https://github.com/protoagent/protoagent/pull/796)).
- Make `feed_snapshot` lock-free with respect to `Session::log`, unify headless JSON parsing, buffer `RotatingLog`, and lazily reclaim idle `Screen`/`Feed` state ([#767](https://github.com/protoagent/protoagent/issues/767), [#797](https://github.com/protoagent/protoagent/pull/797)).
- Split slow watchdog jobs off the 1 s metrics loop, fix `cpu_pct`, and optimize reaper and procfs reads ([#768](https://github.com/protoagent/protoagent/issues/768), [#798](https://github.com/protoagent/protoagent/pull/798)).
- Reduce daemon/core lock contention (`RwLock` on `Registry::sessions`, per-project `assign_lock`, narrower `spawn_lock`) and optimize pipelines, filesystem ops, and moves ([#769](https://github.com/protoagent/protoagent/issues/769), [#799](https://github.com/protoagent/protoagent/pull/799)).
- Eliminate quadruple `serde_json::Value` DOM allocations, buffer `read_frame`, remove trailing `read_file` RTT, and complete `Hello` metadata ([#770](https://github.com/protoagent/protoagent/issues/770), [#800](https://github.com/protoagent/protoagent/pull/800)).
- Eliminate `O(S^2)`/`O(P^2)` per-frame work in `App::view()`, cache `syntect`/diffs in headless `FeedBuf`, virtualize the editor diff overlay, and debounce Markdown split preview off the UI thread ([#757](https://github.com/protoagent/protoagent/issues/757)–[#759](https://github.com/protoagent/protoagent/issues/759), [#787](https://github.com/protoagent/protoagent/pull/787)–[#789](https://github.com/protoagent/protoagent/pull/789)).
- Keep per-scale GPU glyph atlases on mixed-DPI displays, bound UI caches, fix PR viewer bulk-close leak, and reduce remote SSH fleet polling and tunnel churn ([#772](https://github.com/protoagent/protoagent/issues/772)–[#773](https://github.com/protoagent/protoagent/issues/773), [#802](https://github.com/protoagent/protoagent/pull/802)–[#803](https://github.com/protoagent/protoagent/pull/803)).

### Stability & Bug Fixes
- Fix idle-attach thread and slot leaks, add post-handshake write timeouts, and remove connection `.expect()` panics ([#748](https://github.com/protoagent/protoagent/issues/748), [#778](https://github.com/protoagent/protoagent/pull/778)).
- Return structured `ERR_TOO_LARGE` on `MAX_FRAME` overflow while preserving the connection, cap `GitFileDiff::lines`, and fix `json_ok`/`Attach` IDs ([#749](https://github.com/protoagent/protoagent/issues/749), [#779](https://github.com/protoagent/protoagent/pull/779)).
- Close `RotatingLog` FD on finalize, fix `.stats.json.tmp.*` shutdown race, and bound/clean stderr logs ([#750](https://github.com/protoagent/protoagent/issues/750), [#780](https://github.com/protoagent/protoagent/pull/780)).
- Route `fs.rs` git subprocesses through `protoagent_sys::output` to avoid subreaper `ECHILD` races ([#751](https://github.com/protoagent/protoagent/issues/751), [#781](https://github.com/protoagent/protoagent/pull/781)).
- Drop `Session::child` lock before OSC7501 PTY writes and add RAII busy guards to GitHub/Linear pollers ([#752](https://github.com/protoagent/protoagent/issues/752), [#782](https://github.com/protoagent/protoagent/pull/782)).
- Fix Codex watchdog polling, Activity/Summary parsing, transcript fallback, env stripping, hook fallback, headless persistence/input parity, `protoagent log` streaming, and `Connection::attach_with` ownership ([#753](https://github.com/protoagent/protoagent/issues/753)–[#754](https://github.com/protoagent/protoagent/issues/754), [#783](https://github.com/protoagent/protoagent/pull/783)–[#784](https://github.com/protoagent/protoagent/pull/784)).
- Fix multi-window visibility/ticks in auxiliary OS windows and `LspHub` process leaks / event delivery ([#755](https://github.com/protoagent/protoagent/issues/755), [#760](https://github.com/protoagent/protoagent/issues/760), [#785](https://github.com/protoagent/protoagent/pull/785), [#790](https://github.com/protoagent/protoagent/pull/790)).
- Address remaining post-audit follow-ups across core, daemon, and UI ([#806](https://github.com/protoagent/protoagent/pull/806)).
- Resolve macOS CI failures: scope GitHub poller `Condvar` per `Poller`, avoid `setsockopt(SO_RCVTIMEO/SO_SNDTIMEO)` after peer close in `attach_lag` and `Connection::handshake`, and route remaining daemon test `git` helpers through `protoagent_sys::output` ([#807](https://github.com/protoagent/protoagent/pull/807)).

[0.8.32]: https://github.com/protoagent/protoagent/compare/v0.8.31...v0.8.32
[0.8.31]: https://github.com/protoagent/protoagent/compare/v0.8.30...v0.8.31
[0.8.30]: https://github.com/protoagent/protoagent/compare/v0.8.29...v0.8.30
[0.8.29]: https://github.com/protoagent/protoagent/compare/v0.8.28...v0.8.29
[0.8.28]: https://github.com/protoagent/protoagent/compare/v0.8.27...v0.8.28
[0.8.27]: https://github.com/protoagent/protoagent/compare/v0.8.26...v0.8.27
[0.8.26]: https://github.com/protoagent/protoagent/compare/v0.8.25...v0.8.26
[0.8.25]: https://github.com/protoagent/protoagent/compare/v0.8.24...v0.8.25
[0.8.24]: https://github.com/protoagent/protoagent/compare/v0.8.23...v0.8.24
[0.8.23]: https://github.com/protoagent/protoagent/compare/v0.8.22...v0.8.23
[0.8.22]: https://github.com/protoagent/protoagent/compare/v0.8.21...v0.8.22
[0.8.21]: https://github.com/protoagent/protoagent/compare/v0.8.20...v0.8.21
[0.8.20]: https://github.com/protoagent/protoagent/compare/v0.8.19...v0.8.20
