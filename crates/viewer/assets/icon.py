"""Draws the logo and makes the app icon from it: logo.png, icon.png and icon.ico.

The logo is a white open loop on nothing, opening at the lower right as a lowercase e
does, its top end turning in as a short bar. Every size is drawn from the shape itself.
Run from this folder with `py icon.py` (Pillow), then remake icon.res (docs/viewer.md).
"""

import io
import math
import struct

from PIL import Image, ImageDraw

# The shape, on a grid of 100: a ring and the bar its top end turns into, drawn with round
# ends. The ring runs clockwise from the opening's lower edge round to the bar's height.
CENTRE, RADIUS, STROKE = 50, 36, 15
OPENING = 54  # degrees, clockwise from the bar to where the ring ends below it
BAR = 24  # how far the bar reaches in from the ring
EXTENT = 2 * RADIUS + STROKE  # the shape's width and height

MARGIN = 0.06  # of the square's side, on each side of the logo
SUPERSAMPLE = 8

WHITE = (255, 255, 255, 255)

ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 256]


def draw(size, margin=MARGIN):
    """The logo on a clear square of that size, filling all but the margin."""
    big = size * SUPERSAMPLE
    unit = big * (1 - 2 * margin) / EXTENT
    offset = big / 2 - CENTRE * unit

    def at(x, y):
        return (offset + x * unit, offset + y * unit)

    def round_end(x, y):
        r = STROKE / 2 * unit
        cx, cy = at(x, y)
        pen.ellipse((cx - r, cy - r, cx + r, cy + r), fill=WHITE)

    def on_ring(degrees, radius=RADIUS):
        a = math.radians(degrees)
        return (CENTRE + radius * math.cos(a), CENTRE + radius * math.sin(a))

    picture = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    pen = ImageDraw.Draw(picture)
    angles = [OPENING + (360 - OPENING) * i / 720 for i in range(721)]
    outer = [at(*on_ring(a, RADIUS + STROKE / 2)) for a in angles]
    inner = [at(*on_ring(a, RADIUS - STROKE / 2)) for a in reversed(angles)]
    pen.polygon(outer + inner, fill=WHITE)
    round_end(*on_ring(OPENING))
    end = CENTRE + RADIUS
    top, bottom = at(end - BAR, CENTRE - STROKE / 2), at(end, CENTRE + STROKE / 2)
    pen.rectangle((*top, *bottom), fill=WHITE)
    round_end(end - BAR, CENTRE)
    round_end(end, CENTRE)
    return picture.resize((size, size), Image.LANCZOS)


def bitmap(picture):
    """An icon file's picture as Windows' own bitmap: BGRA rows bottom up, then a mask."""
    size = picture.width
    header = struct.pack("<IiiHHIIiiII", 40, size, size * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    rows = b"".join(
        bytes(b for x in range(size) for b in _bgra(picture.getpixel((x, y))))
        for y in reversed(range(size))
    )
    mask_row = ((size + 31) // 32) * 4
    return header + rows + bytes(mask_row * size)


def _bgra(pixel):
    r, g, b, a = pixel
    return b, g, r, a


def ico(pictures):
    entries, blobs = [], []
    offset = 6 + 16 * len(pictures)
    for picture in pictures:
        size = picture.width
        if size >= 256:
            out = io.BytesIO()
            picture.save(out, "PNG")
            blob = out.getvalue()
        else:
            blob = bitmap(picture)
        entries.append(struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(blob), offset))
        blobs.append(blob)
        offset += len(blob)
    return struct.pack("<HHH", 0, 1, len(pictures)) + b"".join(entries) + b"".join(blobs)


if __name__ == "__main__":
    draw(1024, margin=0).save("logo.png")
    draw(1024).save("icon.png")
    with open("icon.ico", "wb") as f:
        f.write(ico([draw(size) for size in ICO_SIZES]))
