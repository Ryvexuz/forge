"""Generate independent PNG fixtures + expected `.rgba16` images using stdlib only (`zlib`, `struct`, `binascii`).

Generates:
- filter_0_none.png .. filter_4_paeth.png (8-bit RGBA 13x9, one explicit PNG scanline filter type each)
- adam7_rgba8.png (8-bit RGBA 11x7, interlace=1 Adam7)
- rgba16_8x5.png (16-bit RGBA 8x5)
- indexed_trns.png (8-bit Indexed color type 3 with PLTE + tRNS alpha)
- multi_idat.png (8-bit RGBA 9x6 split across 3 IDAT chunks)
Each fixture writes `<stem>.png` and `<stem>.rgba16` (big-endian/LE documented: little-endian u16 RGBA tuples, w*h*8 bytes).
"""

import binascii
from pathlib import Path
import struct
import zlib

PNG_SIG = b"\x89PNG\r\n\x1a\n"


def _chunk(tag: bytes, data: bytes) -> bytes:
    crc = binascii.crc32(tag + data) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)


def _paeth(a: int, b: int, c: int) -> int:
    p = a + b - c
    pa = abs(p - a)
    pb = abs(p - b)
    pc = abs(p - c)
    if pa <= pb and pa <= pc:
        return a
    if pb <= pc:
        return b
    return c


def _filter_rows(rows: list[bytes], bpp: int, filter_type: int) -> bytes:
    out = bytearray()
    prev = bytes(len(rows[0])) if rows else b""
    for row in rows:
        out.append(filter_type)
        n = len(row)
        for i in range(n):
            raw = row[i]
            left = row[i - bpp] if i >= bpp else 0
            up = prev[i]
            up_left = prev[i - bpp] if i >= bpp else 0
            if filter_type == 0:
                val = raw
            elif filter_type == 1:
                val = (raw - left) & 0xFF
            elif filter_type == 2:
                val = (raw - up) & 0xFF
            elif filter_type == 3:
                val = (raw - ((left + up) // 2)) & 0xFF
            elif filter_type == 4:
                val = (raw - _paeth(left, up, up_left)) & 0xFF
            else:
                raise ValueError(filter_type)
            out.append(val)
        prev = row
    return bytes(out)


def _write_rgba16_ref(path: Path, width: int, height: int, rgba16_pixels: list[tuple[int, int, int, int]]) -> None:
    buf = bytearray()
    buf.extend(struct.pack("<II", width, height))
    for r, g, b, a in rgba16_pixels:
        buf.extend(struct.pack("<HHHH", r, g, b, a))
    path.write_bytes(bytes(buf))


def _make_rgba8_grid(w: int, h: int, seed: int) -> list[tuple[int, int, int, int]]:
    px = []
    for y in range(h):
        for x in range(w):
            r = (x * 23 + y * 41 + seed * 7) % 256
            g = (x * 59 + y * 13 + seed * 19) % 256
            b = (x * 11 + y * 73 + seed * 31) % 256
            a = 255 if (x + y) % 5 != 0 else (40 + (x * 17 + y * 29) % 200)
            px.append((r, g, b, a))
    return px


def _encode_png(
    w: int,
    h: int,
    bit_depth: int,
    color_type: int,
    interlace: int,
    compressed: bytes,
    extra_chunks: list[tuple[bytes, bytes]] | None = None,
    split_idat: int = 1,
) -> bytes:
    ihdr = struct.pack(">IIBBBBB", w, h, bit_depth, color_type, 0, 0, interlace)
    out = bytearray(PNG_SIG)
    out.extend(_chunk(b"IHDR", ihdr))
    for tag, data in extra_chunks or []:
        out.extend(_chunk(tag, data))
    if split_idat <= 1:
        out.extend(_chunk(b"IDAT", compressed))
    else:
        step = max(1, (len(compressed) + split_idat - 1) // split_idat)
        for i in range(0, len(compressed), step):
            out.extend(_chunk(b"IDAT", compressed[i : i + step]))
    out.extend(_chunk(b"IEND", b""))
    return bytes(out)


def main() -> None:
    out_dir = Path(__file__).resolve().parent.parent / "tests" / "fixtures" / "png"
    out_dir.mkdir(parents=True, exist_ok=True)

    # 1. Explicit filter types 0..4 (RGBA8 13x9)
    for ftype in range(5):
        w, h = 13, 9
        px = _make_rgba8_grid(w, h, 10 + ftype)
        rows = [bytes(v for rgba in px[y * w : (y + 1) * w] for v in rgba) for y in range(h)]
        scanlines = _filter_rows(rows, 4, ftype)
        png_bytes = _encode_png(w, h, 8, 6, 0, zlib.compress(scanlines))
        stem = f"filter_{ftype}"
        (out_dir / f"{stem}.png").write_bytes(png_bytes)
        _write_rgba16_ref(
            out_dir / f"{stem}.rgba16",
            w,
            h,
            [(r * 257, g * 257, b * 257, a * 257) for (r, g, b, a) in px],
        )

    # 2. Adam7 interlaced (RGBA8 11x7)
    w, h = 11, 7
    px = _make_rgba8_grid(w, h, 77)
    adam7_params = [
        (0, 0, 8, 8),
        (4, 0, 8, 8),
        (0, 4, 4, 8),
        (2, 0, 4, 4),
        (0, 2, 2, 4),
        (1, 0, 2, 2),
        (0, 1, 1, 2),
    ]
    interlaced = bytearray()
    for x0, y0, dx, dy in adam7_params:
        pass_rows = []
        for y in range(y0, h, dy):
            row = bytearray()
            for x in range(x0, w, dx):
                row.extend(px[y * w + x])
            if row:
                pass_rows.append(bytes(row))
        if pass_rows:
            interlaced.extend(_filter_rows(pass_rows, 4, 0))
    png_bytes = _encode_png(w, h, 8, 6, 1, zlib.compress(bytes(interlaced)))
    (out_dir / "adam7_rgba8.png").write_bytes(png_bytes)
    _write_rgba16_ref(
        out_dir / "adam7_rgba8.rgba16",
        w,
        h,
        [(r * 257, g * 257, b * 257, a * 257) for (r, g, b, a) in px],
    )

    # 3. 16-bit RGBA (8x5)
    w, h = 8, 5
    px16 = []
    rows16 = []
    for y in range(h):
        row = bytearray()
        for x in range(w):
            r = (x * 7919 + y * 1049) & 0xFFFF
            g = (x * 4093 + y * 9103) & 0xFFFF
            b = (x * 2053 + y * 5501) & 0xFFFF
            a = 0xFFFF if (x + y) % 3 else 0x4321
            px16.append((r, g, b, a))
            row.extend(struct.pack(">HHHH", r, g, b, a))
        rows16.append(bytes(row))
    scan16 = _filter_rows(rows16, 8, 1)
    png16 = _encode_png(w, h, 16, 6, 0, zlib.compress(scan16))
    (out_dir / "rgba16_8x5.png").write_bytes(png16)
    _write_rgba16_ref(out_dir / "rgba16_8x5.rgba16", w, h, px16)

    # 4. Indexed palette (8-bit color type 3) with PLTE + tRNS (10x6)
    w, h = 10, 6
    palette = [
        (255, 0, 0, 255),
        (0, 220, 40, 200),
        (20, 80, 255, 128),
        (240, 220, 30, 0),
        (120, 120, 120, 255),
    ]
    plte = bytes(v for (r, g, b, _) in palette for v in (r, g, b))
    trns = bytes(a for (_, _, _, a) in palette)
    idx_rows = []
    px_pal = []
    for y in range(h):
        row = bytearray()
        for x in range(w):
            idx = (x * 3 + y * 2) % len(palette)
            row.append(idx)
            px_pal.append(palette[idx])
        idx_rows.append(bytes(row))
    scan_pal = _filter_rows(idx_rows, 1, 0)
    png_pal = _encode_png(
        w,
        h,
        8,
        3,
        0,
        zlib.compress(scan_pal),
        extra_chunks=[(b"PLTE", plte), (b"tRNS", trns)],
    )
    (out_dir / "indexed_trns.png").write_bytes(png_pal)
    _write_rgba16_ref(
        out_dir / "indexed_trns.rgba16",
        w,
        h,
        [(r * 257, g * 257, b * 257, a * 257) for (r, g, b, a) in px_pal],
    )

    # 5. Split across 3 IDAT chunks (9x6 RGBA8)
    w, h = 9, 6
    px_split = _make_rgba8_grid(w, h, 99)
    rows_split = [bytes(v for rgba in px_split[y * w : (y + 1) * w] for v in rgba) for y in range(h)]
    scan_split = _filter_rows(rows_split, 4, 4)
    png_split = _encode_png(w, h, 8, 6, 0, zlib.compress(scan_split), split_idat=3)
    (out_dir / "multi_idat.png").write_bytes(png_split)
    _write_rgba16_ref(
        out_dir / "multi_idat.rgba16",
        w,
        h,
        [(r * 257, g * 257, b * 257, a * 257) for (r, g, b, a) in px_split],
    )


if __name__ == "__main__":
    main()
