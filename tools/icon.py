"""Draws the icons of the two apps in all sizes: `crates/manager/assets/app.ico`,
the picture that `draw_icon` in `crates/manager/src/tray.rs` has for the
notification area, and `crates/launcher/assets/app.ico`, three faces of a block.

    python tools/icon.py
"""

import struct
import zlib
from pathlib import Path

CRATES = Path(__file__).resolve().parent.parent / "crates"
SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
# `accent` and the white on it of `DESIGN.md`.
GROUND, MARK = (0x3D, 0x5F, 0xF0), (0xFF, 0xFF, 0xFF)
# How fine each point is looked at, on each side.
FINE = 8


# The faces of the launcher's block, each with how much of the white it has.
FACES = [
    (1.0, [(16, 5.5), (25.5, 10.6), (16, 15.7), (6.5, 10.6)]),
    (0.72, [(6.5, 12.3), (15.2, 17), (15.2, 26.6), (6.5, 21.9)]),
    (0.45, [(25.5, 12.3), (16.8, 17), (16.8, 26.6), (25.5, 21.9)]),
]


def outside(x, y):
    """Whether a point of a picture, which is 32 wide, is off its ground."""
    dx = max(7.5 - x, x - 24.5, 0)
    dy = max(7.5 - y, y - 24.5, 0)
    return dx * dx + dy * dy > 7.5 * 7.5


def manager(x, y):
    """The color at a point of the manager's picture. None is outside."""
    if outside(x, y):
        return None
    bar = 7 <= x < 25 and (8 <= y < 14 or 18 <= y < 24)
    lamp = 10 <= x < 13 and (10 <= y < 12 or 20 <= y < 22)
    return MARK if bar and not lamp else GROUND


def within(x, y, corners):
    """Whether a point is inside the outline that these corners make."""
    found = False
    for (ax, ay), (bx, by) in zip(corners, corners[1:] + corners[:1]):
        if (ay > y) != (by > y) and x < ax + (y - ay) * (bx - ax) / (by - ay):
            found = not found
    return found


def launcher(x, y):
    """The color at a point of the launcher's picture. None is outside."""
    if outside(x, y):
        return None
    for much, corners in FACES:
        if within(x, y, corners):
            return tuple(round(g + (m - g) * much) for g, m in zip(GROUND, MARK))
    return GROUND


def pixels(color, side):
    """Rows of (red, green, blue, alpha), from the top."""
    step = 32 / side / FINE
    rows = []
    for y in range(side):
        row = []
        for x in range(side):
            seen = [color((x * FINE + i + 0.5) * step, (y * FINE + j + 0.5) * step)
                    for i in range(FINE) for j in range(FINE)]
            inside = [c for c in seen if c]
            mean = [round(sum(c[k] for c in inside) / max(len(inside), 1)) for k in range(3)]
            row.append((*mean, round(255 * len(inside) / len(seen))))
        rows.append(row)
    return rows


def png(side, rows):
    def part(name, data):
        return struct.pack(">I", len(data)) + name + data + struct.pack(">I", zlib.crc32(name + data))

    data = b"".join(b"\0" + b"".join(bytes(pixel) for pixel in row) for row in rows)
    return (b"\x89PNG\r\n\x1a\n" + part(b"IHDR", struct.pack(">2I5B", side, side, 8, 6, 0, 0, 0))
            + part(b"IDAT", zlib.compress(data, 9)) + part(b"IEND", b""))


def bitmap(side, rows):
    head = struct.pack("<3I2H6I", 40, side, side * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    body = b"".join(bytes((b, g, r, a)) for row in reversed(rows) for r, g, b, a in row)
    # The mask, which says nothing beside the alpha.
    return head + body + bytes((side + 31) // 32 * 4 * side)


def icon(color):
    """A whole `.ico` file of the picture that `color` says."""
    images = [(png if side == 256 else bitmap)(side, pixels(color, side)) for side in SIZES]
    at = 6 + 16 * len(SIZES)
    head = struct.pack("<3H", 0, 1, len(SIZES))
    for side, image in zip(SIZES, images):
        head += struct.pack("<4B2H2I", side % 256, side % 256, 0, 0, 1, 32, len(image), at)
        at += len(image)
    return head + b"".join(images)


def main():
    for app, color in (("manager", manager), ("launcher", launcher)):
        out = CRATES / app / "assets" / "app.ico"
        out.parent.mkdir(exist_ok=True)
        out.write_bytes(icon(color))


if __name__ == "__main__":
    main()
