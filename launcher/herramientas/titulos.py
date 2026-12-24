"""La letra de los títulos: Barlow Condensed Bold con otro nombre.

Windows separa las palabras de anchura del nombre de una letra: «Barlow Condensed» pasa a ser «Barlow» en su versión
estrecha, y al pedirla por su nombre no aparece. Con un nombre sin esas palabras y anchura normal, sí.
Uso: python herramientas/titulos.py BarlowCondensed-Bold.ttf assets/fuentes/Titulos-700.ttf"""
import sys

from fontTools.ttLib import TTFont

FAMILIA = "Cuarentena Titulos"

letra = TTFont(sys.argv[1])
nombres = letra["name"]
for n in list(nombres.names):
    nuevo = {1: FAMILIA, 3: f"{FAMILIA} Bold (Barlow Condensed)", 4: f"{FAMILIA} Bold", 6: "CuarentenaTitulos-Bold"}.get(n.nameID)
    if nuevo:
        nombres.setName(nuevo, n.nameID, n.platformID, n.platEncID, n.langID)
    elif n.nameID in (16, 17, 21, 22, 25):
        nombres.removeNames(n.nameID, n.platformID, n.platEncID, n.langID)
letra["OS/2"].usWidthClass = 5
letra.save(sys.argv[2])
