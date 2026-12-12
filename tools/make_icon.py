"""Make the app icons from the logo (default assets/disk-sweeper2.png, or the path given).

The logo is a rounded square on an opaque black background: the black outside
the rounded corners is made transparent (flood fill from the image edges, then a
1 px soft edge). Writes:
  assets/icon.ico  16/24/32/48/64/256 px (exe icon, embedded by build.rs)
  assets/icon.png  256 px (window/taskbar icon and the header logo)

Run: python tools/make_icon.py [logo.png]   (needs Pillow)
"""
from collections import deque
from pathlib import Path

from PIL import Image, ImageFilter

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "assets" / "disk-sweeper2.png"


def transparent_corners(im: Image.Image) -> Image.Image:
    im = im.convert("RGBA")
    w, h = im.size
    px = im.load()
    dark = lambda p: max(p[:3]) < 48
    outside = Image.new("L", (w, h), 0)
    out = outside.load()
    q = deque((x, y) for x in range(w) for y in (0, h - 1))
    q.extend((x, y) for y in range(h) for x in (0, w - 1))
    while q:
        x, y = q.popleft()
        if out[x, y] or not dark(px[x, y]):
            continue
        out[x, y] = 255
        for nx, ny in ((x + 1, y), (x - 1, y), (x, y + 1), (x, y - 1)):
            if 0 <= nx < w and 0 <= ny < h and not out[nx, ny]:
                q.append((nx, ny))
    # Grow by 1 px (the dark anti-aliased rim) and soften the edge.
    outside = outside.filter(ImageFilter.MaxFilter(3)).filter(ImageFilter.GaussianBlur(1.2))
    alpha = outside.point(lambda v: 255 - v)
    im.putalpha(alpha)
    return im


def main() -> None:
    import sys
    src = Path(sys.argv[1]) if len(sys.argv) > 1 else SRC
    im = transparent_corners(Image.open(src))
    big = im.resize((256, 256), Image.LANCZOS)
    big.save(ROOT / "assets" / "icon.png")
    im.save(ROOT / "assets" / "icon.ico", sizes=[(s, s) for s in (16, 24, 32, 48, 64, 256)])
    print("wrote assets/icon.png and assets/icon.ico")


if __name__ == "__main__":
    main()
