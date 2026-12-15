#!/usr/bin/env bash
# Build release and install protoagent.app for the current user, and link the CLI onto PATH.
# The three binaries sit together in Contents/MacOS: clients start protoagentd, and the Claude
# hooks call protoagent, from next to themselves. Tools: Xcode command line tools (cargo's
# linker); sips, iconutil and codesign come with macOS.
set -euo pipefail
cd "$(dirname "$0")/.."
[ "$(uname)" = Darwin ] || { echo "install-macos.sh runs on macOS only; on Linux use scripts/install.sh" >&2; exit 1; }

APP="${APPS_DIR:-$HOME/Applications}/protoagent.app"
BIN="${PREFIX:-$HOME/.local}/bin"

cargo build --release --workspace
./scripts/bundle-macos.sh "$APP" target/release

install -d "$BIN"
# the CLI on PATH; it finds protoagentd next to its real path, inside the bundle
ln -sf "$APP/Contents/MacOS/protoagent" "$BIN/protoagent"
# Finder, Spotlight and the Dock pick up the new bundle and icon
LSREG=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
[ -x "$LSREG" ] && "$LSREG" -f "$APP" || true

echo "installed $APP; CLI linked to $BIN/protoagent (make sure $BIN is on PATH)"
