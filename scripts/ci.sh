#!/usr/bin/env bash
# protoagent CI: Rust workspace
set -euo pipefail
cd "$(dirname "$0")/../rust"

echo "== fmt =="
cargo fmt --check --all

echo "== build =="
cargo build --workspace

echo "== clippy =="
cargo clippy --workspace -- -D warnings

echo "== test =="
cargo test --workspace

echo "== CI OK =="
