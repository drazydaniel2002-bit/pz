"""El icono: un cartel amarillo de peligro con una silueta que arrastra los pies.
Uso: python3 herramientas/icono.py   (escribe assets/icono.ico)"""
from pathlib import Path
from PIL import Image, ImageDraw

AQUI = Path(__file__).resolve().parent.parent / "assets"
S = 1024
im = Image.new("RGBA", (S, S), (0, 0, 0, 0))
d = ImageDraw.Draw(im)


def rombo(lado, radio, color):
    c = Image.new("RGBA", (S, S), (0, 0, 0, 0))
    a = (S - lado) / 2
    ImageDraw.Draw(c).rounded_rectangle([a, a, S - a, S - a], radius=radio, fill=color)
    im.alpha_composite(c.rotate(45, Image.BICUBIC))


rombo(690, 84, (26, 20, 3, 255))
rombo(652, 68, (246, 181, 44, 255))
rombo(598, 48, (26, 20, 3, 255))
rombo(566, 36, (246, 181, 44, 255))
d = ImageDraw.Draw(im)
c = (26, 20, 3, 255)


def miembro(ps, g):
    for a, b in zip(ps, ps[1:]):
        d.line([a, b], fill=c, width=g)
    for x, y in ps:
        d.ellipse([x - g / 2, y - g / 2, x + g / 2, y + g / 2], fill=c)


miembro([(472, 420), (486, 566)], 104)
miembro([(470, 580), (440, 684), (356, 762)], 56)
miembro([(506, 580), (566, 672), (560, 778)], 56)
miembro([(478, 392), (590, 446), (704, 410)], 44)
miembro([(470, 410), (566, 494), (676, 500)], 44)
d.ellipse([502, 262, 612, 372], fill=c)
im.resize((256, 256), Image.LANCZOS).save(AQUI / "icono.ico", sizes=[(n, n) for n in (16, 24, 32, 48, 64, 128, 256)])
