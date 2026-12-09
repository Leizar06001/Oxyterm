#!/usr/bin/env python3
"""Dessine l'icône d'Oxyterm : `python3 assets/make-icon.py` (pycairo, Pillow).

  icon-macos.png  1024 px, marges et ombre de la grille des icônes macOS
  icon.png        256 px, pleine taille (fenêtre, Linux)
  oxyterm.ico     Windows (16 à 256 px, chaque taille dessinée à part)

Un « O » ouvert d'où s'échappent des bulles (oxy-), l'invite `>_` au centre.
Les petites tailles ont des traits plus épais et moins de détails.
Les fichiers produits sont versionnés : la compilation n'a pas besoin de ce
script.
"""

import math
import sys
from pathlib import Path

import cairo
from PIL import Image, ImageChops, ImageFilter

MINT = (0x2E, 0xE6, 0xB8)
SKY = (0x38, 0xBD, 0xF8)
INDIGO = (0x63, 0x66, 0xF1)
CURSOR = (0x5E, 0xEA, 0xD4)
BG_TOP = (0x13, 0x31, 0x56)
BG_BOTTOM = (0x08, 0x11, 0x20)


def rgb(c, a=1.0):
    return (c[0] / 255, c[1] / 255, c[2] / 255, a)


def rounded_rect(ctx, x, y, w, h, r):
    """Carré aux coins continus (courbure progressive, comme les icônes macOS)."""
    k = r * 1.28  # longueur de la transition
    c = 0.62  # tension des courbes
    ctx.new_path()
    ctx.move_to(x + k, y)
    ctx.line_to(x + w - k, y)
    ctx.curve_to(x + w - k + k * c, y, x + w, y + k - k * c, x + w, y + k)
    ctx.line_to(x + w, y + h - k)
    ctx.curve_to(x + w, y + h - k + k * c, x + w - k + k * c, y + h, x + w - k, y + h)
    ctx.line_to(x + k, y + h)
    ctx.curve_to(x + k - k * c, y + h, x, y + h - k + k * c, x, y + h - k)
    ctx.line_to(x, y + k)
    ctx.curve_to(x, y + k - k * c, x + k - k * c, y, x + k, y)
    ctx.close_path()


def surface_to_image(surf):
    """Surface cairo (ARGB prémultiplié) vers image Pillow RGBA."""
    w, h = surf.get_width(), surf.get_height()
    data = bytes(surf.get_data())
    img = Image.frombuffer("RGBA", (w, h), data, "raw", "BGRa", surf.get_stride(), 1)
    return img.copy()


def accent(x0, y0, x1, y1):
    g = cairo.LinearGradient(x0, y0, x1, y1)
    g.add_color_stop_rgba(0.0, *rgb(MINT))
    g.add_color_stop_rgba(0.55, *rgb(SKY))
    g.add_color_stop_rgba(1.0, *rgb(INDIGO))
    return g


def symbol(ctx, ox, oy, w, small, tiny, mask=False):
    """Anneau ouvert, bulles et invite, dans le carré (ox, oy, w)."""
    cx, cy = ox + 0.47 * w, oy + 0.535 * w
    R = 0.285 * w
    t = (0.115 if small else 0.088) * w
    gap = 0.50 if small else 0.46  # demi-ouverture de l'anneau, en radians
    up = -math.pi / 4  # direction de l'ouverture : en haut à droite
    paint = (lambda: ctx.set_source_rgba(1, 1, 1, 1)) if mask else (
        lambda: ctx.set_source(accent(cx - R, cy - R, cx + R, cy + R)))

    ctx.set_line_cap(cairo.LINE_CAP_ROUND)
    ctx.set_line_join(cairo.LINE_JOIN_ROUND)
    ctx.new_path()
    ctx.arc(cx, cy, R, up + gap, up - gap + 2 * math.pi)
    ctx.set_line_width(t)
    paint()
    ctx.stroke()

    # Bulles qui s'échappent par l'ouverture.
    d = (math.cos(up), math.sin(up))
    bubbles = [(R + 0.045 * w, 0.058), (R + 0.175 * w, 0.038), (R + 0.275 * w, 0.024)]
    if small:
        bubbles = [(R + 0.06 * w, 0.075), (R + 0.215 * w, 0.05)]
    if tiny:
        bubbles = bubbles[:1]
    for dist, r in bubbles:
        bx, by = cx + d[0] * dist, cy + d[1] * dist
        ctx.new_path()
        ctx.arc(bx, by, r * w, 0, 2 * math.pi)
        paint()
        ctx.fill()
        if not (mask or small):
            # Reflet de la bulle.
            ctx.new_path()
            ctx.arc(bx - r * w * 0.35, by - r * w * 0.35, r * w * 0.28, 0, 2 * math.pi)
            ctx.set_source_rgba(1, 1, 1, 0.55)
            ctx.fill()

    if mask:
        return
    # Invite `>_`.
    s = (0.088 if small else 0.062) * w
    px = cx - (0.125 if small else 0.118) * w
    h = (0.105 if small else 0.098) * w
    ctx.new_path()
    ctx.move_to(px, cy - h)
    ctx.line_to(px + h, cy)
    ctx.line_to(px, cy + h)
    ctx.set_line_width(s)
    ctx.set_source_rgba(1, 1, 1, 1)
    ctx.stroke()
    ctx.new_path()
    x0 = px + h + (0.05 if small else 0.045) * w
    ctx.move_to(x0, cy + h)
    ctx.line_to(x0 + (0.09 if small else 0.11) * w, cy + h)
    ctx.set_source_rgba(*rgb(CURSOR))
    ctx.stroke()


def render(size, macos=False):
    small = size <= 32
    tiny = size <= 16
    inset = size * 100 / 1024 if macos else (0 if small else size * 0.03)
    w = size - 2 * inset
    radius = w * 0.19

    surf = cairo.ImageSurface(cairo.FORMAT_ARGB32, size, size)
    ctx = cairo.Context(surf)

    # Fond : dégradé bleu nuit et halo derrière l'anneau.
    rounded_rect(ctx, inset, inset, w, w, radius)
    ctx.save()
    ctx.clip_preserve()
    g = cairo.LinearGradient(0, inset, 0, inset + w)
    g.add_color_stop_rgba(0, *rgb(BG_TOP))
    g.add_color_stop_rgba(1, *rgb(BG_BOTTOM))
    ctx.set_source(g)
    ctx.fill()
    cx, cy = inset + 0.47 * w, inset + 0.535 * w
    halo = cairo.RadialGradient(cx, cy, 0, cx, cy, 0.5 * w)
    halo.add_color_stop_rgba(0, *rgb(SKY, 0.22))
    halo.add_color_stop_rgba(1, *rgb(SKY, 0))
    ctx.set_source(halo)
    ctx.paint()
    ctx.restore()
    base = surface_to_image(surf)

    # Lueur colorée sous l'anneau et les bulles (masque flouté).
    if not small:
        m = cairo.ImageSurface(cairo.FORMAT_ARGB32, size, size)
        symbol(cairo.Context(m), inset, inset, w, small, tiny, mask=True)
        alpha = surface_to_image(m).getchannel("A").filter(ImageFilter.GaussianBlur(w * 0.035))
        c = cairo.ImageSurface(cairo.FORMAT_ARGB32, size, size)
        cc = cairo.Context(c)
        rounded_rect(cc, inset, inset, w, w, radius)
        cc.set_source_rgba(1, 1, 1, 1)
        cc.fill()
        clip = surface_to_image(c).getchannel("A")
        glow = Image.new("RGBA", (size, size), (*SKY, 0))
        glow.putalpha(ImageChops.darker(alpha.point(lambda v: int(v * 0.55)), clip))
        base = Image.alpha_composite(base, glow)

    # Symbole, reflet du haut et liseré.
    top = cairo.ImageSurface(cairo.FORMAT_ARGB32, size, size)
    ctx = cairo.Context(top)
    symbol(ctx, inset, inset, w, small, tiny)
    if not small:
        rounded_rect(ctx, inset, inset, w, w, radius)
        ctx.save()
        ctx.clip()
        gl = cairo.LinearGradient(0, inset, 0, inset + w * 0.5)
        gl.add_color_stop_rgba(0, 1, 1, 1, 0.07)
        gl.add_color_stop_rgba(1, 1, 1, 1, 0)
        ctx.set_source(gl)
        ctx.paint()
        ctx.restore()
        lw = max(1.0, w / 256)
        rounded_rect(ctx, inset + lw / 2, inset + lw / 2, w - lw, w - lw, radius - lw / 2)
        border = cairo.LinearGradient(0, inset, 0, inset + w)
        border.add_color_stop_rgba(0, 1, 1, 1, 0.22)
        border.add_color_stop_rgba(0.5, 1, 1, 1, 0.04)
        border.add_color_stop_rgba(1, 1, 1, 1, 0.10)
        ctx.set_source(border)
        ctx.set_line_width(lw)
        ctx.stroke()
    img = Image.alpha_composite(base, surface_to_image(top))

    if macos:
        # Ombre portée des icônes du Dock.
        a = img.getchannel("A")
        shadow = Image.new("RGBA", (size, size), (0, 0, 0, 0))
        sa = Image.new("L", (size, size), 0)
        sa.paste(a, (0, int(size * 0.012)))
        sa = sa.filter(ImageFilter.GaussianBlur(size * 0.028)).point(lambda v: int(v * 0.5))
        shadow.putalpha(sa)
        img = Image.alpha_composite(shadow, img)
    return img


def main():
    out = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent
    render(1024, macos=True).save(out / "icon-macos.png", optimize=True)
    render(256).save(out / "icon.png", optimize=True)
    sizes = [16, 24, 32, 48, 64, 128, 256]
    imgs = [render(s) for s in sizes]
    imgs[-1].save(out / "oxyterm.ico", sizes=[(s, s) for s in sizes], append_images=imgs[:-1])
    print(f"icônes écrites dans {out}")


if __name__ == "__main__":
    main()
