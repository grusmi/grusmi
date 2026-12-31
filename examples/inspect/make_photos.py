import struct
import sys
import zlib
from pathlib import Path

WIDTH = 160
HEIGHT = 120
DEFAULT_TARGET = Path(__file__).parent / "files" / "photos"

WALL, BOX, TAPE, HOLE = range(4)
COLORS = [(226, 230, 234), (181, 129, 74), (222, 190, 140), (28, 22, 18)]
PIXELS_PER_BYTE = 4
LARGEST_BLOCK = 65_535


def intact(x, y):
    if not (30 <= x < 130 and 30 <= y < 105):
        return WALL
    return TAPE if 74 <= x < 86 else BOX


def damaged(x, y):
    is_torn = 92 <= x < 128 and abs(y - 62) * 2 < x - 90
    is_crushed = y < 30 + max(0, 24 - abs(x - 52))
    if intact(x, y) == WALL or is_crushed:
        return WALL
    return HOLE if is_torn else intact(x, y)


def rows(paint):
    for y in range(HEIGHT):
        row = bytearray([0])
        for start in range(0, WIDTH, PIXELS_PER_BYTE):
            packed = 0
            for x in range(start, start + PIXELS_PER_BYTE):
                packed = packed << 2 | paint(x, y)
            row.append(packed)
        yield bytes(row)


def stored(data):
    if len(data) > LARGEST_BLOCK:
        raise ValueError("the photo does not fit in one block")
    size = len(data)
    block = struct.pack("<BHH", 1, size, size ^ 0xFFFF) + data
    return b"\x78\x01" + block + struct.pack(">I", zlib.adler32(data))


def chunk(kind, body):
    check = zlib.crc32(kind + body)
    return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", check)


def png(paint):
    header = struct.pack(">IIBBBBB", WIDTH, HEIGHT, 2, 3, 0, 0, 0)
    palette = b"".join(bytes(color) for color in COLORS)
    return b"".join(
        [
            b"\x89PNG\r\n\x1a\n",
            chunk(b"IHDR", header),
            chunk(b"PLTE", palette),
            chunk(b"IDAT", stored(b"".join(rows(paint)))),
            chunk(b"IEND", b""),
        ]
    )


def main():
    target = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_TARGET
    target.mkdir(parents=True, exist_ok=True)
    for name, paint in [("intact.png", intact), ("damaged.png", damaged)]:
        (target / name).write_bytes(png(paint))


if __name__ == "__main__":
    main()
