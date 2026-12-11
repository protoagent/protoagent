#!/usr/bin/env bash
# Build release and install for the current user: binaries, .desktop entry, icon.
# The three binaries go to one directory — clients start protoagentd from next to themselves.
# --headless: only protoagent and protoagentd (a remote node): no window, no wayland/xkbcommon.
set -euo pipefail
cd "$(dirname "$0")/.."

BIN="${PREFIX:-$HOME/.local}/bin"
SHARE="${XDG_DATA_HOME:-$HOME/.local/share}"

if [ "${1:-}" = --headless ]; then
    cargo build --release -p protoagent-cli -p protoagent-daemon
    install -d "$BIN"
    install -m755 target/release/protoagent target/release/protoagentd "$BIN/"
    echo "installed protoagent and protoagentd to $BIN"
    exit 0
fi

cargo build --release --workspace
install -d "$BIN" "$SHARE/applications" "$SHARE/icons/hicolor/scalable/apps"
# install replaces the file: a running daemon keeps its old binary and the window offers a restart
install -m755 target/release/protoagent target/release/protoagentd target/release/protoagent-ui "$BIN/"
install -m644 packaging/protoagent.desktop "$SHARE/applications/protoagent.desktop"
install -m644 packaging/protoagent.svg "$SHARE/icons/hicolor/scalable/apps/protoagent.svg"
command -v update-desktop-database >/dev/null && update-desktop-database "$SHARE/applications" || true

echo "installed to $BIN (make sure it is on PATH)"
