"""Draws the app icon, the woven triangle on the raised panel grey: icon.png and icon.ico.

Run from this folder with `py icon.py` (Pillow), then remake icon.res (docs/viewer.md).
The small sizes are drawn with a larger weave and thicker bands, so they stay a
triangle and not a smudge.
"""

import io
import struct

from PIL import Image, ImageDraw

# Everything below is in a 64-unit square.
TILE = "#16171c"  # the viewer's raised panel grey
TILE_MARGIN = 2
TILE_RADIUS = 15
# The triangle's corners, in its own 64-unit box, and its bands in draw order: each lies
# over the one before, and the first is drawn again at its start to lie over the last.
A, B, C = (14, 10), (54, 32), (14, 54)
BANDS = [(A, B, "#38bdf8"), (B, C, "#4f8cff"), (C, A, "#1d4ed8")]
REDRAWN = 0.3  # how much of the first band is drawn again

ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
SUPERSAMPLE = 8


def weave_for(size):
    """Where the triangle's box sits on the tile and how thick a band is, for `size` px."""
    if size <= 20:
        return 6, 11
    if size <= 24:
        return 7, 10
    return 9, 9


def draw(size):
    scale = size * SUPERSAMPLE / 64
    big = Image.new("RGBA", (round(64 * scale),) * 2, (0, 0, 0, 0))
    pen = ImageDraw.Draw(big)
    edge = TILE_MARGIN * scale
    pen.rounded_rectangle(
        (edge, edge, 64 * scale - edge, 64 * scale - edge), TILE_RADIUS * scale, fill=TILE
    )
    inset, band = weave_for(size)
    box = (64 - 2 * inset) / 64

    def at(point):
        return ((inset + point[0] * box) * scale, (inset + point[1] * box) * scale)

    width = band * box * scale

    def line(start, end, colour):
        start, end = at(start), at(end)
        pen.line((start, end), fill=colour, width=round(width))
        for x, y in (start, end):
            r = width / 2
            pen.ellipse((x - r, y - r, x + r, y + r), fill=colour)

    for start, end, colour in BANDS:
        line(start, end, colour)
    start, end, colour = BANDS[0]
    line(start, (start[0] + (end[0] - start[0]) * REDRAWN, start[1] + (end[1] - start[1]) * REDRAWN), colour)
    return big.resize((size, size), Image.LANCZOS)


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
    draw(1024).save("icon.png")
    with open("icon.ico", "wb") as f:
        f.write(ico([draw(size) for size in ICO_SIZES]))
