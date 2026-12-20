# Testing in Rust

## `protoagent` Testing Rules

- Always unset `CLAUDE_CODE_SESSION_ID` when running tests inside Claude Code:
  ```bash
  env -u CLAUDE_CODE_SESSION_ID cargo test --workspace
  env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-cli # no-sqlite build
  ```
- **Full local CI:** `env -u CLAUDE_CODE_SESSION_ID ./scripts/ci.sh` (runs `fmt`, `arch-check`,
  `build`, `clippy --all-targets -D warnings`, workspace tests, no-sqlite `core` clippy + `cli`
  tests, and heavy daemon invariants).
- **Heavy daemon invariants:** `crates/daemon/tests/inv_*.rs` (`inv_flood`, `inv_many_sessions`,
  `inv_slow_client`) are `#[ignore]`d to keep everyday runs fast; run them explicitly with
  `-- --ignored` or via `./scripts/ci.sh`.
- **Regression tests:** call the actual code path that had the bug (a unit test in the module for
  a private function), not just a new helper. Revert the fix line once and confirm the test fails.
- **UI PNG snapshots:** `cargo test -p protoagent-ui --bin protoagent-ui snapshots` renders real
  screens from `crates/ui/tests/fixtures/live.json`. To re-record changed baselines, delete the
  stale PNGs in `crates/ui/tests/snapshots/`, rerun, and visually inspect every changed PNG before
  committing. Never resolve PNG conflicts with `ours`/`theirs`.
- **`wgpu` tests:** skip silently without an adapter; run with `--nocapture` and confirm there is
  no `"skipped"` line.
- **`git commit` in tests:** always configure `user.name`, `user.email`, and
  `commit.gpgsign=false`.
- **Dependencies (`ARCHITECTURE.md` §5.4):** do not add new test crates when `std`, workspace
  helpers, or existing dev-dependencies cover the need.

## Unit Tests

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addition_works() {
        assert_eq!(2 + 2, 4);
    }

    #[test]
    #[should_panic(expected = "division by zero")]
    fn divide_by_zero_panics() {
        let _ = 10 / 0; // replace with the function under test
    }

    #[test]
    fn result_returning_test() -> anyhow::Result<()> {
        let parsed: u16 = "8080".parse()?;
        assert_eq!(parsed, 8080);
        Ok(())
    }

    #[test]
    #[ignore]
    fn heavy_invariant() {
        // Run with: cargo test -- --ignored
    }
}
```

## Integration Tests

```rust
// tests/integration_test.rs
#[test]
fn full_workflow() {
    // Exercise the crate's public API or binary end to end.
}

// tests/common/mod.rs — shared setup helpers
pub fn setup_temp_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("protoagent-{label}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
```

## Test Fixtures and RAII Cleanup

```rust
use std::path::PathBuf;

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "protoagent-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn file_roundtrip() {
    let dir = TestDir::new("roundtrip");
    let file = dir.path.join("sample.txt");
    std::fs::write(&file, "content").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "content");
}
```

## Async Tests (`crates/ui` Only)

```rust
#[tokio::test]
async fn ui_async_timeout() {
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        async { 42 },
    )
    .await;
    assert_eq!(result.unwrap(), 42);
}
```

## Best Practices

- Keep unit tests in `#[cfg(test)] mod tests` close to the code under test
- Verify regression tests fail when the fix line is reverted
- Test edge cases (empty inputs, multi-byte UTF-8, max bounds, peer disconnect)
- Run `cargo clippy --workspace --all-targets -- -D warnings` so test code stays lint-clean
- Always run `cargo test -p protoagent-cli` separately to verify the `--no-default-features`
  (`no-sqlite`) build graph
- Clean up temp dirs via RAII `Drop` guards
- Do not introduce timing-fragile asserts without checking existing poll intervals first
