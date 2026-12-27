"""Generate PHPDevo app icons (pure Python, no third-party deps).

Outputs to src-tauri/icons/: 32x32.png, 128x128.png, 128x128@2x.png, icon.ico
"""
import os
import struct
import zlib

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src-tauri", "icons")

# 5x7 bitmap glyph "P"
GLYPH = [
    "11110",
    "10001",
    "10001",
    "11110",
    "10000",
    "10000",
    "10000",
]


def lerp(a, b, t):
    return int(round(a + (b - a) * t))


def render(size):
    """Return list of rows, each row is list of (r,g,b,a)."""
    px = [[(0, 0, 0, 0) for _ in range(size)] for _ in range(size)]
    radius = size * 0.18
    for y in range(size):
        for x in range(size):
            # rounded rect mask
            dx = 0.0
            dy = 0.0
            if x < radius:
                dx = radius - x - 0.5
            elif x > size - radius - 1:
                dx = x - (size - radius - 0.5)
            if y < radius:
                dy = radius - y - 0.5
            elif y > size - radius - 1:
                dy = y - (size - radius - 0.5)
            if dx * dx + dy * dy > radius * radius:
                continue
            t = (x + y) / (2.0 * size)
            r = lerp(37, 99, t)
            g = lerp(99, 179, t)
            b = lerp(235, 237, t)
            px[y][x] = (r, g, b, 255)
    # glyph
    gw, gh = 5, 7
    scale = max(1, int(size * 0.50 / gh))
    ox = (size - gw * scale) // 2
    oy = (size - gh * scale) // 2
    for gy, row in enumerate(GLYPH):
        for gx, ch in enumerate(row):
            if ch != "1":
                continue
            for yy in range(scale):
                for xx in range(scale):
                    x = ox + gx * scale + xx
                    y = oy + gy * scale + yy
                    if 0 <= x < size and 0 <= y < size:
                        px[y][x] = (255, 255, 255, 255)
    return px


def png_bytes(px):
    size = len(px)
    raw = bytearray()
    for row in px:
        raw.append(0)
        for (r, g, b, a) in row:
            raw.extend((r, g, b, a))

    def chunk(tag, data):
        c = struct.pack(">I", len(data)) + tag + data
        c += struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        return c

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(raw), 9))
        + chunk(b"IEND", b"")
    )


def ico_bytes(images):
    """images: list of (size, png_bytes) sorted ascending."""
    header = struct.pack("<HHH", 0, 1, len(images))
    entries = b""
    data = b""
    offset = 6 + 16 * len(images)
    for size, blob in images:
        w = 0 if size >= 256 else size
        h = 0 if size >= 256 else size
        entries += struct.pack("<BBBBHHII", w, h, 0, 0, 1, 32, len(blob), offset)
        offset += len(blob)
        data += blob
    return header + entries + data


def main():
    os.makedirs(ROOT, exist_ok=True)
    pngs = {}
    for size in (16, 24, 32, 48, 64, 128, 256):
        pngs[size] = png_bytes(render(size))
    with open(os.path.join(ROOT, "32x32.png"), "wb") as f:
        f.write(pngs[32])
    with open(os.path.join(ROOT, "128x128.png"), "wb") as f:
        f.write(pngs[128])
    with open(os.path.join(ROOT, "128x128@2x.png"), "wb") as f:
        f.write(pngs[256])
    with open(os.path.join(ROOT, "icon.ico"), "wb") as f:
        f.write(ico_bytes([(s, pngs[s]) for s in (16, 24, 32, 48, 64, 128, 256)]))
    print("icons written to", os.path.abspath(ROOT))


if __name__ == "__main__":
    main()
