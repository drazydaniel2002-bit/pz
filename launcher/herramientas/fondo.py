"""El fondo del launcher: una autopista de Kentucky cortada de noche. Dibujado entero aquí, sin
nada del juego. Uso: python3 fondo.py salida.jpg [ancho]"""
import sys
from pathlib import Path
import numpy as np
from PIL import Image, ImageDraw, ImageFilter, ImageFont

W = int(sys.argv[2]) if len(sys.argv) > 2 else 1920
H = W * 10 // 16
rng = np.random.default_rng(1993)
E = W / 1920  # escala
yy, xx = np.mgrid[0:H, 0:W].astype(np.float32)
u, v = xx / W, yy / H
HOR = 0.60  # horizonte


def ruido(tam, sem, oct=5):
    r = np.random.default_rng(sem)
    out = np.zeros((H, W), np.float32)
    for o in range(oct):
        n = max(2, int(W / (tam * E) * 2**o))
        m = max(2, int(H / (tam * E) * 2**o))
        im = Image.fromarray((r.random((m, n)) * 255).astype(np.uint8)).resize((W, H), Image.BICUBIC)
        out += np.asarray(im, np.float32) / 255 / 2**o
    return (out - out.min()) / (out.max() - out.min())


def lerp(a, b, t):
    return a + (b - a) * t[..., None]


col = lambda h: np.array([(h >> 16) & 255, (h >> 8) & 255, h & 255], np.float32) / 255
# Cielo: verde petróleo arriba, y el resplandor naranja de Louisville ardiendo detrás de los árboles.
cielo = lerp(np.broadcast_to(col(0x0A1113), (H, W, 3)), np.broadcast_to(col(0x24393A), (H, W, 3)), np.clip(v / HOR, 0, 1) ** 1.6)
nub = ruido(620, 5)
res = np.exp(-(((u - 0.74) / 0.26) ** 2 + ((v - HOR) / 0.20) ** 2))
cielo = cielo * (0.72 + 0.5 * nub[..., None])
cielo += res[..., None] * col(0xD9722A) * (0.28 + 0.62 * nub[..., None])
cielo += (np.exp(-(((u - 0.74) / 0.10) ** 2 + ((v - HOR) / 0.07) ** 2)) * 0.5)[..., None] * col(0xFFC36B)
img = cielo


def capa(mascara, color, emborrona=0.0):
    global img
    m = Image.fromarray((np.clip(mascara, 0, 1) * 255).astype(np.uint8))
    if emborrona:
        m = m.filter(ImageFilter.GaussianBlur(emborrona * E))
    a = np.asarray(m, np.float32)[..., None] / 255
    img = img * (1 - a) + color * a


def arboles(base, alto, denso, sem, ancho=1.0, hueco=None):
    """Una línea de pinos y robles contra el cielo."""
    r = np.random.default_rng(sem)
    im = Image.new("L", (W * 2, H * 2), 0)
    d = ImageDraw.Draw(im)
    x = -80.0
    while x < 2000:
        if hueco and hueco[0] < x < hueco[1]:
            x = hueco[1]
        h = alto * r.uniform(0.45, 1.0) * (1 + 0.35 * np.sin(x / 210 + sem))
        if r.random() < 0.6:  # pino: ramas a los lados, cada vez más cortas
            w = h * r.uniform(0.15, 0.21) * ancho
            n = int(h / 6)
            for i in range(n):
                t = i / n
                yb = base - h * (1 - t)
                ww = w * t**0.85 * r.uniform(0.72, 1.12)
                d.polygon([(2 * E * (x - ww), 2 * E * (yb + 9)), (2 * E * x, 2 * E * (yb - 9)), (2 * E * (x + ww * r.uniform(0.8, 1.1)), 2 * E * (yb + 9))], fill=255)
            d.rectangle([2 * E * (x - 2), 2 * E * (base - h * 0.2), 2 * E * (x + 2), 2 * E * (base + 30)], fill=255)
        else:  # copa redonda
            for i in range(520):
                a, q = r.uniform(0, 6.283), r.random() ** 0.5
                bulto = 1 + 0.16 * np.sin(3 * a + x) + 0.10 * np.sin(7 * a + 2 * x)
                cx, cy = x + np.cos(a) * q * h * 0.27 * bulto, base - h * 0.55 + np.sin(a) * q * h * 0.36 * bulto
                s = h * r.uniform(0.006, 0.030)
                d.ellipse([2 * E * (cx - s), 2 * E * (cy - s), 2 * E * (cx + s), 2 * E * (cy + s)], fill=255)
            d.rectangle([2 * E * (x - 3), 2 * E * (base - h * 0.4), 2 * E * (x + 3), 2 * E * (base + 30)], fill=255)
        x += r.uniform(0.4, 1.0) * denso
    if hueco is None:
        d.rectangle([0, 2 * E * (base - alto * 0.12), W * 2, H * 2], fill=255)
    return np.asarray(im.resize((W, H), Image.LANCZOS), np.float32) / 255


Y = lambda t: t * 1200
capa(arboles(Y(HOR) + 12, 95, 26, 3), col(0x2B3A35) * 0.9 + col(0xD9722A) * 0.10, 1.4)
img += (np.exp(-(((v - HOR) / 0.035) ** 2)) * res * 0.20)[..., None] * col(0xFFB765)
capa(arboles(Y(HOR) + 26, 170, 48, 8), col(0x121B19), 0.7)

# Suelo y carretera en perspectiva hacia el resplandor.
PF = (0.735, HOR + 0.012)
t = np.clip((v - PF[1]) / (1 - PF[1]), 0, 1)
suelo = lerp(np.broadcast_to(col(0x0E1513), (H, W, 3)), np.broadcast_to(col(0x080C0B), (H, W, 3)), t)
suelo = suelo * (0.6 + 0.8 * ruido(90, 21)[..., None])
g = (v > PF[1]).astype(np.float32)
img = img * (1 - g[..., None]) + suelo * g[..., None]
centro = PF[0] - 0.30 * t
medio = 0.012 + 0.44 * t
lat = (u - centro) / medio
prof = 1 / np.maximum(t, 1e-3)
asf = np.clip((1 - np.abs(lat)) * medio * W / (2.0 * E), 0, 1) * g
gr = ruido(16, 33, 3)
asfalto = lerp(np.broadcast_to(col(0x2B3130), (H, W, 3)), np.broadcast_to(col(0x141918), (H, W, 3)), t ** 0.6) * (0.75 + 0.45 * gr[..., None])
img = img * (1 - asf[..., None]) + asfalto * asf[..., None]
# Mojado: el resplandor se refleja a lo largo.
ref = np.exp(-(((u - (PF[0] - 0.05 * t)) / (0.035 + 0.16 * t)) ** 2)) * np.exp(-t * 2.6) * asf
img += (ref * (0.35 + 0.65 * ruido(210, 44, 3)))[..., None] * col(0xE0823A) * 0.75


def linea(pos, ancho, color, trazo=None, fuerza=1.0):
    global img
    m = np.clip(1 - np.abs(lat - pos) / ancho, 0, 1) ** 0.4 * asf
    if trazo:
        m = m * (np.mod(prof * trazo + 0.3, 1.0) < 0.42)
    m = m * (0.35 + 0.65 * (gr > 0.42)) * fuerza
    img = img * (1 - m[..., None]) + color * m[..., None]


linea(-0.035, 0.013, col(0xB98B2C) * 0.62)
linea(0.035, 0.013, col(0xB98B2C) * 0.62)
linea(-0.93, 0.014, col(0x9AA39C) * 0.5)
linea(0.93, 0.014, col(0x9AA39C) * 0.5)
capa(arboles(Y(HOR) + 44, 330, 120, 14, 0.9, (820, 1830)), col(0x080D0C), 0.8)

# La barrera del control, el cartel y quien viene por la carretera.
S = 3
im = Image.new("RGBA", (W * S // 2, H * S // 2), (0, 0, 0, 0))
d = ImageDraw.Draw(im)
P = lambda x, y: (x * E * S / 2, y * E * S / 2)
LET = str(Path(__file__).resolve().parent.parent / "assets/fuentes") + "/"


def poli(pts, c):
    d.polygon([P(*p) for p in pts], fill=c)


# Cartel verde de autopista sobre dos postes, a la derecha.
poli([(1492, 330), (1502, 330), (1502, 800), (1492, 800)], (26, 31, 29, 255))
poli([(1768, 330), (1778, 330), (1778, 820), (1768, 820)], (26, 31, 29, 255))
d.rounded_rectangle([P(1436, 262), P(1836, 470)], radius=16 * E * S / 2, fill=(17, 58, 45, 255), outline=(150, 163, 150, 255), width=int(5 * E * S / 2))
f = lambda n, t: ImageFont.truetype(LET + n, int(t * E * S / 2))
tinta = (178, 188, 172, 255)
d.text(P(1636, 318), "Knox County", font=f("Barlow-600.ttf", 58), fill=tinta, anchor="mm")
d.text(P(1636, 384), "EXIT 31 · 2 MILES", font=f("Barlow-600.ttf", 34), fill=tinta, anchor="mm")
# Alguien le pintó encima.
sp = Image.new("RGBA", im.size, (0, 0, 0, 0))
ds = ImageDraw.Draw(sp)
r = np.random.default_rng(9)
def spray(pts, g):
    for (x0, y0), (x1, y1) in zip(pts, pts[1:]):
        n = int(np.hypot(x1 - x0, y1 - y0) / 1.5)
        for i in range(n + 1):
            k = i / max(n, 1)
            x, y = x0 + (x1 - x0) * k + r.normal(0, 0.5), y0 + (y1 - y0) * k + r.normal(0, 0.5)
            q = g * r.uniform(0.9, 1.08)
            ds.ellipse([P(x - q, y - q), P(x + q, y + q)], fill=(176, 52, 38, 235))
    x, y = pts[-1]
    if r.random() < 0.8:
        ds.line([P(x, y), P(x + 1, y + r.uniform(20, 60))], fill=(176, 52, 38, 210), width=int(2.4 * E * S / 2))
spray([(1470, 292), (1802, 440)], 6.5)
spray([(1806, 286), (1466, 446)], 6.5)
im = Image.alpha_composite(im, sp)
d = ImageDraw.Draw(im)


def errante(x, y, h, inclina, brazo, sem):
    """Una silueta que arrastra los pies: cabeza caída, un hombro más bajo, brazos colgando."""
    q = h / 100
    r = np.random.default_rng(sem)
    c = (9, 12, 11, 255)
    pt = lambda a, b: (x + (a + inclina * b / 100) * q, y - b * q)
    def miembro(ps, gs):
        for (a, ga), (b, gb) in zip(zip(ps, gs), zip(ps[1:], gs[1:])):
            for i in range(25):
                k = i / 24
                cx, cy = pt(a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k)
                s = (ga + (gb - ga) * k) * q
                d.ellipse([P(cx - s, cy - s), P(cx + s, cy + s)], fill=c)
    paso = r.uniform(5, 11)
    miembro([(-4, 48), (-3 - paso * 0.3, 26), (-8 - paso, 2)], [5.8, 3.9, 2.6])
    miembro([(4, 48), (9, 26), (4 + paso, 2)], [5.8, 3.9, 2.6])
    miembro([(0, 50), (0, 66), (-1, 78)], [8.2, 9.4, 8.6])
    miembro([(-9, 80), (9, 77)], [4.4, 4.4])
    miembro([(-11, 79), (-15, 62), (-14 - 6 * brazo, 44 + 14 * brazo)], [4, 3.1, 2.3])
    miembro([(11, 76), (15, 59), (13 + 9 * brazo, 41 + 10 * brazo)], [4, 3.1, 2.3])
    miembro([(2, 80), (7, 87)], [3.4, 3.2])
    miembro([(8, 88), (10, 91)], [5.4, 5.0])


for a in [(1394, 752, 26, 6, 0.2, 1), (1421, 750, 24, -5, 0.5, 2), (1372, 765, 34, 9, 0.1, 3), (1449, 764, 33, -7, 0.7, 4),
          (1340, 790, 50, 10, 0.3, 5), (1410, 798, 56, -6, 0.9, 6), (1475, 806, 62, 8, 0.2, 7), (1300, 850, 92, 12, 0.5, 8)]:
    errante(*a)
im = im.resize((W, H), Image.LANCZOS)
a = np.asarray(im, np.float32) / 255
al = a[..., 3:]
luz = 0.62 + 0.5 * res[..., None]
img = img * (1 - al) + a[..., :3] * al * luz

# Niebla baja, con el color del incendio donde pega.
nie = ruido(520, 71, 4) * np.exp(-(((v - (HOR + 0.075)) / 0.075) ** 2))
img = lerp(img, np.broadcast_to(col(0x54645D), (H, W, 3)) * 0.75 + res[..., None] * col(0xD9722A) * 0.45, np.clip(nie * 0.62, 0, 1))
# Ceniza que cae.
cen = Image.new("L", (W, H), 0)
dc = ImageDraw.Draw(cen)
for _ in range(230):
    x, y = rng.random() * W, rng.random() * H
    s = rng.uniform(0.5, 1.7) * E
    dc.ellipse([x - s, y - s, x + s, y + s], fill=int(rng.uniform(50, 190)))
cen = np.asarray(cen.filter(ImageFilter.GaussianBlur(0.6 * E)), np.float32) / 255
img += (cen * (0.18 + 0.8 * res))[..., None] * col(0xFFC98A)
img *= (1 - 0.42 * np.clip(((u - 0.62) ** 2 * 1.3 + (v - 0.55) ** 2 * 1.5), 0, 1))[..., None]
img += rng.normal(0, 0.011, (H, W, 1)).astype(np.float32)
Image.fromarray((np.clip(img, 0, 1) ** 0.94 * 255).astype(np.uint8)).save(sys.argv[1], quality=88, optimize=True)
