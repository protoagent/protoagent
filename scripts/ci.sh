#!/usr/bin/env bash
# protoagent CI: Go-референс + Rust workspace
set -euo pipefail
cd "$(dirname "$0")/.."

echo "== go reference =="
(cd go && go build ./... && go vet ./... && go test ./...)

echo "== rust: fmt =="
cargo fmt --check --all

echo "== rust: build =="
cargo build --workspace

echo "== rust: clippy =="
cargo clippy --workspace -- -D warnings

echo "== rust: test =="
cargo test --workspace

echo "== CI OK =="
