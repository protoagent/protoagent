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
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)

cargo build --release --workspace

C="$APP/Contents"
install -d "$C/MacOS" "$C/Resources" "$BIN"
# install replaces the file: a running daemon keeps its old binary and the window offers a restart
install -m755 target/release/protoagent target/release/protoagentd target/release/protoagent-ui "$C/MacOS/"
sed "s/@VERSION@/$VERSION/g" packaging/Info.plist > "$C/Info.plist"

# icon: the Linux svg with the margin of the Mac icon grid (the body is ~80% of the canvas)
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
grep -q 'viewBox="0 0 64 64"' packaging/protoagent.svg || { echo "packaging/protoagent.svg: expected viewBox 0 0 64 64" >&2; exit 1; }
sed 's/viewBox="0 0 64 64"/width="1024" height="1024" viewBox="-7.8 -7.8 79.6 79.6"/' \
    packaging/protoagent.svg > "$WORK/icon.svg"
sips -s format png "$WORK/icon.svg" --out "$WORK/icon.png" >/dev/null
mkdir "$WORK/protoagent.iconset"
for s in 16 32 128 256 512; do
    sips -z "$s" "$s" "$WORK/icon.png" --out "$WORK/protoagent.iconset/icon_${s}x${s}.png" >/dev/null
    sips -z $((s * 2)) $((s * 2)) "$WORK/icon.png" --out "$WORK/protoagent.iconset/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$WORK/protoagent.iconset" -o "$C/Resources/protoagent.icns"

# Apple Silicon runs signed code only: sign the bundle as a whole after its files changed
codesign --force --deep --sign - "$APP"
# the CLI on PATH; it finds protoagentd next to its real path, inside the bundle
ln -sf "$C/MacOS/protoagent" "$BIN/protoagent"
# Finder, Spotlight and the Dock pick up the new bundle and icon
LSREG=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
[ -x "$LSREG" ] && "$LSREG" -f "$APP" || true

echo "installed $APP; CLI linked to $BIN/protoagent (make sure $BIN is on PATH)"
