#!/usr/bin/env python3
"""Build every Sidecar app icon from one source drawing, design/app-icon.svg.

    python3 design/build_app_icon.py           # writes the SVGs, the PNGs and the sprite symbol
    python3 design/build_app_icon.py --check   # CI: fails if a committed SVG is out of date

The source is the mark alone, black on a transparent 1080 x 1080 canvas. This script puts it
on the Radix indigo tile (step 9, the dashboard's accent fill) and writes:

  static/icon.svg               favicon fallback and manifest "any" icon (the source's line weight)
  static/icon-small.svg         browser-tab favicon: heavier lines so they survive 16-32 px
  static/icon-192.png, -512     manifest icons, rounded tile with transparent corners
  static/icon-maskable-*.png    full-bleed square, mark shrunk into the 80% safe circle
  static/apple-touch-icon.png   180 px full-bleed square (iOS rounds the corners itself)
  design/icons/sidecar.svg      the mark in currentColor at Lucide's weight, which
                                build_icons.py adds to icons.svg as #sidecar (sidebar, setup page)
  deploy/gadget/drive/*.html.tmpl    the tile inlined between <!-- app-icon:favicon|mark -->
                                and <!-- /app-icon --> (the drive pages open from file://)

PNGs are rendered with headless Chromium ($CHROMIUM, else Playwright's copy or `chromium` on
PATH). --check compares only the SVG text, so CI needs no browser.
"""
import os
import urllib.parse
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SRC = ROOT / "design" / "app-icon.svg"
WEB = ROOT / "crates" / "sidecar-web" / "static"
GLYPH_SYMBOL = ROOT / "design" / "icons" / "sidecar.svg"
DRIVE = ROOT / "deploy" / "gadget" / "drive"

TILE = "#3e63dd"  # Radix indigo 9 = --sc-color-accent-fill in the default palette
MARK = "#ffffff"
SIZE = 1080
CENTER = (533.5, 540.0)  # middle of the mark's bounding box in the source
SRC_STROKE = "24.05"


def shapes(color, stroke):
    """The source's shapes, recoloured, with the line weight changed, and the editor ids dropped."""
    body = re.search(r'<g id="Group">(.*?)</g>', SRC.read_text(), re.S).group(1)
    body = re.sub(r'\s+id="[^"]*"', "", body)
    body = re.sub(r'\s+fill-rule="evenodd"', "", body)
    body = body.replace("#000000", color).replace(f"stroke-width:{SRC_STROKE}", f"stroke-width:{stroke}")
    return " ".join(line.strip() for line in body.strip().splitlines())


def placed(color, stroke, scale):
    """The mark centred on the 1080 canvas at `scale`."""
    cx, cy = CENTER
    t = SIZE / 2
    return (f'<g transform="translate({t:g} {t:g}) scale({scale:g}) translate({-cx:g} {-cy:g})">'
            f"{shapes(color, stroke)}</g>")


def tile_svg(*, stroke=SRC_STROKE, scale=1.08, radius=240, bleed=False):
    rx = "" if bleed else f' rx="{radius}"'
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {SIZE} {SIZE}">'
            f'<rect width="{SIZE}" height="{SIZE}"{rx} fill="{TILE}"/>'
            f"{placed(MARK, stroke, scale)}</svg>\n")


def symbol_svg():
    # Crop to a square round the mark so it fills a 24 px icon box like a Lucide icon.
    # Lucide draws 2-unit lines in a 24-unit box; this box is 690 units, so 690 * 2 / 24 = 57.5.
    side = 690
    x, y = CENTER[0] - side / 2, CENTER[1] - side / 2
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x:g} {y:g} {side} {side}">'
            f'{shapes("currentColor", "57.5")}</svg>\n')


def with_drive_icons(path):
    """A drive page template with its marked icon regions refilled."""
    small = tile_svg(stroke="52", scale=1.2).strip()
    fill = {
        "favicon": f'<link rel="icon" href="data:image/svg+xml,{urllib.parse.quote(small)}">',
        "mark": tile_svg(stroke="40", scale=1.15).strip().replace(
            "<svg ", '<svg class="mark" aria-hidden="true" ', 1),
    }
    text = path.read_text()
    return re.sub(r"(<!-- app-icon:(\w+) -->).*?(<!-- /app-icon -->)",
                  lambda m: m.group(1) + fill[m.group(2)] + m.group(3), text, flags=re.S)


def outputs():
    out = {
        WEB / "icon.svg": tile_svg(),
        WEB / "icon-small.svg": tile_svg(stroke="52", scale=1.2),
        GLYPH_SYMBOL: symbol_svg(),
    }
    for page in sorted(DRIVE.glob("*.html.tmpl")):
        out[page] = with_drive_icons(page)
    return out


PNGS = [  # file, pixels, svg
    ("icon-192.png", 192, lambda: tile_svg()),
    ("icon-512.png", 512, lambda: tile_svg()),
    ("icon-maskable-192.png", 192, lambda: tile_svg(scale=0.86, bleed=True)),
    ("icon-maskable-512.png", 512, lambda: tile_svg(scale=0.86, bleed=True)),
    ("apple-touch-icon.png", 180, lambda: tile_svg(scale=1.0, bleed=True)),
]


def chromium():
    for c in [os.environ.get("CHROMIUM"), "/opt/pw-browsers/chromium-1243/chrome-linux64/chrome",
              shutil.which("chromium"), shutil.which("chromium-browser"), shutil.which("google-chrome")]:
        if c and Path(c).exists():
            return c
    sys.exit("no Chromium found; set CHROMIUM=/path/to/chrome")


def render(svg, px, out):
    with tempfile.TemporaryDirectory() as tmp:
        page = Path(tmp) / "icon.html"
        page.write_text("<!DOCTYPE html><style>html,body{margin:0;background:transparent}"
                        f"svg{{display:block;width:{px}px;height:{px}px}}</style>{svg}")
        subprocess.run([chromium(), "--headless", "--no-sandbox", "--disable-gpu", "--hide-scrollbars",
                        f"--window-size={px},{px}", "--default-background-color=00000000",
                        f"--screenshot={out}", page.as_uri()],
                       check=True, capture_output=True, timeout=60)


def main():
    stale = []
    for path, text in outputs().items():
        if "--check" in sys.argv:
            if not path.exists() or path.read_text() != text:
                stale.append(str(path.relative_to(ROOT)))
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        print("wrote", path.relative_to(ROOT))
    if "--check" in sys.argv:
        if stale:
            sys.exit("out of date, run python3 design/build_app_icon.py: " + ", ".join(stale))
        return
    for name, px, svg in PNGS:
        render(svg(), px, WEB / name)
        print("wrote", (WEB / name).relative_to(ROOT))
    print("now run python3 design/build_icons.py to put #sidecar into icons.svg")


if __name__ == "__main__":
    main()
