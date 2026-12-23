#!/usr/bin/env python3
"""Genera el tema GRUB de Ventoy con el estilo de WinSlim USB Creator.

Salida: WinSlimUsbCreator/assets/ventoy-theme/ (se borra y se regenera).
La aplicación incrusta esa carpeta entera (build.rs) y la copia al USB en
/ventoy/winslim-theme/; theme.json es el bloque "theme" de ventoy.json.

Un tema por tamaño de pantalla (Ventoy elige el que coincide con la
resolución gracias a "resolution_fit"): GRUB solo usa fuentes de mapa de
bits, así que cada tamaño lleva sus propias fuentes, imágenes e iconos.
Los textos fijos van en imágenes (con suavizado); los nombres de las
entradas usan las fuentes PF2 generadas con grub-mkfont.

Requisitos (Linux o WSL): python3-pil y grub-mkfont (grub-common).
    python3 WinSlimUsbCreator/ventoy-winslim/theme/build-theme.py
"""
import json
import math
import os
import shutil
import subprocess

from PIL import Image, ImageChops, ImageDraw, ImageFont

HERE = os.path.dirname(os.path.abspath(__file__))
PROJECT = os.path.dirname(os.path.dirname(HERE))
OUT = os.path.join(PROJECT, "assets", "ventoy-theme")
FONTS = os.path.join(PROJECT, "assets", "fonts")
APP_ICON = os.path.join(PROJECT, "assets", "icon.png")
WAVES = os.path.join(HERE, "source", "waves.png")
ROOT_ON_USB = "/ventoy/winslim-theme"

# Tamaño, escala respecto a 1080p, pantalla de referencia y resoluciones que
# cubre (Ventoy compara el texto "ANCHOxALTO" con la ruta del tema).
CLASSES = [
    ("l", 1.0, (1920, 1080), ["1920x1080"]),
    ("m", 0.84, (1600, 900), ["1600x900"]),
    ("s", 0.72, (1366, 768), ["1366x768", "1280x720", "1024x768"]),
]
# Modos que se piden a GRUB, en orden; todos tienen tema.
GFXMODE = ",".join(res for _, _, _, group in CLASSES for res in group)

SS = 4  # sobremuestreo para las formas

BG = (15, 15, 15)
TEXT = (242, 242, 242)
MUTED = (150, 150, 150)
WARNING = "#f2c14e"


def px(value, scale):
    return max(1, int(round(value * scale)))


def font(weight, size):
    return ImageFont.truetype(os.path.join(FONTS, f"UbuntuSans-{weight}.ttf"), size)


def rounded(size, radius, fill, border=None, width=1):
    """Rectángulo redondeado suavizado (RGBA) de SIZE píxeles."""
    w, h = size
    big = Image.new("RGBA", (w * SS, h * SS), (0, 0, 0, 0))
    draw = ImageDraw.Draw(big)
    draw.rounded_rectangle(
        (0, 0, w * SS - 1, h * SS - 1),
        radius=radius * SS,
        fill=fill,
        outline=border,
        width=width * SS if border else 0,
    )
    return big.resize((w, h), Image.LANCZOS)


def save(image, *path):
    full = os.path.join(OUT, *path)
    os.makedirs(os.path.dirname(full), exist_ok=True)
    image.save(full, optimize=True)


def nine_slice(dir_, prefix, left, top, right, bottom, radius, fill, border,
               extra=None):
    """Caja de GRUB (prefix_nw.png ... prefix_c.png): esquinas, bordes de 1
    píxel que GRUB estira y centro de 1x1."""
    w, h = left + 1 + right, top + 1 + bottom
    box = rounded((w, h), radius, fill, border)
    if extra:
        extra(box)
    parts = {
        "nw": (0, 0, left, top), "n": (left, 0, left + 1, top),
        "ne": (left + 1, 0, w, top), "w": (0, top, left, top + 1),
        "c": (left, top, left + 1, top + 1), "e": (left + 1, top, w, top + 1),
        "sw": (0, top + 1, left, h), "s": (left, top + 1, left + 1, h),
        "se": (left + 1, top + 1, w, h),
    }
    for name, area in parts.items():
        save(box.crop(area), dir_, f"{prefix}_{name}.png")


def text_size(fnt, text):
    left, top, right, bottom = fnt.getbbox(text)
    return right - left, bottom - top, left, top


# ---------------------------------------------------------------- iconos ----

def glyph(name, size, color=(245, 245, 245, 255)):
    """Pictograma de trazo (estilo de los iconos de la cabecera de la app)."""
    s = size * SS
    img = Image.new("RGBA", (s, s), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    lw = max(SS, int(round(s * 0.085)))

    def p(x, y):
        return (x * s, y * s)

    def line(points):
        d.line([p(*pt) for pt in points], fill=color, width=lw, joint="curve")
        for pt in (points[0], points[-1]):
            cx, cy = p(*pt)
            r = lw / 2
            d.ellipse((cx - r, cy - r, cx + r, cy + r), fill=color)

    def box(x0, y0, x1, y1, r):
        d.rounded_rectangle((*p(x0, y0), *p(x1, y1)), radius=r * s,
                            outline=color, width=lw)

    def arc(cx, cy, r, start, end):
        d.arc((*p(cx - r, cy - r), *p(cx + r, cy + r)), start, end,
              fill=color, width=lw)

    if name == "disc":
        d.ellipse((*p(0.14, 0.14), *p(0.86, 0.86)), outline=color, width=lw)
        d.ellipse((*p(0.42, 0.42), *p(0.58, 0.58)), fill=color)
    elif name == "drive":
        box(0.14, 0.26, 0.86, 0.74, 0.1)
        d.ellipse((*p(0.66, 0.46), *p(0.74, 0.54)), fill=color)
        line([(0.24, 0.5), (0.5, 0.5)])
    elif name == "chip":
        box(0.27, 0.27, 0.73, 0.73, 0.07)
        for t in (0.4, 0.6):
            line([(t, 0.1), (t, 0.2)])
            line([(t, 0.8), (t, 0.9)])
            line([(0.1, t), (0.2, t)])
            line([(0.8, t), (0.9, t)])
    elif name == "box":
        line([(0.5, 0.12), (0.86, 0.3), (0.86, 0.7), (0.5, 0.88),
              (0.14, 0.7), (0.14, 0.3), (0.5, 0.12)])
        line([(0.14, 0.3), (0.5, 0.48), (0.86, 0.3)])
        line([(0.5, 0.48), (0.5, 0.88)])
    elif name == "folder":
        line([(0.12, 0.78), (0.12, 0.22), (0.4, 0.22), (0.5, 0.33),
              (0.88, 0.33), (0.88, 0.78), (0.12, 0.78)])
    elif name == "back":
        line([(0.84, 0.5), (0.18, 0.5)])
        line([(0.44, 0.24), (0.18, 0.5), (0.44, 0.76)])
    elif name == "power":
        arc(0.5, 0.54, 0.32, 300, 240 + 360)
        line([(0.5, 0.12), (0.5, 0.48)])
    elif name == "reboot":
        arc(0.5, 0.52, 0.32, 320, 250 + 360)
        line([(0.6, 0.08), (0.74, 0.22), (0.56, 0.32)])
    elif name == "wrench":
        line([(0.2, 0.8), (0.55, 0.45)])
        arc(0.66, 0.34, 0.2, 100, 40 + 360)
    elif name == "keyboard":
        box(0.1, 0.26, 0.9, 0.74, 0.08)
        for y in (0.42, 0.56):
            for x in (0.26, 0.42, 0.58, 0.74):
                d.ellipse((*p(x - 0.035, y - 0.035), *p(x + 0.035, y + 0.035)),
                          fill=color)
    elif name == "doc":
        line([(0.24, 0.1), (0.58, 0.1), (0.78, 0.3), (0.78, 0.9),
              (0.24, 0.9), (0.24, 0.1)])
        line([(0.36, 0.52), (0.64, 0.52)])
        line([(0.36, 0.7), (0.64, 0.7)])
    elif name == "check":
        d.ellipse((*p(0.12, 0.12), *p(0.88, 0.88)), outline=color, width=lw)
        line([(0.32, 0.52), (0.45, 0.65), (0.68, 0.38)])
    elif name == "monitor":
        box(0.1, 0.16, 0.9, 0.7, 0.07)
        line([(0.5, 0.7), (0.5, 0.84)])
        line([(0.32, 0.86), (0.68, 0.86)])
    elif name == "globe":
        d.ellipse((*p(0.12, 0.12), *p(0.88, 0.88)), outline=color, width=lw)
        d.ellipse((*p(0.34, 0.12), *p(0.66, 0.88)), outline=color, width=lw)
        line([(0.14, 0.5), (0.86, 0.5)])
    elif name == "play":
        d.polygon([p(0.3, 0.18), p(0.82, 0.5), p(0.3, 0.82)], outline=color,
                  width=lw)
    elif name == "help":
        d.ellipse((*p(0.12, 0.12), *p(0.88, 0.88)), outline=color, width=lw)
        arc(0.5, 0.4, 0.13, 180, 90 + 360)
        line([(0.5, 0.53), (0.5, 0.58)])
        d.ellipse((*p(0.46, 0.68), *p(0.54, 0.76)), fill=color)
    elif name == "list":
        for y in (0.28, 0.5, 0.72):
            d.ellipse((*p(0.14, y - 0.05), *p(0.24, y + 0.05)), fill=color)
            line([(0.36, y), (0.86, y)])
    else:
        raise ValueError(name)
    return img.resize((size, size), Image.LANCZOS)


# Clase de menú de Ventoy -> pictograma (GRUB usa el primero que encuentra).
ICON_CLASSES = {
    "vtoyiso": "disc", "vtoyimg": "drive", "vtoyvhd": "drive",
    "vtoyvtoy": "drive", "vtoydisk": "drive", "vtoyefi": "chip",
    "vtoywim": "box", "vtoydir": "folder", "vtoyret": "back",
    "F4boot": "play", "boot_windows": "play", "boot_disk": "drive",
    "boot_uefi": "chip", "boot_g4d": "play", "boot_xorboot": "play",
    "debug_reboot": "reboot", "debug_halt": "power", "debug_power": "power",
    "debug_efisetup": "chip", "debug_hwinfo": "chip", "debug_util": "wrench",
    "debug_kbd": "keyboard", "debug_krdlayout": "keyboard",
    "debug_json": "doc", "debug_menu_lang": "globe",
    "checksum_md5": "check", "checksum_sha1": "check",
    "checksum_sha256": "check", "checksum_sha512": "check",
    "debug_resolution": "monitor", "debug_screen_mode": "monitor",
    "debug_videomode": "monitor", "debug_text_mode": "monitor",
    "debug_gui_mode": "monitor", "debug_theme": "monitor",
    "debug_theme_select": "monitor", "debug_theme_item": "monitor",
    "sel_auto_install": "doc", "sel_persistence": "doc",
    "F5tool": "wrench",
}


def icon_tile(content, size):
    """Icono de entrada: baldosa oscura redondeada con el pictograma, visible
    tanto sobre las filas oscuras como sobre la fila seleccionada (blanca)."""
    tile = rounded((size, size), max(2, size * 0.26), (44, 44, 44, 255),
                   (70, 70, 70, 255))
    inner = int(round(size * 0.62))
    off = (size - inner) // 2
    tile.alpha_composite(glyph(content, inner), (off, off))
    return tile


def app_icon(size):
    return Image.open(APP_ICON).convert("RGBA").resize((size, size), Image.LANCZOS)


# --------------------------------------------------------------- botones ----

BTN = dict(fill=(48, 48, 48, 214), border=(170, 170, 170, 102))
BTN_HOVER = dict(fill=(72, 72, 72, 236), border=(205, 205, 205, 170))


def pill_button(scale, label, key=None, icon=None, hover=False, height=42):
    """Botón con el aspecto de ActionButton de la app; KEY dibuja la tecla."""
    h = px(height, scale)
    label_font = font("Medium", px(15, scale))
    lw, lh, lx, ly = text_size(label_font, label)
    pad_l = px(9 if key else 14, scale)
    pad_r = px(16, scale)
    gap = px(10, scale)
    key_w = 0
    if key:
        key_font = font("Bold", px(12, scale))
        kw, kh, kx, ky = text_size(key_font, key)
        key_h = px(24, scale)
        key_w = max(px(30, scale), kw + px(14, scale))
    icon_size = px(17, scale) if icon else 0
    lead = key_w or icon_size
    w = pad_l + lead + (gap if lead else 0) + lw + pad_r
    style = BTN_HOVER if hover else BTN
    img = rounded((w, h), px(11, scale), style["fill"], style["border"])
    x = pad_l
    if key:
        cap = rounded((key_w, key_h), px(6, scale), (22, 22, 22, 255),
                      (100, 100, 100, 255) if not hover else (140, 140, 140, 255))
        d = ImageDraw.Draw(cap)
        d.text(((key_w - kw) / 2 - kx, baseline(key_font, key_h)), key,
               font=key_font, fill=(225, 225, 225), anchor="ls")
        img.alpha_composite(cap, (x, (h - key_h) // 2))
        x += key_w + gap
    elif icon:
        img.alpha_composite(glyph(icon, icon_size), (x, (h - icon_size) // 2))
        x += icon_size + gap
    d = ImageDraw.Draw(img)
    d.text((x - lx, baseline(label_font, h)), label, font=label_font, fill=TEXT,
           anchor="ls")
    return img


def baseline(fnt, height):
    """Línea base que centra las mayúsculas en HEIGHT: así todos los textos
    de una fila quedan a la misma altura, tengan o no letras con rabo."""
    cap = -fnt.getbbox("H", anchor="ls")[1]
    return (height + cap) / 2


# ------------------------------------------------------------- generador ----

HOTKEYS = [
    ("f4", "F4", "Arranque local"),
    ("f5", "F5", "Herramientas"),
    ("f2", "F2", "Navegar"),
    ("f3", "F3", "Vista"),
    ("l", "L", "Idioma"),
    ("f1", "F1", "Ayuda"),
]
POWER = [
    ("fwsetup", "chip", "BIOS / UEFI"),
    ("reboot", "reboot", "Reiniciar"),
    ("halt", "power", "Apagar"),
]


def background(ref):
    """Fondo oscuro con un brillo suave arriba y, muy tenues, las ondas del
    fondo original de WinSlim a los lados."""
    w, h = ref
    small = Image.new("L", (w // 8, h // 8))
    data = []
    for y in range(small.height):
        for x in range(small.width):
            dx = (x - small.width / 2) / (small.width * 0.62)
            dy = y / (small.height * 0.9)
            glow = max(0.0, 1.0 - math.sqrt(dx * dx + dy * dy))
            data.append(int(round(glow * glow * 14)))
    small.putdata(data)
    glow = small.resize((w, h), Image.BICUBIC)
    base = Image.new("RGB", (w, h), BG)
    base = ImageChops.add(base, Image.merge("RGB", (glow, glow, glow)))
    if os.path.exists(WAVES):
        waves = Image.open(WAVES).convert("L").resize((w, h), Image.LANCZOS)
        # Fuera el rótulo del fondo original (arriba, en el centro).
        ImageDraw.Draw(waves).rectangle((int(w * 0.3), 0, int(w * 0.8), int(h * 0.16)), fill=0)
        # Solo las líneas, al 13 %, y desvanecidas hacia el centro.
        ramp = Image.new("L", (w, 1))
        ramp.putdata([int(255 * min(1.0, max(0.0, (abs(x - w / 2) / (w / 2) - 0.35) / 0.4)))
                      for x in range(w)])
        mask = ramp.resize((w, h))
        waves = ImageChops.multiply(waves.point(lambda v: int(v * 0.13)), mask)
        base = ImageChops.add(base, Image.merge("RGB", (waves, waves, waves)))
    return base


def brand(scale):
    icon = app_icon(px(36, scale))
    title_font = font("SemiBold", px(25, scale))
    tw, th, tx, ty = text_size(title_font, "WinSlim USB Creator")
    gap = px(12, scale)
    line_len, line_gap = px(230, scale), px(30, scale)
    content_w = icon.width + gap + tw
    w = line_len * 2 + line_gap * 2 + content_w
    h = max(icon.height, th) + 2
    img = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    x0 = line_len + line_gap
    img.alpha_composite(icon, (x0, (h - icon.height) // 2))
    d = ImageDraw.Draw(img)
    d.text((x0 + icon.width + gap - tx, (h - th) / 2 - ty), "WinSlim USB Creator",
           font=title_font, fill=TEXT)
    # Líneas finas a los lados, como en la cabecera de la app.
    y = h // 2
    for i in range(line_len):
        a = int(70 * (i / line_len) ** 1.5)
        img.putpixel((i, y), (255, 255, 255, a))
        img.putpixel((w - 1 - i, y), (255, 255, 255, a))
    return img


def header(scale):
    h = px(72, scale)
    img = Image.new("RGBA", (8, h))
    for y in range(h):
        t = y / max(1, h - 1)
        c = int(round(28 - 9 * t))
        for x in range(8):
            img.putpixel((x, y), (c, c, c, 255))
    for x in range(8):
        img.putpixel((x, h - 1), (46, 46, 46, 255))
    return img


def title_block(scale):
    title_font = font("SemiBold", px(26, scale))
    sub_font = font("Regular", px(15, scale))
    title = "Selecciona una opción"
    sub = ("Haz clic en una opción o usa las flechas e Intro. "
           "Clic derecho o Esc para volver.")
    tw, th, tx, ty = text_size(title_font, title)
    sw, sh, sx, sy = text_size(sub_font, sub)
    gap = px(9, scale)
    w, h = max(tw, sw) + 2, th + gap + sh + 4
    img = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    d.text((-tx, -ty), title, font=title_font, fill=TEXT)
    d.text((-sx, th + gap - sy), sub, font=sub_font, fill=MUTED)
    return img


def mkfont(weight, size, out):
    subprocess.run(
        ["grub-mkfont", "-n", f"WinSlim {weight}", "-s", str(size),
         "-r", "0x20-0x7E,0xA0-0x17F,0x2010-0x2027,0x2030-0x203A,0x2190-0x2195",
         "-o", out, os.path.join(FONTS, f"UbuntuSans-{weight}.ttf")],
        check=True, stderr=subprocess.DEVNULL)
    return f"WinSlim {weight} Regular {size}"


def build_class(name, scale, ref, resolutions, fonts):
    s = scale
    W = lambda v: px(v, s)  # noqa: E731

    # Fuentes PF2 de este tamaño (los nombres de las entradas, avisos).
    item_size, small_size, badge_size = W(20), max(12, W(15)), max(12, W(14))
    names = {}
    for key, weight, size in (("item", "Medium", item_size),
                              ("small", "Regular", small_size),
                              ("badge", "SemiBold", badge_size)):
        file = f"winslim-{weight.lower()}-{size}.pf2"
        path = os.path.join(OUT, "fonts", file)
        if not os.path.exists(path):
            os.makedirs(os.path.dirname(path), exist_ok=True)
            fonts.append(f"{ROOT_ON_USB}/fonts/{file}")
        names[key] = mkfont(weight, size, path)

    save(background(ref), name, "background.png")
    head = header(s)
    save(head, name, "header.png")
    logo = brand(s)
    save(logo, name, "brand.png")
    title = title_block(s)
    save(title, name, "title.png")

    # Tarjeta del menú: zona del título arriba y una línea que la separa.
    card_l, card_t, card_r, card_b = W(22), W(92), W(22), W(22)
    radius = W(16)

    def divider(box):
        d = ImageDraw.Draw(box)
        d.line((card_l, card_t - 1, card_l + 1, card_t - 1), fill=(40, 40, 40, 255))

    nine_slice(name, "card", card_l, card_t, card_r, card_b, radius,
               (22, 22, 22, 246), (54, 54, 54, 255), divider)
    nine_slice(name, "terminal", W(22), W(22), W(22), W(22), radius,
               (18, 18, 18, 250), (54, 54, 54, 255))
    # Filas: oscuras con borde; la seleccionada, blanca como el botón
    # principal de la app.
    row_lr, row_tb, row_r = W(14), W(9), W(9)
    nine_slice(name, "item", row_lr, row_tb, row_lr, row_tb, row_r,
               (31, 31, 31, 255), (46, 46, 46, 255))
    nine_slice(name, "select", row_lr, row_tb, row_lr, row_tb, row_r,
               (236, 236, 236, 255), (255, 255, 255, 255))
    bar = max(2, W(3))
    nine_slice(name, "track", bar, bar, bar, bar, bar, (34, 34, 34, 255), None)
    nine_slice(name, "thumb", bar, bar, bar, bar, bar, (110, 110, 110, 255), None)

    icon = W(30)
    for cls, content in ICON_CLASSES.items():
        save(icon_tile(content, icon), name, "icons", f"{cls}.png")
    save(app_icon(icon), name, "icons", "winslim.png")

    # Geometría (relativa al centro y a los bordes de la pantalla).
    header_h = head.height
    card_w = W(1100)
    card_top = header_h + W(34)
    bottom = W(30) + W(42) + W(56)
    item_h, row_gap = W(34), W(8)
    lines = [
        "# WinSlim USB Creator: tema de Ventoy. Generado por",
        "# ventoy-winslim/theme/build-theme.py; no editar a mano.",
        'title-text: ""',
        'desktop-image: "background.png"',
        'desktop-image-scale-method: "stretch"',
        'desktop-color: "#0f0f0f"',
        f'message-font: "{names["small"]}"',
        'message-color: "#f2f2f2"',
        'message-bg-color: "#161616"',
        'terminal-box: "terminal_*.png"',
        'terminal-font: "Unifont Regular 16"',
        f'terminal-left: "50%-{card_w // 2}"',
        f'terminal-top: "{card_top}"',
        f'terminal-width: "{card_w}"',
        f'terminal-height: "100%-{card_top + bottom}"',
        'terminal-border: "0"',
    ]
    # Componentes en el orden natural (de abajo arriba). GRUB los añade al
    # principio de la lista del lienzo, así que se escriben al revés al final.
    comps = [
        f"+ image {{ left = 0 top = 0 width = 100% height = {header_h} "
        'file = "header.png" }',
        f"+ image {{ left = 50%-{logo.width // 2} top = {(header_h - logo.height) // 2} "
        f'width = {logo.width} height = {logo.height} file = "brand.png" }}',
    ]

    # Energía, arriba a la derecha.
    buttons = []
    for action, glyph_name, label in POWER:
        normal = pill_button(s, label, icon=glyph_name, height=36)
        hover = pill_button(s, label, icon=glyph_name, hover=True, height=36)
        save(normal, name, f"power_{action}.png")
        save(hover, name, f"power_{action}_hover.png")
        buttons.append((action, normal))
    x = W(18)
    for action, img in reversed(buttons):
        x += img.width
        comps.append(
            f'+ image {{ id = "vtoy_power_{action}" left = 100%-{x} '
            f"top = {(header_h - img.height) // 2} width = {img.width} "
            f'height = {img.height} file = "power_{action}.png" '
            f'hover_file = "power_{action}_hover.png" }}')
        x += W(10)

    menu = [
        "+ boot_menu {",
        f"    left = 50%-{card_w // 2}",
        f"    top = {card_top}",
        f"    width = {card_w}",
        f"    height = 100%-{card_top + bottom}",
        '    menu_pixmap_style = "card_*.png"',
        '    item_pixmap_style = "item_*.png"',
        '    selected_item_pixmap_style = "select_*.png"',
        f'    item_font = "{names["item"]}"',
        f'    selected_item_font = "{names["item"]}"',
        '    item_color = "#dadada"',
        '    selected_item_color = "#111111"',
        f"    icon_width = {icon}",
        f"    icon_height = {icon}",
        f"    item_icon_space = {W(13)}",
        f"    item_height = {item_h}",
        "    item_padding = 0",
        # Entre filas: los bordes de arriba y abajo de cada fila y el hueco.
        f"    item_spacing = {2 * row_tb + row_gap}",
        "    scrollbar = true",
        # Al menos los bordes izquierdo y derecho de la guía: si no, no se dibuja.
        f"    scrollbar_width = {max(2 * bar, W(6))}",
        '    scrollbar_frame = "track_*.png"',
        '    scrollbar_thumb = "thumb_*.png"',
        '    scrollbar_slice = "center"',
        f"    scrollbar_left_pad = {W(10)}",
        "    scrollbar_right_pad = 0",
        "    scrollbar_top_pad = 0",
        "    scrollbar_bottom_pad = 0",
        # La guía es más estrecha que sus bordes: sin esto no se dibuja.
        "    scrollbar_thumb_overlay = true",
        "}",
    ]
    comps.append("\n".join(menu))
    comps.append(
        f"+ image {{ left = 50%-{card_w // 2 - W(30)} top = {card_top + W(20)} "
        f'width = {title.width} height = {title.height} file = "title.png" }}')
    # Modos activos de Ventoy (memdisk, grub2, wimboot...), en ámbar.
    badges = [f"+ hbox {{ left = 50%+{W(60)} top = {card_top + W(30)} "
              f"width = {card_w // 2 - W(90)} height = {W(22)}"]
    for var in ("VTOY_MEM_DISK", "VTOY_ISO_RAW", "VTOY_GRUB2_MODE",
                "VTOY_WIMBOOT_MODE", "VTOY_ISO_UEFI_DRV"):
        badges.append(f'    + label {{ text = "@{var}@" color = "{WARNING}" '
                      f'font = "{names["badge"]}" }}')
    badges.append("}")
    comps.append("\n".join(badges))

    tip_top = bottom - W(10)
    comps += [
        f'+ label {{ id = "VTOY_MENU_TIP_1" left = 50%-{card_w // 2 - W(8)} '
        f"top = 100%-{tip_top} width = {card_w - W(320)} height = {W(22)} "
        f'color = "#c8c8c8" font = "{names["small"]}" align = "left" text = " " }}',
        f'+ label {{ id = "VTOY_MENU_TIP_2" left = 50%-{card_w // 2 - W(8)} '
        f"top = 100%-{tip_top - W(22)} width = {card_w - W(320)} height = {W(22)} "
        f'color = "#9a9a9a" font = "{names["small"]}" align = "left" text = " " }}',
        f'+ label {{ id = "__timeout__" left = 50%+{card_w // 2 - W(300)} '
        f"top = 100%-{tip_top} width = {W(300)} height = {W(22)} "
        f'color = "{WARNING}" font = "{names["small"]}" align = "right" '
        'text = "Arranque automático en %d s" }',
    ]

    # Atajos de Ventoy, abajo en el centro (ocultos fuera del menú principal).
    pills = []
    for action, key, label in HOTKEYS:
        normal = pill_button(s, label, key=key)
        hover = pill_button(s, label, key=key, hover=True)
        save(normal, name, f"hotkey_{action}.png")
        save(hover, name, f"hotkey_{action}_hover.png")
        pills.append((action, normal))
    gap = W(10)
    total = sum(img.width for _, img in pills) + gap * (len(pills) - 1)
    x = -(total // 2)
    for action, img in pills:
        left = f"50%+{x}" if x >= 0 else f"50%-{-x}"
        comps.append(
            f'+ image {{ id = "vtoy_hotkey_{action}" left = {left} '
            f"top = 100%-{W(30) + img.height} width = {img.width} "
            f'height = {img.height} file = "hotkey_{action}.png" '
            f'hover_file = "hotkey_{action}_hover.png" }}')
        x += img.width + gap

    text = "\n".join(lines + [""] + comps[::-1]) + "\n"
    files = []
    stem = "-".join(resolutions)
    path = os.path.join(OUT, name, f"theme-{stem}.txt")
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)
    files.append(f"{ROOT_ON_USB}/{name}/theme-{stem}.txt")
    return files


def main():
    # Se vacía la carpeta sin borrarla: en Windows no se puede borrar una
    # carpeta abierta (por ejemplo, la de trabajo de una terminal).
    os.makedirs(OUT, exist_ok=True)
    for entry in os.listdir(OUT):
        path = os.path.join(OUT, entry)
        if os.path.isdir(path):
            shutil.rmtree(path)
        else:
            os.remove(path)
    fonts, files = [], []
    for name, scale, ref, resolutions in CLASSES:
        files += build_class(name, scale, ref, resolutions, fonts)
        print(f"tema {name}: {', '.join(resolutions)}")
    theme = {
        "file": files,
        "resolution_fit": 1,
        "gfxmode": GFXMODE,
        "display_mode": "GUI",
        "fonts": fonts,
        # Versión de Ventoy, discreta abajo a la izquierda (GRUB solo admite
        # porcentajes enteros: "1.5%" invalida el tema entero).
        "ventoy_left": "2%",
        "ventoy_top": "96%",
        "ventoy_color": "#4a4a4a",
    }
    with open(os.path.join(OUT, "theme.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump(theme, f, indent=2, ensure_ascii=False)
        f.write("\n")
    print(f"listo: {OUT}")


if __name__ == "__main__":
    main()
