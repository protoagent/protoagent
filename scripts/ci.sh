#!/usr/bin/env bash
# protoagent CI: Rust workspace
set -euo pipefail
cd "$(dirname "$0")/.."

echo "== fmt =="
cargo fmt --check --all

echo "== arch-check =="
./scripts/arch-check.sh

echo "== build =="
cargo build --workspace

echo "== clippy =="
cargo clippy --workspace --all-targets -- -D warnings

echo "== test =="
cargo test --workspace

# the CLI builds core without `sqlite`; in the workspace build the daemon and the UI turn it back
# on (feature unification), so check that build on its own
echo "== no-sqlite =="
cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings
cargo test -p protoagent-cli

# heavy invariants are #[ignore]d to keep the everyday run fast; throughput (also ignored) is a
# manual release measurement and stays out
echo "== heavy invariants =="
cargo test -p protoagent-daemon --test inv_flood --test inv_many_sessions --test inv_slow_client -- --ignored

echo "== CI OK =="
