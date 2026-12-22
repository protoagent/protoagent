#!/usr/bin/env bash
# CI gate for the feature-wave pipeline (matches .github/workflows/ci.yml).
set -euo pipefail

if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.cargo/bin/cargo" ]; then
    export PATH="$HOME/.cargo/bin:$PATH"
fi

echo "== arch-check =="
./scripts/arch-check.sh

echo "== fmt =="
cargo fmt --all --check

echo "== clippy (workspace) =="
cargo clippy --workspace --all-targets -- -D warnings

echo "== clippy (core no-sqlite) =="
cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings

echo "== test (workspace) =="
env -u CLAUDE_CODE_SESSION_ID cargo test --workspace

echo "== test (cli no-sqlite) =="
env -u CLAUDE_CODE_SESSION_ID cargo test -p protoagent-cli

echo "== gate OK =="
