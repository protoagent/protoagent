#!/usr/bin/env sh
# Download and install a prebuilt protoagent release from GitHub Releases.
# Usage:
#   curl -fsSL https://protoagent.app/install.sh | sh
#   curl -fsSL ... | sh -s -- --node             # headless remote node (protoagent + protoagentd only)
#   curl -fsSL ... | sh -s -- --version v0.8.3   # pin a specific tag
set -eu

REPO="${PROTOAGENT_REPO:-protoagent/protoagent}"
PREFIX="${PREFIX:-$HOME/.local}"
APPS_DIR="${APPS_DIR:-$HOME/Applications}"
NODE_ONLY=0
TAG=""

while [ $# -gt 0 ]; do
    case "$1" in
        --node) NODE_ONLY=1 ;;
        --version)
            shift
            TAG="${1:?--version requires a tag, e.g. v0.8.3}"
            ;;
        --prefix)
            shift
            PREFIX="${1:?--prefix requires a directory}"
            ;;
        -h|--help)
            echo "Usage: install-release.sh [--node] [--version vX.Y.Z] [--prefix DIR]"
            exit 0
            ;;
        *)
            echo "unknown option: $1" >&2
            exit 1
            ;;
    esac
    shift
done

OS=$(uname -s)
ARCH=$(uname -m)

case "$OS/$ARCH" in
    Linux/x86_64)
        TARGET="x86_64-unknown-linux-gnu"
        EXT="tar.gz"
        ;;
    Darwin/arm64)
        TARGET="aarch64-apple-darwin"
        EXT="zip"
        ;;
    *)
        echo "unsupported platform: $OS/$ARCH (build from source with scripts/install.sh)" >&2
        exit 1
        ;;
esac

if [ -z "$TAG" ]; then
    # Resolve latest release tag via redirect without hitting the GitHub API rate limit
    FINAL_URL=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/${REPO}/releases/latest")
    TAG="${FINAL_URL##*/}"
    case "$TAG" in
        v*) ;;
        *)
            echo "could not resolve latest release tag from $FINAL_URL" >&2
            exit 1
            ;;
    esac
fi

if [ "$NODE_ONLY" = 1 ] && [ "$OS" = "Linux" ]; then
    ASSET="protoagent-node-${TAG}-${TARGET}.${EXT}"
else
    ASSET="protoagent-${TAG}-${TARGET}.${EXT}"
fi

BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

echo "Downloading ${ASSET} (${TAG})..."
curl -fsSL "${BASE_URL}/${ASSET}" -o "${WORK}/${ASSET}"
curl -fsSL "${BASE_URL}/SHA256SUMS.txt" -o "${WORK}/SHA256SUMS.txt"

EXPECTED=$(awk -v f="$ASSET" '$2 == f { print $1 }' "${WORK}/SHA256SUMS.txt")
if [ -z "$EXPECTED" ]; then
    echo "checksum for ${ASSET} not found in SHA256SUMS.txt" >&2
    exit 1
fi

if command -v sha256sum >/dev/null 2>&1; then
    ACTUAL=$(sha256sum "${WORK}/${ASSET}" | awk '{ print $1 }')
elif command -v shasum >/dev/null 2>&1; then
    ACTUAL=$(shasum -a 256 "${WORK}/${ASSET}" | awk '{ print $1 }')
else
    echo "neither sha256sum nor shasum found; cannot verify download" >&2
    exit 1
fi

if [ "$EXPECTED" != "$ACTUAL" ]; then
    echo "checksum mismatch for ${ASSET}: expected ${EXPECTED}, got ${ACTUAL}" >&2
    exit 1
fi

BIN="${PREFIX}/bin"
mkdir -p "$BIN"

if [ "$OS" = "Linux" ]; then
    mkdir -p "${WORK}/unpack"
    tar -xzf "${WORK}/${ASSET}" -C "${WORK}/unpack"
    if [ "$NODE_ONLY" = 1 ]; then
        install -m755 "${WORK}/unpack/protoagent" "${WORK}/unpack/protoagentd" "$BIN/"
        echo "installed protoagent node (${TAG}) to $BIN"
    else
        SHARE="${XDG_DATA_HOME:-$HOME/.local/share}"
        install -d "$SHARE/applications" "$SHARE/icons/hicolor/scalable/apps"
        install -m755 \
            "${WORK}/unpack/protoagent" \
            "${WORK}/unpack/protoagentd" \
            "${WORK}/unpack/protoagent-ui" \
            "$BIN/"
        install -m644 "${WORK}/unpack/protoagent.desktop" "$SHARE/applications/protoagent.desktop"
        install -m644 "${WORK}/unpack/protoagent.svg" "$SHARE/icons/hicolor/scalable/apps/protoagent.svg"
        if command -v update-desktop-database >/dev/null 2>&1; then
            update-desktop-database "$SHARE/applications" || true
        fi
        if command -v gtk-update-icon-cache >/dev/null 2>&1; then
            gtk-update-icon-cache -f -t "$SHARE/icons/hicolor" || true
        fi
        echo "installed protoagent (${TAG}) to $BIN (make sure it is on PATH)"
        echo "launch UI: protoagent-ui (or open 'protoagent' from your application menu)"
    fi
else
    # macOS: extract protoagent.app and symlink CLI onto PATH.
    # When upgrading an existing bundle directory, swap Contents/ in place so the
    # bundle keeps its inode and macOS Dock bookmarks stay valid.
    mkdir -p "$APPS_DIR" "${WORK}/unpack"
    ditto -x -k "${WORK}/${ASSET}" "${WORK}/unpack"
    APP="${APPS_DIR}/protoagent.app"
    if [ -d "$APP" ] && [ ! -L "$APP" ]; then
        STAGED="${APPS_DIR}/.protoagent.app.contents-new.$$"
        BACKUP="${APPS_DIR}/.protoagent.app.contents-old.$$"
        rm -rf "$STAGED" "$BACKUP"
        if ! mv "${WORK}/unpack/protoagent.app/Contents" "$STAGED" 2>/dev/null; then
            if ! ditto "${WORK}/unpack/protoagent.app/Contents" "$STAGED"; then
                rm -rf "$STAGED"
                exit 1
            fi
        fi
        if [ -e "${APP}/Contents" ] || [ -L "${APP}/Contents" ]; then
            if ! mv "${APP}/Contents" "$BACKUP"; then
                rm -rf "$STAGED"
                exit 1
            fi
        fi
        if ! mv "$STAGED" "${APP}/Contents"; then
            if [ -e "$BACKUP" ] || [ -L "$BACKUP" ]; then
                mv "$BACKUP" "${APP}/Contents" || true
            fi
            rm -rf "$STAGED"
            exit 1
        fi
        rm -rf "$BACKUP"
    else
        rm -rf "$APP"
        mv "${WORK}/unpack/protoagent.app" "$APP"
    fi
    ln -sf "$APP/Contents/MacOS/protoagent" "$BIN/protoagent"
    LSREG=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
    [ -x "$LSREG" ] && "$LSREG" -f "$APP" || true
    echo "installed ${APP} (${TAG}); CLI linked to ${BIN}/protoagent"
    echo "launch UI: open \"${APP}\" (or open 'protoagent' from Applications/Spotlight)"
fi
