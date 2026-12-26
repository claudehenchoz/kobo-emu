"""Exit 0 if a screenshot of Nickel's home screen is the right way up.

The bar at the bottom has a line across the whole screen above it."""
import struct
import sys
import zlib

data = open(sys.argv[1], "rb").read()
at, body, width, height = 8, b"", 0, 0
while at < len(data):
    size, kind = struct.unpack(">I4s", data[at:at + 8])
    chunk = data[at + 8:at + 8 + size]
    if kind == b"IHDR":
        width, height, depth, colour = struct.unpack(">IIBB", chunk[:10])
        assert depth == 8 and colour in (0, 2), "not an 8-bit grey or RGB image"
        step = 3 if colour == 2 else 1
    elif kind == b"IDAT":
        body += chunk
    at += size + 12
raw, rows, last = zlib.decompress(body), [], bytes(width * step)
width *= step
for y in range(height):
    kind, line = raw[y * (width + 1)], bytearray(raw[y * (width + 1) + 1:(y + 1) * (width + 1)])
    for x in range(width):
        a, b, c = line[x - step] if x >= step else 0, last[x], last[x - step] if x >= step else 0
        if kind == 4:
            p = a + b - c
            guess = min((abs(p - a), 0, a), (abs(p - b), 1, b), (abs(p - c), 2, c))[2]
        else:
            guess = (0, a, b, (a + b) // 2)[kind]
        line[x] = (line[x] + guess) & 255
    rows.append(line)
    last = line
lines = [y for y, row in enumerate(rows) if sum(p < 160 for p in row) > width * 0.98]
bottom = any(height * 0.88 < y < height * 0.97 for y in lines)
top = any(height * 0.03 < y < height * 0.12 for y in lines)
sys.exit(0 if bottom and not top else 1)
