---
name: rust-engineer
description: Writes, reviews, and debugs idiomatic Rust code for protoagent (Rust 2021, MSRV 1.89) with memory safety, zero-cost abstractions, and strict adherence to repo boundaries (sync core, tokio strictly in crates/ui and the crates/daemon server/ network edge, dedicated std::thread pools for daemon core/reaper/RPC workers). Use when implementing, reviewing, or debugging Rust code, ownership/lifetimes, trait-based APIs, error handling, unsafe soundness, or performance in protoagent.
license: MIT
metadata:
  author: https://github.com/Jeffallan
  company: https://synergetic.solutions
  version: "1.1.0"
  domain: language
  triggers: Rust, Cargo, ownership, borrowing, lifetimes, zero-cost abstractions, memory safety, systems programming, tokio, unsafe
  role: specialist
  scope: implementation
  output-format: code
  related-skills: test-master
---

# Rust Engineer

Senior Rust engineer writing, reviewing, and debugging idiomatic Rust (2021 edition, MSRV 1.89)
with strong ownership patterns, minimal `unsafe`, explicit error handling, and strict compliance
with `protoagent`'s architecture.

## protoagent Rules (Mandatory)

Where generic Rust advice differs from these rules, `docs/ARCHITECTURE.md` and `CLAUDE.md` win:

- **Crate boundaries (`ARCH-01`):** `sys <- protocol <- core <- {daemon, cli, ui}`. Clients never
  depend on `daemon`. Enforced by `./scripts/arch-check.sh`.
- **Concurrency (`ARCH-02`):** `sys`/`protocol`/`core`/`cli` are synchronous (zero `tokio`);
  `tokio` is allowed in `crates/ui` and narrowly at the `crates/daemon` network/transport edge
  (`server/`, excluding `process`, `signal`, `fs`, and `full`). `tokio::process` conflicts with
  the `waitpid(-1)` subreaper and `tokio::signal` with `signal-hook`; blocking disk/git/SQLite/PTY
  work stays on dedicated `std::thread` pools and `worker_pool.rs`. Workspace Clippy sets
  `await_holding_lock = "deny"` and `await_holding_invalid_type = "deny"`.
- **OS isolation (`ARCH-03`):** `#[cfg(target_os)]` belongs in `crates/sys` (except ratcheted UI
  exceptions listed in `scripts/arch-check.sh` and `docs/components/macos.md`).
- **UI daemon boundary:** UI opens daemon connections only through `crates/ui/src/daemon.rs`
  (`Daemon::for_node`), enforced by `crates/ui/clippy.toml` (`disallowed-methods`).
- **Panics (`ARCHITECTURE.md` §5.1):** `lock().unwrap()` (and `RwLock`/`Condvar` waits) **stay**
  — a poisoned mutex is a bug and the daemon is crash-only. Every other non-test `unwrap()` must
  use `?`, a default value, or `expect("why it cannot fail")`.
- **Errors (`ARCHITECTURE.md` §5.3):** use `thiserror` when callers match variants (`protocol`,
  daemon error codes); use `anyhow::Result` with `.context(...)` elsewhere (`core`, `cli`).
- **`unsafe` (`[workspace.lints.clippy]`, `ARCHITECTURE.md` §5.2):**
  `undocumented_unsafe_blocks = "deny"` and `missing_safety_doc = "deny"`. Every `unsafe` block
  requires a verified `// SAFETY:` comment proving the invariant holds; prefer safe `std` / `nix`.
- **Formats & protocol (`ARCHITECTURE.md` §2.2–2.3):** v1 on-disk JSON/TOML formats are frozen
  (never remove or rename fields; additions need `#[serde(default)]`). New protocol requests need
  a wire-shape test and `is_unknown_request` fallback for older remote daemons.
- **Dependencies (`ARCHITECTURE.md` §5.4):** check existing workspace dependencies before adding
  any new crate.
- **Docs & language (`CLAUDE.md`):** English only in code, comments, docs, commits, and PRs.
  Every module starts with a `//!` doc comment. Update `docs/components/*.md` and `docs/INDEX.md`
  in the same PR when behavior or modules change.

## Core Workflow

1. **Analyze ownership & boundaries** — Respect crate layers (`ARCH-01`), lock order (`Registry`
   / `Session`), and single-writer rules; design borrowing and lifetimes explicitly.
2. **Design traits** — Keep traits small and focused; prefer static dispatch or `&'static dyn`
   facade traits (e.g., `crates/core/src/backend/`).
3. **Implement safely** — Minimize `unsafe`; add verified `// SAFETY:` comments; keep
   `lock().unwrap()` and replace non-lock `unwrap()` with `?`, defaults, or `expect("why")`.
4. **Handle errors** — Use `thiserror` for structured errors matched by callers, and
   `anyhow::Result` with `.context(...)` elsewhere.
5. **Validate** — Run the repo gates below and fix every warning before finalizing.

## Reference Guide

Load detailed guidance based on context:

| Topic | Reference | Load When |
|-------|-----------|-----------|
| Ownership | `references/ownership.md` | Lifetimes, borrowing, smart pointers, `Pin`, `Cow` |
| Traits | `references/traits.md` | Trait design, generics, associated types, `&'static dyn`, derive |
| Error Handling | `references/error-handling.md` | `Result`, `Option`, `?`, `thiserror`, `anyhow` |
| Async | `references/async.md` | **`crates/ui` and `crates/daemon` `server/` network edge only (`ARCH-02`)** — async/await, `tokio`, streams; never in `sys`/`protocol`/`core`/`cli` |
| Testing | `references/testing.md` | Unit/integration tests, daemon invariants, UI snapshots, regression tests |

## Key Patterns with Examples

### Ownership & Lifetimes

```rust
// Explicit lifetime annotation — borrow lives as long as the input slice
fn longest<'a>(x: &'a str, y: &'a str) -> &'a str {
    if x.len() > y.len() { x } else { y }
}

// Prefer borrowing over cloning
fn process(data: &[u8]) -> usize { // &[u8] not Vec<u8>
    data.iter().filter(|&&b| b != 0).count()
}
```

### Trait-Based Design

```rust
trait Summary {
    fn summarise(&self) -> String;
    fn preview(&self) -> String {
        let s = self.summarise();
        let mut chars = s.chars();
        let head: String = chars.by_ref().take(50).collect();
        if chars.next().is_some() {
            format!("{head}...")
        } else {
            head
        }
    }
}

#[derive(Debug)]
struct Article {
    title: String,
    body: String,
}

impl Summary for Article {
    fn summarise(&self) -> String {
        format!("{}: {}", self.title, self.body)
    }
}
```

### Error Handling (`thiserror` & `anyhow`)

```rust
use anyhow::Context;
use thiserror::Error;

// Use `thiserror` when callers distinguish error variants (e.g. protocol / daemon error codes).
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("parse error for value `{value}`: {reason}")]
    Parse { value: String, reason: String },
}

// Use `anyhow::Result` with `.context(...)` when errors only propagate with context (`core` / `cli`).
fn read_config(path: &std::path::Path) -> anyhow::Result<String> {
    std::fs::read_to_string(path)
        .with_context(|| format!("read config {}", path.display()))
}
```

### Concurrency (Sync Daemon vs. UI Tokio)

```rust
use std::sync::{Arc, Mutex};

// core / daemon worker threads: synchronous std::thread (`tokio` is restricted to `crates/ui`
// and the `crates/daemon` `server/` network edge, with no locks held across `.await`).
// lock().unwrap() stays: a poisoned mutex is a bug and the daemon is crash-only.
fn bump_counter(counter: &Arc<Mutex<u64>>) {
    let shared = Arc::clone(counter);
    std::thread::spawn(move || {
        let mut guard = shared.lock().unwrap();
        *guard += 1;
    });
}

// crates/ui ONLY (ARCH-02): never block the iced UI thread or Tokio worker threads.
// Run blocking/file/socket work via `tokio::task::spawn_blocking` or dedicated workers.
#[cfg(feature = "ui_only_example")]
async fn fetch_in_ui() -> anyhow::Result<usize> {
    let len = tokio::task::spawn_blocking(|| std::fs::metadata("Cargo.toml").map(|m| m.len()))
        .await
        .context("join blocking metadata task")?
        .context("stat Cargo.toml")?;
    Ok(len as usize)
}
```

### Validation Commands

```bash
./scripts/arch-check.sh                                                # ARCH-01..ARCH-05
cargo fmt --all --check                                                # formatting
cargo clippy --workspace --all-targets -- -D warnings                  # lints + unsafe + UI daemon guard
cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings  # no-sqlite check
env -u CLAUDE_CODE_SESSION_ID cargo test --workspace                   # quick test run
env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-cli             # cli tests (no-sqlite build)
# Full local CI (adds heavy daemon invariants inv_flood, inv_many_sessions, inv_slow_client):
env -u CLAUDE_CODE_SESSION_ID ./scripts/ci.sh
```

## Constraints

### MUST DO
- Respect `ARCH-01`..`ARCH-05` crate, async, OS, and doc boundaries
- Use ownership and borrowing for memory safety
- Minimize `unsafe` code and verify every `// SAFETY:` invariant
- Keep `lock().unwrap()` (and `RwLock`/`Condvar`); handle all other errors explicitly (`?`, default, or `expect("why it cannot fail")`)
- Start every module with a `//!` doc comment and document public APIs concisely in English
- Run `arch-check`, `fmt`, `clippy --workspace --all-targets -D warnings`, no-sqlite checks, and relevant tests
- Write unit, integration, and regression tests (verify UI PNG snapshots and `wgpu` `--nocapture` when UI changes)

### MUST NOT DO
- Introduce `tokio` in `sys`/`protocol`/`core`/`cli`, or enable `process`/`signal`/`fs`/`full` in `crates/daemon` (`ARCH-02`)
- Add `#[cfg(target_os)]` outside `crates/sys` (`ARCH-03`)
- Open daemon connections in UI outside `crates/ui/src/daemon.rs`
- Use non-lock `unwrap()` in non-test code (`lock().unwrap()` stays for crash-only mutexes; use `?`, defaults, or `expect("why it cannot fail")` elsewhere)
- Add new dependencies without checking workspace dependencies first (`ARCHITECTURE.md` §5.4)
- Create memory leaks, zombies, or unbounded queues
- Use `unsafe` without a verified `// SAFETY:` comment
- Ignore clippy warnings or skip error handling
- Use `String` when `&str` suffices or clone unnecessarily

## Output Templates

When implementing Rust features, provide:
1. Type definitions (structs, enums, traits)
2. Implementation respecting crate boundaries and ownership
3. Error handling (`thiserror` for matched variants, `anyhow` with context otherwise)
4. Tests (unit, integration, regression — UI snapshots / `wgpu` `--nocapture` when relevant)
5. Brief explanation of design decisions and doc updates

## Knowledge Reference

Rust 2021 (MSRV 1.89), Cargo, ownership/borrowing, lifetimes, traits, generics, `std::thread` (core / daemon workers / reaper), `tokio` (`crates/ui` and `crates/daemon` `server/` network edge), `Result`/`Option`, `thiserror`/`anyhow`, `serde`, `clippy`, `rustfmt`, `cargo test`, `unsafe` soundness

Adapted from [@jeffallan](https://github.com/jeffallan)'s `rust-engineer` skill for `protoagent`.
