# Ideas Backlog

Unscheduled ideas collected for future design and evaluation. Items here are not committed roadmap
entries; before implementing any item, verify it against [`ARCHITECTURE.md`](ARCHITECTURE.md),
[`PLAN.md`](PLAN.md), and the relevant component doc.

## Source: MyXterm 0.1.5 review (December 2026)

Reference: [MyXterm 0.1.5 on linux.org.ru](https://www.linux.org.ru/news/opensource/18445470)

### Tier 1 — High ROI, low risk

1. **Linux `aarch64` headless node builds (`protoagent-node`)**
   - **Where:** `.github/workflows/release.yml`
   - **Idea:** Add `aarch64-unknown-linux-gnu` release artifacts containing only `protoagent` and
     `protoagentd` (no UI / Wayland / `xkbcommon` dependencies) for ARM64 servers (Graviton, Ampere,
     Raspberry Pi).
   - **Notes:** No Rust code changes required; cross-compile or use an `ubuntu-24.04-arm` runner.
     Also consider publishing `SHA256SUMS` alongside release artifacts if not already present.

2. **Multiline paste preview & edit in PTY**
   - **Where:** `crates/ui` (alongside `src/app/term/clipboard.rs` and `src/app/term/`)
   - **Idea:** Intercept multiline pastes (`\n`) into PTY terminals (not the headless feed composer,
     which already has a multiline input field) and show a compact preview/edit modal before sending
     to the session.
   - **Why:** Prevents accidental immediate execution of pasted commands or scripts in shell
     sessions and CLI agents. Self-contained in `crates/ui` with no `protocol` or `daemon` changes.

3. **UI scaling (100–200%)**
   - **Where:** `crates/ui` (`ui.json` via `src/persist.rs`, iced `scale_factor`)
   - **Idea:** Expose a configurable UI scale setting (100–200%) using iced's native
     `scale_factor`, persisted in `ui.json` with `#[serde(default)]` for backwards compatibility.
   - **Why:** Pure UI change; avoids OS-specific hacks (`ARCH-03`).

### Tier 2 — Larger design, high value

4. **Node environment tags (`lab` / `stg` / `prod`)**
   - **Where:** `crates/core/src/client/nodes.rs` (`Node`), `crates/ui`
   - **Idea:** Add an optional `#[serde(default, skip_serializing_if = "String::is_empty")]` (or
     enum with `#[serde(default)]`) environment/tier field to `Node` (`nodes.json` v2-compatible,
     matching existing `label` and `icon` fields).
   - **Use cases:**
     - Visual badge / tint on nodes and tabs so operators can immediately distinguish environments.
     - Safety guards on top of `trust.rs`: require explicit confirmation before spawning automated
       pipelines/agents or enabling shared input on `prod` nodes.

5. **Smarter SSH tunnel reconnect**
   - **Where:** `crates/core/src/client/tunnel.rs`
   - **Idea:** Extend the existing `Supervisor` (which already has exponential backoff,
     `ACTIVITY_FRESH_MS`, and batch-mode error classification) with:
     - Laptop sleep/wake detection (e.g., comparing `Instant` vs. `SystemTime` delta or tick gaps)
       to avoid reconnect storms immediately after resume.
     - A global and/or per-host concurrency cap on simultaneous reconnect attempts when many nodes
       disconnect at once.
     - Single-probe leader behavior on mass disconnect to avoid thundering herds.
   - **Notes:** Use pure synchronous primitives (`std::sync`), no `tokio` (`ARCH-02`).

6. **Shared input across split panes**
   - **Where:** `crates/ui` (`Workspace` / `TermWorker` / `Daemon::for_node`)
   - **Idea:** Pure UI fan-out sending input to multiple selected terminal panes simultaneously (for
     example, running the same prompt or command across several agents or nodes).
   - **Safety rails:**
     - Explicit opt-in toggle button (never implicit).
     - Clear `Receiving` / `Not receiving` indicator badge on every pane.
     - Exclude `prod` nodes (once item #4 exists) by default; require explicit confirmation to add
       them.

### Already covered / out of scope

- **Remote file conflict detection on save:** Already covered by `stat_file` (`mtime_ms`) in
  `crates/daemon/src/fs.rs` and disk-conflict handling in `crates/ui/src/app/files/editor/disk.rs`.
- **MCP SSH command-execution bridge:** Secondary for `protoagent` because we orchestrate CLI
  agents directly via `protoagent` CLI, `ctl.sock`, and pipelines rather than acting as an SSH
  proxy for external agents.
- **Legacy SSH algorithms, Telnet/COM/RDP/VNC, SFTP panel:** Outside project scope; remote nodes
  rely on system `ssh`, `~/.ssh/config`, and `protoagentd` over a unix socket.
