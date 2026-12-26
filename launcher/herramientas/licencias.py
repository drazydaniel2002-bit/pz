"""Junta las licencias de todo lo que va dentro de Cuarentena.exe (motor y launcher).
Uso: python launcher/herramientas/licencias.py salida.txt [plataforma]"""
import json
import os
import subprocess
import sys
from pathlib import Path

RAIZ = Path(__file__).resolve().parents[2]
PLATAFORMA = sys.argv[2] if len(sys.argv) > 2 else "x86_64-pc-windows-msvc"
NOMBRES = ("license", "licence", "copying", "notice", "unlicense", "ofl")


def paquetes(manifiesto, principal):
    """Las bibliotecas que acaban en el programa: sin las de compilar ni las de probar."""
    datos = json.loads(subprocess.run(
        ["cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", PLATAFORMA,
         "--manifest-path", str(manifiesto)], check=True, capture_output=True).stdout)
    por_id = {p["id"]: p for p in datos["packages"]}
    nodos = {n["id"]: n for n in datos["resolve"]["nodes"]}
    pendientes = [i for i, p in por_id.items() if p["name"] == principal and p["source"] is None]
    vistos = set()
    while pendientes:
        i = pendientes.pop()
        if i in vistos:
            continue
        vistos.add(i)
        pendientes += [d["pkg"] for d in nodos[i]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    return [por_id[i] for i in vistos]


def textos(carpeta):
    return [f.read_text("utf-8", "replace").strip() for f in sorted(carpeta.iterdir())
            if f.is_file() and f.name.lower().startswith(NOMBRES)]


todos = {(p["name"], p["version"]): p
         for p in paquetes(RAIZ / "Cargo.toml", "pz-client") + paquetes(RAIZ / "launcher/Cargo.toml", "cuarentena")}
de_quien, sin_texto = {}, []
for (nombre, version), p in sorted(todos.items()):
    carpeta = Path(p["manifest_path"]).parent
    # Si no está a la vista, la del código de otro que trae dentro (mimalloc).
    encontrados = textos(carpeta) or [t for d in sorted(carpeta.iterdir()) if d.is_dir() and p["source"] for t in textos(d)]
    quien = f"{nombre} {version} ({p['license'] or 'ver texto'})"
    if not encontrados and p["source"]:
        sin_texto.append(f"{quien}  {p['repository'] or ''}")
    for t in encontrados:
        de_quien.setdefault(t, []).append(quien)

partes = ["Cuarentena\n\n" + (RAIZ / "LICENSE").read_text("utf-8").strip(),
          "Letras Barlow y Barlow Condensed\n\n" + (RAIZ / "launcher/assets/fuentes/OFL.txt").read_text("utf-8").strip()]
partes += ["\n".join(quienes) + "\n\n" + t for t, quienes in sorted(de_quien.items(), key=lambda x: x[1][0].lower())]
if sin_texto:
    partes.append("Estas bibliotecas indican su licencia pero no traen el texto:\n\n" + "\n".join(sin_texto))
if os.environ.get("DLSS_SDK"):
    # La DLL de NVIDIA va dentro del programa, pero no es software libre: su licencia es la de NVIDIA.
    partes.append("NVIDIA DLSS (nvngx_dlss.dll y nvsdk_ngx)\n\nEs de NVIDIA Corporation y no está bajo la licencia MIT de este proyecto. "
                  "Solo puede usarse dentro de Cuarentena, en equipos con una tarjeta de NVIDIA, y no se puede extraer ni repartir aparte.\n\n"
                  + Path(os.environ["DLSS_SDK"], "LICENSE.txt").read_text("utf-8", "replace").strip()
                  + "\n\n" + (RAIZ / "launcher/assets/dlss-avisos.txt").read_text("utf-8").strip())
Path(sys.argv[1]).write_text(("\n\n" + "=" * 78 + "\n\n").join(partes) + "\n", "utf-8")
print(f"{len(todos)} bibliotecas, {len(de_quien)} textos, {len(sin_texto)} sin texto")
