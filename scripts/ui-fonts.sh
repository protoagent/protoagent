#!/usr/bin/env bash
# Builds crates/ui/assets/fonts/GeistUi-*.ttf: Geist plus every symbol the UI draws that Geist
# lacks. Without them iced falls back to system fonts, which differ per OS (snapshots too).
# Symbols come from JetBrains Mono (already embedded), else Noto Sans Symbols/Symbols 2/Math.
#
#   scripts/ui-fonts.sh        # needs python3; NOTO_DIR defaults to Debian/Ubuntu fonts-noto
#
# Rerun it when `ui_glyphs_are_embedded` fails. Noto and Geist are OFL (see Geist-OFL.txt).
set -euo pipefail
cd "$(dirname "$0")/.."
NOTO_DIR=${NOTO_DIR:-/usr/share/fonts/truetype/noto}
F=crates/ui/assets/fonts
VENV=${TMPDIR:-/tmp}/protoagent-fonttools
[ -x "$VENV/bin/pyftmerge" ] || { python3 -m venv "$VENV" && "$VENV/bin/pip" -q install fonttools; }
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

"$VENV/bin/python" - "$F" "$NOTO_DIR" "$WORK" <<'EOF'
import pathlib, subprocess, sys
from fontTools.ttLib import TTFont
fonts, noto, work = map(pathlib.Path, sys.argv[1:])
bin_ = pathlib.Path(sys.executable).parent

# the same scan as the `ui_glyphs_are_embedded` test: symbols in UI source outside comments
text = ""
for p in pathlib.Path("crates/ui/src").rglob("*.rs"):
    for line in p.read_text().splitlines():
        text += line.split("//")[0]
need = sorted({c for c in text if 0x2000 <= ord(c) < 0x2E80})

sources = [fonts / "JetBrainsMono-Regular.ttf", noto / "NotoSansSymbols2-Regular.ttf",
           noto / "NotoSansMath-Regular.ttf", noto / "NotoSansSymbols-Regular.ttf"]
cmaps = {s: set(TTFont(s).getBestCmap()) for s in sources}
for weight in ["Regular", "SemiBold", "Italic", "SemiBoldItalic"]:
    geist = fonts / f"Geist-{weight}.ttf"
    have = set(TTFont(geist).getBestCmap())
    by_src = {}
    for c in need:
        if ord(c) in have:
            continue
        src = next((s for s in sources if ord(c) in cmaps[s]), None)
        if src is None:
            sys.exit(f"no source font has {c!r} (U+{ord(c):04X})")
        by_src.setdefault(src, "")
        by_src[src] += c
    parts = []
    for i, (src, chars) in enumerate(by_src.items()):
        out = work / f"{weight}-{i}.ttf"
        subprocess.run([bin_ / "pyftsubset", src, f"--text={chars}", "--layout-features=",
                        "--no-hinting", f"--output-file={out}"], check=True)
        parts.append(out)
    out = fonts / f"GeistUi-{weight}.ttf"
    subprocess.run([bin_ / "pyftmerge", geist, *parts, f"--output-file={out}"], check=True)
    # the merge keeps the tallest metrics (Noto Math): restore Geist's, or every line grows
    merged, orig = TTFont(out), TTFont(geist)
    for k in ["ascent", "descent", "lineGap"]:
        setattr(merged["hhea"], k, getattr(orig["hhea"], k))
    for k in ["sTypoAscender", "sTypoDescender", "sTypoLineGap", "usWinAscent", "usWinDescent"]:
        setattr(merged["OS/2"], k, getattr(orig["OS/2"], k))
    merged.save(out)
    print(weight, "+", "".join(by_src.values()))
EOF
