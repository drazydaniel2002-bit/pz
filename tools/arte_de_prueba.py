#!/usr/bin/env python3
"""Arte inventado para probar el motor con los datos del servidor dedicado.

El servidor oficial (steamcmd, app 380870, anonimo) trae los Lua, los guiones,
los mapas, las animaciones y los modelos, pero no los dibujos. Esto pinta unos
propios, planos y con ruido, con la forma que dicen los mapas de profundidad y
las definiciones de las baldosas. Nada de lo que sale es arte del juego.

    arte_de_prueba.py <carpeta del juego> [registro del motor ...]

Los registros dicen que texturas faltaron en una partida ("... is a null
texture"): tambien las pinta. La carpeta va en `local/`, que git ignora.
"""
import io, os, re, struct, sys, zlib
import numpy as np
from PIL import Image

W, H = 128, 256
YY, XX = np.mgrid[0:H, 0:W]
FLOOR = np.abs(XX + 0.5 - 64) / 64 + np.abs(YY + 0.5 - 224) / 32 <= 1
WALL_W = (XX < 64) & (YY + 0.5 <= 224 - XX / 2) & (YY + 0.5 >= 32 - XX / 2)
WALL_N = (XX >= 64) & (YY + 0.5 <= 192 + (XX - 64) / 2) & (YY + 0.5 >= (XX - 64) / 2)
TREE = ((np.abs(XX - 64) < 6) & (YY > 120) & (YY < 228)) | ((XX - 64) ** 2 / 3600 + (YY - 80) ** 2 / 5600 <= 1)
GRASS = (YY > 196) & (YY < 240) & (((XX * 7 + YY // 6) % 11) < 5) & (np.abs(XX - 64) < 50)


def tilesets(path):
    name, size, tiles, props, xy, block = None, None, {}, None, None, None
    for line in open(path, encoding="utf-8", errors="replace"):
        line = line.strip()
        if line in ("tileset", "tile"):
            block = line
        elif line == "{":
            if block == "tile": props, xy = {}, None
        elif line == "}":
            if block == "tile" and props is not None:
                if xy: tiles[xy] = props
                props = None
                block = "tileset"
            elif name:
                yield name, size, tiles
                name, size, tiles = None, None, {}
        elif "=" in line:
            key, value = (s.strip() for s in line.split("=", 1))
            if props is not None:
                if key == "xy": xy = tuple(map(int, value.split(",")))
                else: props[key] = value
            elif key == "file": name = value
            elif key == "size": size = tuple(map(int, value.split(",")))


def color(name):
    n = name.lower()
    for word, c in (("grass", (92, 120, 58)), ("blends_natural", (88, 112, 56)), ("_tree", (60, 110, 44)), ("jumbo", (52, 100, 40)),
                    ("e_", (70, 116, 50)), ("bush", (64, 104, 48)), ("street", (96, 96, 98)), ("roof", (110, 62, 52)),
                    ("walls_exterior", (188, 176, 150)), ("walls_interior", (206, 196, 176)), ("floors", (150, 116, 80)), ("window", (120, 160, 190))):
        if word in n: return c
    h = zlib.crc32(n.encode())
    return (90 + h % 120, 90 + (h >> 8) % 120, 90 + (h >> 16) % 120)


def paint(mask, base, seed):
    noise = np.random.default_rng(seed).integers(0, 6, (mask.shape[0] // 4 + 1, mask.shape[1] // 4 + 1))
    noise = noise.repeat(4, 0).repeat(4, 1)[:mask.shape[0], :mask.shape[1]] * 7 - 18
    out = np.zeros(mask.shape + (4,), np.uint8)
    out[..., :3] = np.clip(np.array(base)[None, None] + noise[..., None], 0, 255)
    out[..., 3] = 255
    out[~mask] = 0
    return out


def png(a):
    b = io.BytesIO()
    Image.fromarray(a, "RGBA").save(b, "PNG", compress_level=1)
    return b.getvalue()


def text(s):
    s = s.encode("latin-1", "replace")
    return struct.pack("<i", len(s)) + s


def write_pack(path, pages):
    with open(path, "wb") as f:
        f.write(b"PZPK" + struct.pack("<ii", 1, len(pages)))
        for name, entries, data in pages:
            f.write(text(name) + struct.pack("<ii", len(entries), 1))
            for e in entries: f.write(text(e[0]) + struct.pack("<8i", *e[1:]))
            f.write(struct.pack("<i", len(data)) + data)


def shape(name, i, props, depth, assigned):
    for key in (f"{name}_{i}", assigned.get(f"{name}_{i}")):
        if not key: continue
        s, n = key.rsplit("_", 1)
        image = depth(s)
        x, y = int(n) % 8 * W, int(n) // 8 * H
        if image is not None and y + H <= image.shape[0] and image[y:y + H, x:x + W].any(): return image[y:y + H, x:x + W]
    low = " ".join(props).lower()
    if "wallnw" in low: return WALL_W | WALL_N
    if "walln" in low or "windown" in low or "doorn" in low or "doorwalln" in low: return WALL_N
    if "wallw" in low or "windoww" in low or "doorw" in low or "wallse" in low: return WALL_W
    if "tree" in low.split() or "_tree" in name or "jumbo" in name: return TREE
    if name.startswith(("e_", "f_", "vegetation_groundcover")) or "blends_grassoverlays" in name: return GRASS
    if "solidfloor" in low or "attachedfloor" in low or name.startswith(("blends", "floors", "street")): return FLOOR
    return None


def tiles(media):
    cache = {}

    def depth(s):
        if s not in cache:
            p = f"{media}/depthmaps/DEPTH_{s}.png"
            cache[s] = np.array(Image.open(p).convert("RGBA"))[..., 3] > 0 if os.path.exists(p) else None
        return cache[s]

    assigned = dict(re.findall(r"^\s*(\S+) = (\S+?),?$", open(f"{media}/tileDepthTextureAssignments.txt").read(), re.M))
    out = {"Tiles2x": [], "Tiles2x.floor": [], "JumboTrees2x": []}
    done = set()
    for file in ("newtiledefinitions", "tiledefinitions_erosion", "tiledefinitions_overlays", "tiledefinitions_noiseworks.patch", "jumbo_trees", "jumbo_trees_big"):
        for name, (cols, rows), props in tilesets(f"{media}/tile_definitions/{file}.tiles.txt"):
            if name in done: continue
            done.add(name)
            base, seen, entries, cells = color(name), {}, [], []
            for i in range(cols * rows):
                p = props.get((i % cols, i // cols))
                if p is None and not name.startswith(("blends", "floors", "e_", "d_", "f_", "vegetation", "jumbo")): continue
                mask = shape(name, i, p or {}, depth, assigned)
                if mask is None: mask = FLOOR
                key = mask.tobytes()
                if key not in seen:
                    ys, xs = np.where(mask)
                    seen[key] = (len(cells), xs.min(), ys.min(), xs.max() + 1 - xs.min(), ys.max() + 1 - ys.min())
                    cells.append(paint(mask, base, len(cells) + zlib.crc32(name.encode())))
                n, x, y, w, h = seen[key]
                entries.append((f"{name}_{i}", int(n % 8 * W + x), int(n // 8 * H + y), int(w), int(h), int(x), int(y), W, H))
            if not cells: continue
            sheet = np.zeros(((len(cells) + 7) // 8 * H, 8 * W, 4), np.uint8)
            for n, c in enumerate(cells): sheet[n // 8 * H:n // 8 * H + H, n % 8 * W:n % 8 * W + W] = c
            pack = "JumboTrees2x" if file.startswith("jumbo") else "Tiles2x.floor" if name.startswith(("floors", "blends_natural")) else "Tiles2x"
            out[pack].append((name, entries, png(sheet)))
    return out


def plain(path, w, h):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    if not os.path.exists(path):
        Image.fromarray(paint(np.ones((h, w), bool), color(os.path.basename(path)), zlib.crc32(path.encode())), "RGBA").save(path)


def main():
    media = sys.argv[1] + "/media"
    packs = f"{media}/texturepacks"
    os.makedirs(packs, exist_ok=True)
    if not os.path.exists(f"{packs}/Tiles2x.pack"):
        for name, pages in tiles(media).items(): write_pack(f"{packs}/{name}.pack", pages)
        icons = set()
        for root, _, files in os.walk(f"{media}/scripts"):
            for f in files: icons |= set(re.findall(r"^\s*Icon\s*=\s*([\w&-]+)", open(f"{root}/{f}", errors="replace").read(), re.M))
        page = png(paint(np.ones((32, 32), bool), (150, 140, 120), 1))
        write_pack(f"{packs}/UI2.pack", [("iconos", [(f"Item_{i}", 0, 0, 32, 32, 0, 0, 32, 32) for i in sorted(icons)], page)])
    wanted = set()
    for root, _, files in os.walk(f"{media}/lua"):
        for f in files:
            if f.endswith(".lua"): wanted |= set(re.findall(r"""["'](media/[^"'\n]+?\.png)["']""", open(f"{root}/{f}", errors="replace").read()))
    for log in sys.argv[2:]:
        wanted |= set(re.findall(r"(media/[^\n]*?\.png) is a null texture", open(log, errors="replace").read()))
    for name in sorted(wanted):
        n = name.lower()
        big = 256 if any(w in n for w in ("/body/", "/clothes/", "models", "textures/", "zombie", "hair")) else 32
        if "logo" in n: plain(f"{sys.argv[1]}/{name}", 512, 128)
        else: plain(f"{sys.argv[1]}/{name}", big, big)
    print(f"{len(wanted)} texturas sueltas")


main()
