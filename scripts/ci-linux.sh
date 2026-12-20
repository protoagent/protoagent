#!/usr/bin/env bash
# protoagent CI on Linux from a Mac (GitHub CI is off): the steps of scripts/ci.sh in Docker
# `rust:1-bookworm`. The repo is mounted read-only; build output and the cargo registry live in
# named volumes, so later runs are incremental. Clippy runs with --all-targets (tests too),
# which covers ci.sh's plain clippy.
set -uo pipefail
cd "$(dirname "$0")/.."

if ! docker info >/dev/null 2>&1; then
    echo "Docker is not running. Start it: colima start --cpu 4 --memory 8 (or Docker Desktop)" >&2
    exit 2
fi

docker run --rm \
    -v "$PWD":/src:ro \
    -v protoagent-ci-target:/target \
    -v protoagent-ci-registry:/usr/local/cargo/registry \
    -e CARGO_TARGET_DIR=/target \
    -w /src \
    rust:1-bookworm bash -c '
set -uo pipefail
failed=()
step() {
    local name=$1
    shift
    echo "== $name =="
    if "$@"; then
        echo "-- OK: $name"
    else
        echo "-- FAIL: $name"
        failed+=("$name")
    fi
}
step deps sh -c "apt-get update -qq && apt-get install -y -qq libxkbcommon-dev libwayland-dev python3 >/dev/null && rustup component add rustfmt clippy"
step fmt cargo fmt --all --check
step arch ./scripts/arch-check.sh
step build cargo build --workspace --locked
step clippy cargo clippy --workspace --all-targets --locked -- -D warnings
step test cargo test --workspace --locked
# heavy invariants are #[ignore]d to keep the everyday run fast; throughput stays manual
step heavy cargo test -p protoagent-daemon --locked --test inv_flood --test inv_many_sessions --test inv_slow_client -- --ignored
if [ ${#failed[@]} -eq 0 ]; then
    echo "== CI OK =="
else
    echo "== CI FAIL: ${failed[*]} =="
    exit 1
fi
'
