#!/usr/bin/env python3
"""Write the SVG of the background of River Pilot's disk image window.

Usage: background.py OUT.svg

It is drawn as the app draws the hosted sign-in's launch card (`.how-promo` in
apps/desktop/src/firstrun.css, OfferTiles in HowItWorks.tsx): the card's
135-degree ground, with its monogram repeated as a pattern that fills
the bottom-right corner and fades out on a straight diagonal toward the top
left. The ground and the monogram are read from that preset, the one file in
crates/core/presets with an offer's ground and the only one to hold the mark, so
the SVG is written to a temporary file by render.sh and never committed.

The app sits on a light panel whose right edge comes to a rounded point
toward Applications, so the panel itself is the arrow, and casts a soft
shadow on the navy where they meet. It carries no words.
Finder always shows the icons' names, and over a background picture it draws
them black, in dark mode as in light: the app's name sits on the light panel,
where it reads, and the Applications link is named a single space, which shows
no name on the navy.

AppKit's SVG renderer draws patterns but not masks, so the fade is the
gradient laid over the pattern again, opaque up to where the pattern starts
to show and clear from where it is at full strength.
"""

import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
PRESETS = HERE.parent.parent / "crates" / "core" / "presets"

WIDTH, HEIGHT = 640, 400
# Where the pattern starts to show along the gradient, and where it is at
# full strength: later than the launch card's mask, so it keeps to the corner.
FADE_FROM, FADE_TO = 0.62, 1.0
TILE_OPACITY = 0.14
# One cell of the pattern, in points: three marks, the second row half a mark
# across, each the 24-unit mark (its art from 4 to 20 down) at 0.625, as
# HowItWorks.tsx draws them, all at 0.8 times the card's size.
SCALE = 0.8
CELL = (20 * SCALE, 32.21 * SCALE)
TILED = [(2.5, 3), (-7.5, 19.1), (12.5, 19.1)]
# The light panel's gradient, from its top left to its bottom right.
PANEL = ("#F4F8FF", "#DCE7FA")
# Icon centres, from layout.py.
APP_AT, APPLICATIONS_AT, ROW = 176, 464, 196


def mix(a, b, t):
    pa = [int(a[i : i + 2], 16) for i in (1, 3, 5)]
    pb = [int(b[i : i + 2], 16) for i in (1, 3, 5)]
    return "#" + "".join(f"{round(x + (y - x) * t):02X}" for x, y in zip(pa, pb))


def colour_at(STOPS, offset):
    for (o0, c0), (o1, c1) in zip(STOPS, STOPS[1:]):
        if o0 <= offset <= o1:
            return mix(c0, c1, (offset - o0) / (o1 - o0))
    return STOPS[-1][1]


def main():
    if len(sys.argv) != 2:
        raise SystemExit("Usage: background.py OUT.svg")
    # Two plain fields, read without a TOML parser: macOS's Python has none.
    found = [p for p in sorted(PRESETS.glob("*.toml")) if re.search(r"^ground = ", p.read_text(), re.M)]
    if len(found) != 1:
        raise SystemExit(f"expected one preset with an offer's ground, found {len(found)}")
    preset = found[0].read_text()
    icon = re.search(r'^icon = "([^"]+)"', preset, re.M).group(1)
    ground = re.findall(r"#[0-9a-fA-F]{6}", re.search(r"^ground = \[([^]]*)\]", preset, re.M).group(1))
    STOPS = [(i / (len(ground) - 1), c) for i, c in enumerate(ground)]

    # The CSS 135-degree gradient line across the window.
    half = (WIDTH + HEIGHT) / 2 * 0.7071
    cx, cy = WIDTH / 2, HEIGHT / 2
    line = f'x1="{cx - half:.1f}" y1="{cy - half:.1f}" x2="{cx + half:.1f}" y2="{cy + half:.1f}"'
    stops = "\n".join(f'      <stop offset="{o}" stop-color="{c}"/>' for o, c in STOPS)
    fade = "\n".join(
        f'      <stop offset="{o}" stop-color="{colour_at(STOPS, o)}" stop-opacity="{a}"/>'
        for o, a in ((0.0, 1), (FADE_FROM, 1), (FADE_TO, 0), (1.0, 0))
    )
    marks = "\n".join(
        f'        <path d="{icon}" transform="scale({SCALE}) translate({x:g} {y - 4 * 0.625:g}) '
        f'scale(0.625)"/>'
        for x, y in TILED
    )
    # The panel's edge: straight from the top and bottom, meeting in a
    # rounded point on the icons' row, about halfway between them.
    top, tip, rise = 262, 338, 36  # x at the top, x of the point, its rounding
    slope = (tip - 14 - top) / (ROW - rise)
    panel = (
        f"M0 0 H{top} L{tip - 14} {ROW - rise} Q{tip} {ROW} {tip - 14} {ROW + rise} "
        f"L{tip - 14 - slope * (HEIGHT - ROW - rise):.1f} {HEIGHT} H0 Z"
    )

    svg = f"""<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}" viewBox="0 0 {WIDTH} {HEIGHT}">
  <defs>
    <linearGradient id="ground" gradientUnits="userSpaceOnUse" {line}>
{stops}
    </linearGradient>
    <linearGradient id="fade" gradientUnits="userSpaceOnUse" {line}>
{fade}
    </linearGradient>
    <pattern id="tiles" patternUnits="userSpaceOnUse" width="{CELL[0]:g}" height="{CELL[1]:g}" fill="#FFFFFF">
{marks}
    </pattern>
    <linearGradient id="panel" x1="0" y1="0" x2="1" y2="1">
      <stop offset="0" stop-color="{PANEL[0]}"/>
      <stop offset="1" stop-color="{PANEL[1]}"/>
    </linearGradient>
    <filter id="soft" x="-50%" y="-50%" width="200%" height="200%">
      <feGaussianBlur stdDeviation="10"/>
    </filter>
  </defs>
  <rect width="{WIDTH}" height="{HEIGHT}" fill="url(#ground)"/>
  <rect width="{WIDTH}" height="{HEIGHT}" fill="url(#tiles)" opacity="{TILE_OPACITY}"/>
  <rect width="{WIDTH}" height="{HEIGHT}" fill="url(#fade)"/>
  <path d="{panel}" fill="#020818" opacity="0.55" filter="url(#soft)" transform="translate(8 0)"/>
  <path d="{panel}" fill="url(#panel)"/>
</svg>
"""
    Path(sys.argv[1]).write_text(svg)


if __name__ == "__main__":
    main()
