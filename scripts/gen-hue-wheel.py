#!/usr/bin/env python3
"""Regenerate the colour-picker wheel asset.

   python3 scripts/gen-hue-wheel.py

Writes crates/configurator/ui/palette/hue-wheel.png: hue by angle (red at 3
o'clock, increasing anticlockwise), saturation by radius, value fixed at 1.
The picker scales brightness separately, so the wheel stays a pure hue/sat
plane. 256 px keeps it ~17 KB and readable at the picker's 220 px size.
"""
import colorsys
import math

from PIL import Image

SIZE = 256
RADIUS = SIZE / 2 - 1
OUT = "crates/configurator/ui/palette/hue-wheel.png"


def main() -> None:
    image = Image.new("RGBA", (SIZE, SIZE), (0, 0, 0, 0))
    pixels = image.load()
    for y in range(SIZE):
        for x in range(SIZE):
            dx = x - (SIZE - 1) / 2
            dy = y - (SIZE - 1) / 2
            r = math.hypot(dx, dy)
            if r > RADIUS:
                continue
            hue = (math.degrees(math.atan2(-dy, dx)) % 360) / 360.0
            sat = min(1.0, r / RADIUS)
            red, green, blue = colorsys.hsv_to_rgb(hue, sat, 1.0)
            alpha = 255 if r < RADIUS - 1.0 else int(255 * (RADIUS - r))
            pixels[x, y] = (
                int(red * 255),
                int(green * 255),
                int(blue * 255),
                max(0, alpha),
            )
    image.save(OUT, optimize=True)


if __name__ == "__main__":
    main()
