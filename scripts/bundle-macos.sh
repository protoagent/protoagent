#!/usr/bin/env bash
# Assemble a signed protoagent.app bundle from already-built release binaries.
# Usage: scripts/bundle-macos.sh <dest.app> [bin-dir]
set -euo pipefail
cd "$(dirname "$0")/.."
[ "$(uname)" = Darwin ] || { echo "bundle-macos.sh runs on macOS only" >&2; exit 1; }

APP="${1:?usage: bundle-macos.sh <dest.app> [bin-dir]}"
BIN_DIR="${2:-target/release}"
VERSION="${VERSION:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}"

C="$APP/Contents"
install -d "$C/MacOS" "$C/Resources"
# install replaces the file: a running daemon keeps its old binary and the window offers a restart
install -m755 "$BIN_DIR/protoagent" "$BIN_DIR/protoagentd" "$BIN_DIR/protoagent-ui" "$C/MacOS/"
install -m644 LICENSE "$C/Resources/LICENSE"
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
codesign --force --deep --sign "${CODESIGN_IDENTITY:--}" "$APP"
