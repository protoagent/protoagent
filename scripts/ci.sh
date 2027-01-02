#!/usr/bin/env bash
# protoagent CI: Rust workspace
set -euo pipefail
cd "$(dirname "$0")/.."

if [ -d "$HOME/.cargo/bin" ] && [[ ":$PATH:" != *":$HOME/.cargo/bin:"* ]]; then
    export PATH="$PATH:$HOME/.cargo/bin"
fi

USE_NEXTEST=0
if cargo nextest --version >/dev/null 2>&1; then
    USE_NEXTEST=1
fi

echo "== fmt =="
cargo fmt --check --all

echo "== arch-check =="
./scripts/arch-check.sh

echo "== build =="
cargo build --workspace

echo "== clippy =="
cargo clippy --workspace --all-targets -- -D warnings

echo "== test =="
if [ "$USE_NEXTEST" -eq 1 ]; then
    PROTOAGENT_TEST_SKIP_DAEMON_BUILD=1 cargo nextest run --profile ci --workspace
    # cargo-nextest does not execute doctests; run them explicitly.
    echo "== doctests =="
    cargo test --workspace --doc
else
    echo "cargo-nextest not installed; falling back to cargo test"
    PROTOAGENT_TEST_SKIP_DAEMON_BUILD=1 cargo test --workspace
fi

# the CLI builds core without `sqlite`; in the workspace build the daemon and the UI turn it back
# on (feature unification), so check that build on its own
echo "== no-sqlite =="
cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings
if [ "$USE_NEXTEST" -eq 1 ]; then
    PROTOAGENT_TEST_SKIP_DAEMON_BUILD=1 cargo nextest run --profile ci -p protoagent-cli
else
    PROTOAGENT_TEST_SKIP_DAEMON_BUILD=1 cargo test -p protoagent-cli
fi

# heavy invariants are #[ignore]d to keep the everyday run fast; throughput (also ignored) is a
# manual release measurement and stays out. Run via `cargo test` so each binary runs sequentially
# without competing for CPU/RSS across tests.
echo "== heavy invariants =="
cargo test -p protoagent-daemon --test inv_flood --test inv_many_sessions --test inv_slow_client -- --ignored

echo "== CI OK =="
