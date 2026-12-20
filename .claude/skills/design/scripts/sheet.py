#!/usr/bin/env python3
"""Side-by-side comparison sheet of snapshot variants.

    python3 -I sheet.py OUT.png LABEL=PATH [LABEL=PATH ...] [--crop X0,Y0,X1,Y1] [--cols N]

Each PATH is a PNG (a render from target/ui-snapshots/). Images of another size are scaled to
the first one's size first (a whole-UI scale variant renders a smaller viewport), then cropped
to --crop (physical pixels of the 2x render) and laid out in a grid with the label above.
"""
import sys
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont


def label_font(size):
    """The UI's own sans (Cyrillic included) from the repo; PIL's bitmap default has neither the
    size nor the glyphs."""
    repo = Path(__file__).resolve().parents[4]
    for f in (repo / "crates/ui/assets/fonts/Geist-SemiBold.ttf", "DejaVuSans-Bold.ttf"):
        try:
            return ImageFont.truetype(str(f), size)
        except OSError:
            pass
    return ImageFont.load_default(size)


def main(argv):
    out, items, crop, cols = None, [], None, None
    args = iter(argv)
    for a in args:
        if a == "--crop":
            crop = tuple(int(v) for v in next(args).split(","))
        elif a == "--cols":
            cols = int(next(args))
        elif out is None:
            out = a
        else:
            label, _, path = a.partition("=")
            items.append((label, path))
    if not out or not items:
        sys.exit(__doc__)
    imgs = []
    size = None
    for label, path in items:
        im = Image.open(path).convert("RGB")
        size = size or im.size
        if im.size != size:
            im = im.resize(size)
        imgs.append((label, im.crop(crop) if crop else im))
    cols = cols or len(imgs)
    rows = (len(imgs) + cols - 1) // cols
    w, h = imgs[0][1].size
    gap, head = 20, 84
    sheet = Image.new("RGB", (cols * (w + gap) - gap, rows * (h + head)), "white")
    draw = ImageDraw.Draw(sheet)
    for i, (label, im) in enumerate(imgs):
        x, y = (i % cols) * (w + gap), (i // cols) * (h + head)
        # a long label shrinks to its column instead of running into the next one
        size = 48
        font = label_font(size)
        while size > 16 and draw.textlength(label, font=font) > w - 24:
            size -= 2
            font = label_font(size)
        draw.text((x + 12, y + 14), label, fill="black", font=font)
        sheet.paste(im, (x, y + head))
    sheet.save(out)


if __name__ == "__main__":
    main(sys.argv[1:])
