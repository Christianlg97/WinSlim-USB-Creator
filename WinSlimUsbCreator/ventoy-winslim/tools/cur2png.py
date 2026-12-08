#!/usr/bin/env python3
"""Convierte los cursores de WinSlim (.cur) en los PNG del puntero de Ventoy.

El GRUB con puntero busca pointer/<forma>_<tamano>.png (forma "arrow" o
"hand"; tamano 32, 48 o 64) y coloca el *centro* de la imagen en la posicion
del raton. Por eso cada fotograma del .cur se rellena con transparencia hasta
que su punto activo (hotspot) queda exactamente en el centro.

Solo usa la biblioteca estandar. Uso:
    python3 cur2png.py <dir_con_arrow.cur_y_hand.cur> <dir_salida>
"""

import struct
import sys
import zlib
from pathlib import Path

SIZES = (32, 48, 64)
SHAPES = ("arrow", "hand")


def read_cur(path):
    """Devuelve {tamano: (ancho, alto, hotspot_x, hotspot_y, filas_rgba)}."""
    data = path.read_bytes()
    reserved, kind, count = struct.unpack_from("<HHH", data, 0)
    if reserved != 0 or kind != 2:
        raise ValueError(f"{path} no es un archivo .cur")
    frames = {}
    for index in range(count):
        width, height, _, _, hot_x, hot_y, size, offset = struct.unpack_from(
            "<BBBBHHII", data, 6 + 16 * index
        )
        width = width or 256
        height = height or 256
        blob = data[offset : offset + size]
        if blob.startswith(b"\x89PNG"):
            raise ValueError(f"{path}: fotogramas PNG no soportados")
        header_size, dib_w, dib_h, _, bpp = struct.unpack_from("<IiiHH", blob, 0)
        if bpp != 32 or dib_w != width or abs(dib_h) != 2 * height:
            raise ValueError(f"{path}: fotograma {width}x{height} sin alfa de 32 bits")
        pixels = blob[header_size : header_size + width * height * 4]
        rows = []
        for row in range(height):
            # DIB de abajo arriba en BGRA con alfa recto.
            source = row if dib_h < 0 else height - 1 - row
            line = pixels[source * width * 4 : (source + 1) * width * 4]
            rgba = bytearray()
            for x in range(width):
                b, g, r, a = line[x * 4 : x * 4 + 4]
                rgba += bytes((r, g, b, a))
            rows.append(bytes(rgba))
        frames[width] = (width, height, hot_x, hot_y, rows)
    return frames


def centre_hotspot(width, height, hot_x, hot_y, rows):
    half_w = max(hot_x, width - hot_x)
    half_h = max(hot_y, height - hot_y)
    canvas_w, canvas_h = 2 * half_w, 2 * half_h
    left, top = half_w - hot_x, half_h - hot_y
    blank = bytes(canvas_w * 4)
    out = [bytearray(blank) for _ in range(canvas_h)]
    for y, row in enumerate(rows):
        out[top + y][left * 4 : (left + width) * 4] = row
    return canvas_w, canvas_h, [bytes(row) for row in out]


def write_png(path, width, height, rows):
    def chunk(tag, payload):
        body = tag + payload
        return struct.pack(">I", len(payload)) + body + struct.pack(">I", zlib.crc32(body))

    raw = b"".join(b"\x00" + row for row in rows)
    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9))
    png += chunk(b"IEND", b"")
    path.write_bytes(png)


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    source, target = Path(sys.argv[1]), Path(sys.argv[2])
    target.mkdir(parents=True, exist_ok=True)
    for shape in SHAPES:
        frames = read_cur(source / f"{shape}.cur")
        for size in SIZES:
            if size not in frames:
                sys.exit(f"{shape}.cur no tiene fotograma de {size}x{size}")
            width, height, rows = centre_hotspot(*frames[size])
            output = target / f"{shape}_{size}.png"
            write_png(output, width, height, rows)
            print(f"{output.name}: {width}x{height}, hotspot {frames[size][2:4]} centrado")


if __name__ == "__main__":
    main()
