#!/usr/bin/env bash
# CI gate for the feature-wave pipeline (matches .github/workflows/ci.yml).
set -euo pipefail

if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.cargo/bin/cargo" ]; then
    export PATH="$HOME/.cargo/bin:$PATH"
fi

# Tests that skip themselves count as passed. They print `<reason>, skipped` or
# `<test>: skipped, <reason>`; the engine takes the list from unverified-<step>.txt, shows it at the
# approve gate and passes it on to later steps.
TEST_LOG="$(mktemp)"
trap 'rm -f "$TEST_LOG"' EXIT

run_tests() {
    env -u CLAUDE_CODE_SESSION_ID cargo test "$@" -- --show-output 2>&1 | tee -a "$TEST_LOG"
}

report_skipped() {
    [ -n "${PROTOAGENT_RUN_DIR:-}" ] || return 0
    awk '/^---- .* stdout ----$/ { name = $2; next }
         /(: |, )skipped(,|$)/ { print (index($0, name) == 1 ? "" : name ": ") $0 }' "$TEST_LOG" \
        | sort -u > "$PROTOAGENT_RUN_DIR/unverified-${PROTOAGENT_STEP:-gate}.txt"
}

echo "== arch-check =="
./scripts/arch-check.sh

echo "== fmt =="
cargo fmt --all --check

echo "== clippy (workspace) =="
cargo clippy --workspace --all-targets -- -D warnings

echo "== clippy (core no-sqlite) =="
cargo clippy -p protoagent-core --no-default-features --all-targets -- -D warnings

echo "== test (workspace) =="
run_tests --workspace

echo "== test (cli no-sqlite) =="
run_tests -p protoagent-cli

report_skipped

echo "== gate OK =="
