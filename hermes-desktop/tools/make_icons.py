#!/usr/bin/env python3
"""Gera os ícones (quadrado de cantos arredondados) a partir de tools/logo-source.png.
Uso: python tools/make_icons.py [#RRGGBB]   (cor de fundo; padrão azul)"""
import sys
from pathlib import Path
from PIL import Image, ImageDraw, ImageOps

COLOR = sys.argv[1] if len(sys.argv) > 1 else "#2F6BFF"
RADIUS = 0.225   # raio dos cantos (fração do lado) — parecido com Claude/Recordly
INSET = 0.04     # margem da arte dentro do quadrado

here = Path(__file__).resolve().parent
out = here.parent / "src-tauri" / "icons"
rgb = tuple(int(COLOR[i:i + 2], 16) for i in (1, 3, 5))

src = Image.open(here / "logo-source.png").convert("L")      # preto = traço, branco = fundo
w, h = src.size; s = min(w, h)
src = src.crop(((w - s) // 2, (h - s) // 2, (w - s) // 2 + s, (h - s) // 2 + s))
# duotone: o traço (preto) vira branco, o fundo (branco) vira a cor
duo = ImageOps.colorize(src, black=(255, 255, 255), white=rgb).convert("RGB")

def make(n):
    k = 4  # supersampling
    N = n * k
    tile = Image.new("RGB", (N, N), rgb)
    art = int(N * (1 - 2 * INSET))
    tile.paste(duo.resize((art, art), Image.LANCZOS), ((N - art) // 2, (N - art) // 2))
    mask = Image.new("L", (N, N), 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, N - 1, N - 1), radius=int(N * RADIUS), fill=255)
    res = Image.new("RGBA", (N, N), (0, 0, 0, 0)); res.paste(tile, (0, 0), mask)
    return res.resize((n, n), Image.LANCZOS)

sizes = [16, 24, 32, 48, 64, 128, 256]
im = {n: make(n) for n in sizes}
im[32].save(out / "32x32.png"); im[128].save(out / "128x128.png"); im[256].save(out / "icon.png")
im[256].save(out / "icon.ico", sizes=[(n, n) for n in sizes])
print("ícones gerados em", out, "cor", COLOR)
