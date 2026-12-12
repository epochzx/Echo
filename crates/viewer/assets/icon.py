"""Makes the app icon from the logo, logo.png, as it is: icon.png and icon.ico.

logo.png is the grey play triangle trimmed to its edges, on nothing. It is centred on a
clear square with a thin margin and made at each size straight from the full picture.
Run from this folder with `py icon.py` (Pillow), then remake icon.res (docs/viewer.md).
"""

import io
import struct

from PIL import Image

MARGIN = 0.06  # of the square's side, on each side of the logo

ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 256]


def square():
    """The logo centred on a clear square, its longer side filling all but the margin."""
    logo = Image.open("logo.png").convert("RGBA")
    side = int(max(logo.size) / (1 - 2 * MARGIN))
    whole = Image.new("RGBA", (side, side), (0, 0, 0, 0))
    whole.paste(logo, ((side - logo.width) // 2, (side - logo.height) // 2), logo)
    return whole


def draw(size, whole=None):
    return (whole or square()).resize((size, size), Image.LANCZOS)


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
    whole = square()
    draw(1024, whole).save("icon.png")
    with open("icon.ico", "wb") as f:
        f.write(ico([draw(size, whole) for size in ICO_SIZES]))
